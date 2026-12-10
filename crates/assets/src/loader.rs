//! The loader thread (D99, D102): reads baked files, checks them, and
//! turns them into what the main thread installs in a frame. Also watches
//! the baker's journal for files that changed (D105).

use kiln_alloc::Scope;
use kiln_core::Name;
use kiln_format::journal::{self, JOURNAL_FILE};
use kiln_format::material::MaterialInfo;
use kiln_format::model::ModelPart;
use kiln_format::pack::{PackHeader, Toc, TocEntry};
use kiln_format::{AlignedBytes, AssetKind, BakedFile, LooseFileName, SectionKind};
use kiln_render::{MeshData, PendingTexture, TextureLoader};
use kiln_trace::zone;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

/// How often the journal is looked at (D40's rate, D105).
const JOURNAL_POLL: Duration = Duration::from_millis(250);

/// Texture bytes the loader has prepared and the main thread hasn't
/// installed yet, and how many it may get ahead by (D107): without a
/// limit the loader makes every texture and staging buffer of a level in
/// one burst, and its device calls stall the frames meanwhile (19–33 ms
/// frames at 144 Hz), while holding the whole level's staging memory.
#[derive(Debug, Default)]
pub(crate) struct Ahead {
    pub(crate) bytes: AtomicU64,
    pub(crate) limit: AtomicU64,
}

/// Counts one prepared texture's bytes as ahead until dropped (installed,
/// or thrown away).
pub(crate) struct Ticket {
    ahead: Arc<Ahead>,
    bytes: u64,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.ahead.bytes.fetch_sub(self.bytes, Ordering::Release);
    }
}

/// From the main thread.
pub(crate) enum ToLoader {
    /// Read and check this asset, and send it back.
    Load { name: Name, kind: AssetKind },
    /// Stop reloading it when it changes on disk.
    Forget(Name),
    /// Make textures for this GPU from now on (a new one after a loss).
    Gpu(TextureLoader),
}

/// An asset, ready for the main thread to install.
pub(crate) enum Payload {
    Texture(PendingTexture, Ticket),
    Mesh {
        data: MeshData,
        material: Name,
    },
    Material(MaterialInfo),
    Model(Vec<ModelPart>),
    Data(Vec<u8>),
    Scene(kiln_format::scene::Scene),
    /// Checked and built on the loader thread.
    Level(kiln_physics::Level),
    /// Boxed: it goes to the audio thread as it is (D125).
    Sound(Box<kiln_audio::SoundData>),
}

/// To the main thread.
pub(crate) enum FromLoader {
    /// A load finished, or a loaded asset changed on disk (`reload`).
    Arrived {
        name: Name,
        kind: AssetKind,
        reload: bool,
        result: Result<Payload, String>,
    },
    /// The baker's labels (`names.txt`): readable names for messages.
    Labels(Vec<(Name, String)>),
    /// The baker's own errors (`errors.txt`): sources it couldn't bake.
    BakeErrors(Vec<String>),
}

/// Where baked files come from: a folder of loose files (development) or
/// one pack (shipping, D99).
pub(crate) enum Source {
    Loose(PathBuf),
    Pack {
        file: File,
        /// The table of contents, sorted by name.
        toc: Vec<TocEntry>,
    },
}

impl Source {
    /// Opens a baked folder, or a pack file.
    pub(crate) fn open(path: &Path) -> Result<Source, String> {
        if path.is_dir() {
            return Ok(Source::Loose(path.to_path_buf()));
        }
        let mut file =
            File::open(path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
        let mut head = [0u8; size_of::<PackHeader>()];
        file.read_exact(&mut head)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let header = PackHeader::read(&head).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut bytes = AlignedBytes::new();
        let len = usize::try_from(header.toc_end()).map_err(|_| "pack too big".to_string())?;
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.read_exact(bytes.resize(len)))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let toc = Toc::parse(bytes.as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))?
            .entries()
            .to_vec();
        Ok(Source::Pack { file, toc })
    }

    /// Reads `name`'s baked file into `buf`.
    fn read(&mut self, name: Name, buf: &mut AlignedBytes) -> Result<(), String> {
        match self {
            Source::Loose(dir) => {
                let path = dir.join(LooseFileName::new(name).as_str());
                let mut file = File::open(&path).map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => "not baked (no such file)".to_string(),
                    _ => format!("{}: {e}", path.display()),
                })?;
                let len = file.metadata().map_err(|e| e.to_string())?.len();
                let len = usize::try_from(len).map_err(|_| "file too big".to_string())?;
                file.read_exact(buf.resize(len)).map_err(|e| e.to_string())
            }
            Source::Pack { file, toc } => {
                let i = toc
                    .binary_search_by_key(&name.to_bits(), |e| e.name)
                    .map_err(|_| "not in the pack".to_string())?;
                let e = toc[i];
                let len = usize::try_from(e.len).map_err(|_| "file too big".to_string())?;
                file.seek(SeekFrom::Start(e.offset))
                    .and_then(|_| file.read_exact(buf.resize(len)))
                    .map_err(|e| e.to_string())
            }
        }
    }

    fn folder(&self) -> Option<&Path> {
        match self {
            Source::Loose(dir) => Some(dir),
            Source::Pack { .. } => None,
        }
    }
}

/// The journal as last read.
#[derive(Default)]
struct JournalState {
    /// The file's length and time last seen: unchanged means unread.
    stamp: Option<(u64, SystemTime)>,
    session: u64,
    /// The highest sequence number handled.
    seen: u64,
}

/// The loader thread's state.
struct Loader {
    source: Source,
    ahead: Arc<Ahead>,
    to_main: Sender<FromLoader>,
    textures: Option<TextureLoader>,
    /// Texture requests waiting for the first GPU.
    waiting: Vec<Name>,
    /// Textures waiting for the frames to catch up (D107), and whether
    /// each is a reload.
    deferred: std::collections::VecDeque<(Name, bool)>,
    /// Everything asked for and not forgotten, sorted: what a changed
    /// file reloads.
    loaded: Vec<(Name, AssetKind)>,
    buf: AlignedBytes,
    journal: JournalState,
    journal_bytes: Vec<u8>,
    changed: Vec<Name>,
}

/// The loader thread's body: runs until the main thread drops its sender.
pub(crate) fn run(
    source: Source,
    ahead: Arc<Ahead>,
    from_main: &Receiver<ToLoader>,
    to_main: Sender<FromLoader>,
) {
    let _scope = kiln_alloc::enter(Scope::Assets);
    let mut l = Loader {
        source,
        ahead,
        to_main,
        textures: None,
        waiting: Vec::new(),
        deferred: std::collections::VecDeque::new(),
        loaded: Vec::new(),
        buf: AlignedBytes::new(),
        journal: JournalState::default(),
        journal_bytes: Vec::new(),
        changed: Vec::new(),
    };
    if l.source.folder().is_some() {
        l.send_labels();
        l.send_bake_errors();
        // What happened before the game started doesn't count as a change.
        l.poll_journal(false);
    }
    loop {
        // Textures held back are retried every half millisecond.
        let wait = if l.deferred.is_empty() {
            JOURNAL_POLL
        } else {
            Duration::from_micros(500)
        };
        match from_main.recv_timeout(wait) {
            Ok(msg) => l.handle(msg),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        l.pump_textures();
        // Between loads too, so a long stream of requests can't starve
        // the watching. Cheap: one `metadata` call when nothing changed.
        l.poll_journal(true);
        kiln_trace::flush_thread();
    }
    kiln_trace::flush_thread();
}

impl Loader {
    fn handle(&mut self, msg: ToLoader) {
        match msg {
            ToLoader::Load { name, kind } => {
                if let Err(i) = self.loaded.binary_search(&(name, kind)) {
                    self.loaded.insert(i, (name, kind));
                }
                if kind == AssetKind::Texture && self.textures.is_none() {
                    self.waiting.push(name);
                } else if kind == AssetKind::Texture {
                    self.deferred.push_back((name, false));
                } else {
                    self.load(name, kind, false);
                }
            }
            ToLoader::Forget(name) => {
                self.loaded.retain(|&(n, _)| n != name);
                self.deferred.retain(|&(n, _)| n != name);
            }
            ToLoader::Gpu(textures) => {
                self.textures = Some(textures);
                // Made for the old GPU, or never: all go again.
                self.deferred.clear();
                for name in std::mem::take(&mut self.waiting) {
                    self.deferred.push_back((name, false));
                }
            }
        }
    }

    /// Prepares held-back textures while the frames are less than the
    /// limit behind (one always goes when nothing is ahead).
    fn pump_textures(&mut self) {
        while let Some(&(name, reload)) = self.deferred.front() {
            let ahead = self.ahead.bytes.load(Ordering::Acquire);
            if ahead > 0 && ahead >= self.ahead.limit.load(Ordering::Relaxed) {
                return;
            }
            self.deferred.pop_front();
            self.load(name, AssetKind::Texture, reload);
        }
    }

    fn load(&mut self, name: Name, kind: AssetKind, reload: bool) {
        zone!("assets::load");
        let result = self.read(name, kind);
        // The main thread gone: nothing to do but stop, which the next
        // receive notices.
        let _ = self.to_main.send(FromLoader::Arrived {
            name,
            kind,
            reload,
            result,
        });
    }

    fn read(&mut self, name: Name, kind: AssetKind) -> Result<Payload, String> {
        self.source.read(name, &mut self.buf)?;
        let file = BakedFile::parse(self.buf.as_bytes()).map_err(|e| e.to_string())?;
        if file.name() != name {
            return Err("the file holds another asset".into());
        }
        if file.kind() != kind {
            let found = file.kind().label();
            return Err(format!("is a {found}, not a {}", kind.label()));
        }
        let e = |e: kiln_format::FormatError| e.to_string();
        Ok(match kind {
            AssetKind::Texture => {
                let texture = kiln_format::texture::Texture::read(&file).map_err(e)?;
                let Some(loader) = &self.textures else {
                    return Err("no GPU".into());
                };
                let bytes = texture.texels.len() as u64;
                let label = LooseFileName::new(name);
                let pending = loader
                    .prepare(label.as_str(), &texture)
                    .map_err(|e| e.to_string())?;
                self.ahead.bytes.fetch_add(bytes, Ordering::Release);
                let ticket = Ticket {
                    ahead: Arc::clone(&self.ahead),
                    bytes,
                };
                Payload::Texture(pending, ticket)
            }
            AssetKind::Mesh => {
                let mesh = kiln_format::mesh::Mesh::read(&file).map_err(e)?;
                Payload::Mesh {
                    data: MeshData {
                        vertices: mesh.vertices.to_vec(),
                        indices: mesh.indices.to_vec(),
                    },
                    material: mesh.material(),
                }
            }
            AssetKind::Material => Payload::Material(MaterialInfo::read(&file).map_err(e)?),
            AssetKind::Model => {
                Payload::Model(kiln_format::model::read(&file).map_err(e)?.to_vec())
            }
            AssetKind::Data => Payload::Data(file.section(SectionKind::DATA).map_err(e)?.to_vec()),
            AssetKind::Scene => {
                Payload::Scene(kiln_format::scene::read(&file).map_err(e)?.to_owned())
            }
            AssetKind::Level => {
                let (nodes, tris) = kiln_format::level::read(&file).map_err(e)?;
                Payload::Level(kiln_physics::Level::from_records(nodes, tris).map_err(e)?)
            }
            AssetKind::Sound => {
                let records = kiln_format::sound::read(&file).map_err(e)?;
                Payload::Sound(Box::new(kiln_audio::SoundData::from_records(&records)))
            }
        })
    }

    /// Reads the journal if it changed, and reloads every loaded asset it
    /// names past the last entry seen (D105). `reload: false` only
    /// catches up.
    fn poll_journal(&mut self, reload: bool) {
        let Some(dir) = self.source.folder() else {
            return;
        };
        let path = dir.join(JOURNAL_FILE);
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        let stamp = (
            meta.len(),
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        );
        if self.journal.stamp == Some(stamp) {
            return;
        }
        zone!("assets::journal");
        self.journal_bytes.clear();
        let Ok(()) =
            File::open(&path).and_then(|mut f| f.read_to_end(&mut self.journal_bytes).map(|_| ()))
        else {
            return;
        };
        self.journal.stamp = Some(stamp);
        let Ok((session, entries)) = journal::read(&self.journal_bytes) else {
            // Being rewritten (a new session): the next poll reads it.
            self.journal.stamp = None;
            return;
        };
        if session != self.journal.session {
            self.journal.session = session;
            self.journal.seen = 0;
        }
        self.changed.clear();
        let mut bake_ended = false;
        for entry in entries {
            if entry.seq <= self.journal.seen {
                continue;
            }
            self.journal.seen = entry.seq;
            let name = Name::from_bits(entry.name);
            if name.is_none() {
                bake_ended = true;
            } else {
                self.changed.push(name);
            }
        }
        if !reload {
            return;
        }
        self.changed.sort_unstable();
        self.changed.dedup();
        let changed = std::mem::take(&mut self.changed);
        for &name in &changed {
            let at = self.loaded.partition_point(|&(n, _)| n < name);
            let kinds: Vec<AssetKind> = self.loaded[at..]
                .iter()
                .take_while(|&&(n, _)| n == name)
                .map(|&(_, k)| k)
                .collect();
            for kind in kinds {
                if kind != AssetKind::Texture {
                    self.load(name, kind, true);
                } else if self.textures.is_some() {
                    self.deferred.push_back((name, true));
                }
            }
        }
        self.changed = changed;
        if bake_ended {
            self.send_labels();
            self.send_bake_errors();
        }
    }

    /// `names.txt`: "<16 hex> <kind> <label>" per line.
    fn send_labels(&mut self) {
        let Some(dir) = self.source.folder() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(dir.join("names.txt")) else {
            return;
        };
        let mut labels: Vec<(Name, String)> = text
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ' ');
                let bits = u64::from_str_radix(parts.next()?, 16).ok()?;
                let _kind = parts.next()?;
                Some((Name::from_bits(bits), parts.next()?.to_string()))
            })
            .collect();
        labels.sort_unstable_by_key(|l| l.0);
        let _ = self.to_main.send(FromLoader::Labels(labels));
    }

    /// `errors.txt`: one line per source the baker couldn't bake.
    fn send_bake_errors(&mut self) {
        let Some(dir) = self.source.folder() else {
            return;
        };
        let lines = std::fs::read_to_string(dir.join("errors.txt"))
            // "<16 hex> <source>: <message>": the hex is for tools.
            .map(|t| {
                t.lines()
                    .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
                    .collect()
            })
            .unwrap_or_default();
        let _ = self.to_main.send(FromLoader::BakeErrors(lines));
    }
}
