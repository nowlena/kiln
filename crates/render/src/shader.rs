//! Shaders as files, with hot reload in development (D40).
//!
//! Every shader is a `.wgsl` file in `src/shaders/`, built into the program
//! with `include_str!`, so a shipped game reads no files. While developing,
//! one background thread checks those files' modification times four times
//! a second. When one changes it reads the new text and hands it over; the
//! renderer that owns the shader rebuilds its pipeline at its next draw. A
//! shader with an error is reported and the old pipeline kept.
//!
//! A file several renderers use (the overlay's line renderers and the
//! game's share `lines3d.wgsl`) is checked once, not once per renderer
//! (D90, P4), and each of them gets the new text.
//!
//! Why polling and not file-change notifications: kiln runs as a Windows
//! program while its files live in WSL, and Windows never hears about those
//! edits. Each check costs about 1 ms per file there, which is why it runs
//! on its own thread (D40).
//!
//! Reloading is on whenever the source files can be found. A Windows
//! program built in WSL finds them through `\\wsl.localhost\<distro>`,
//! using `WSL_DISTRO_NAME`, which `scripts/win-runner.sh` passes on. Set
//! `KILN_SHADER_RELOAD=0` to turn it off.

use crate::Gpu;
use crate::gpu::block_on;
use kiln_alloc::Scope;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

/// How often the watcher looks at the files.
const POLL: Duration = Duration::from_millis(250);

/// A shader: its built-in text, plus a link to its file when reloading.
/// Made by the [`shader_file!`] macro.
pub(crate) struct ShaderFile {
    /// The file name, e.g. `canvas.wgsl`, for labels and messages.
    pub(crate) name: &'static str,
    /// The text built into the program.
    pub(crate) embedded: &'static str,
    watched: Option<Arc<Watched>>,
    /// The last change taken.
    seen: u32,
}

/// One file the watcher looks after.
struct Watched {
    path: PathBuf,
    /// Bumped by the watcher each time it stores new text.
    generation: AtomicU32,
    /// The newest text, for every renderer using the file.
    pending: Mutex<Option<Arc<str>>>,
    /// Modification time last seen (only the watcher touches it).
    modified: Mutex<Option<SystemTime>>,
}

/// `ShaderFile` for `src/shaders/<name>`.
macro_rules! shader_file {
    ($name:literal) => {
        $crate::shader::ShaderFile::new(
            $name,
            include_str!(concat!("shaders/", $name)),
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/shaders/", $name),
        )
    };
}
pub(crate) use shader_file;

impl ShaderFile {
    /// `source_path` is where the file was at build time. Starts watching it
    /// if it can be found from here.
    pub(crate) fn new(
        name: &'static str,
        embedded: &'static str,
        source_path: &'static str,
    ) -> ShaderFile {
        let watched = reachable_path(source_path).map(watch);
        // A file already watched and since edited gives this renderer the
        // edited text at its first draw.
        ShaderFile {
            name,
            embedded,
            watched,
            seen: 0,
        }
    }

    /// Whether the file is being watched for changes.
    pub(crate) fn reloading(&self) -> bool {
        self.watched.is_some()
    }

    /// The file's new text, if it changed since the last call. One atomic
    /// read when nothing changed.
    pub(crate) fn changed(&mut self) -> Option<Arc<str>> {
        let w = self.watched.as_ref()?;
        let generation = w.generation.load(Acquire);
        if generation == self.seen {
            return None;
        }
        self.seen = generation;
        w.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The file at `source_path` as this program can reach it, if it exists
/// and reloading isn't turned off.
fn reachable_path(source_path: &str) -> Option<PathBuf> {
    if std::env::var_os("KILN_SHADER_RELOAD").is_some_and(|v| v == "0") {
        return None;
    }
    let path = if cfg!(windows) && source_path.starts_with('/') {
        // Built in WSL, running on Windows: reach WSL's files through the
        // share Windows provides.
        let distro = std::env::var("WSL_DISTRO_NAME").ok()?;
        PathBuf::from(format!(
            r"\\wsl.localhost\{distro}{}",
            source_path.replace('/', r"\")
        ))
    } else {
        PathBuf::from(source_path)
    };
    path.is_file().then_some(path)
}

fn modified(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The watcher's entry for `path`: the existing one if another renderer
/// watches it already, else a new one. Starts the thread on first use.
fn watch(path: PathBuf) -> Arc<Watched> {
    static FILES: OnceLock<Arc<Mutex<Vec<Arc<Watched>>>>> = OnceLock::new();
    let mut started = false;
    let files = FILES.get_or_init(|| {
        started = true;
        Arc::new(Mutex::new(Vec::new()))
    });
    let file = {
        let mut list = files.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(w) = list.iter().find(|w| w.path == path) {
            Arc::clone(w)
        } else {
            let w = Arc::new(Watched {
                modified: Mutex::new(modified(&path)),
                path,
                generation: AtomicU32::new(0),
                pending: Mutex::new(None),
            });
            list.push(Arc::clone(&w));
            w
        }
    };
    if started {
        let files = Arc::clone(files);
        let spawned = std::thread::Builder::new()
            .name("kiln shader watcher".into())
            .spawn(move || poll_forever(&files));
        if let Err(e) = spawned {
            eprintln!("kiln: couldn't start the shader watcher ({e}): no hot reload");
        }
    }
    file
}

/// The watcher thread: checks every file, every [`POLL`], for as long as
/// the program runs.
fn poll_forever(files: &Mutex<Vec<Arc<Watched>>>) {
    // Its allocations (paths, file text) are a development tool's, counted
    // apart from the game's.
    let _scope = kiln_alloc::enter(Scope::Dev);
    let mut list: Vec<Arc<Watched>> = Vec::new();
    loop {
        std::thread::sleep(POLL);
        // Let go of last round's references first, so the count below is
        // only the list's and the renderers'.
        list.clear();
        {
            let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
            // A file whose renderer is gone (dropped, or rebuilt after a lost
            // GPU, D46) is held by this list alone: stop watching it.
            files.retain(|w| Arc::strong_count(w) > 1);
            list.clone_from(&files);
        }
        for w in &list {
            let now = modified(&w.path);
            let mut last = w.modified.lock().unwrap_or_else(PoisonError::into_inner);
            if now.is_none() || now == *last {
                continue;
            }
            // Editors may write a file in several steps: read it now, and if
            // it's mid-save the next change triggers another read.
            let Ok(text) = std::fs::read_to_string(&w.path) else {
                continue;
            };
            *last = now;
            *w.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.into());
            w.generation.fetch_add(1, Release);
        }
    }
}

/// Compiles WGSL, catching errors instead of letting wgpu panic. The error
/// is the compiler's message, with file name, line and column.
pub(crate) fn compile(gpu: &Gpu, name: &str, source: &str) -> Result<wgpu::ShaderModule, String> {
    let _scope = kiln_alloc::enter(Scope::Renderer);
    let device = &gpu.device;
    let errors = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let Some(error) = block_on(errors.pop()) else {
        return Ok(module);
    };
    let info = block_on(module.get_compilation_info());
    let mut message = String::new();
    for m in &info.messages {
        if let Some(at) = m.location {
            let _ = write!(message, "{name}:{}:{}: ", at.line_number, at.line_position);
        }
        let _ = writeln!(message, "{}", m.message);
    }
    if message.is_empty() {
        message = error.to_string();
    }
    Err(message)
}

/// Runs `build` (pipeline creation) catching wgpu validation errors, such
/// as a missing entry point or a layout that doesn't match the shader.
pub(crate) fn checked<T>(gpu: &Gpu, build: impl FnOnce() -> T) -> Result<T, String> {
    let _scope = kiln_alloc::enter(Scope::Renderer);
    let errors = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let value = build();
    match block_on(errors.pop()) {
        None => Ok(value),
        Some(e) => Err(e.to_string()),
    }
}

/// Rebuilds a pipeline from a changed shader file, if it changed. Keeps the
/// old one (and prints why) if the new text has an error.
pub(crate) fn reload<P>(
    gpu: &Gpu,
    file: &mut ShaderFile,
    pipeline: &mut P,
    build: impl FnOnce(&wgpu::ShaderModule) -> P,
) {
    let Some(text) = file.changed() else {
        return;
    };
    let result = compile(gpu, file.name, &text).and_then(|m| checked(gpu, || build(&m)));
    match result {
        Ok(p) => {
            *pipeline = p;
            eprintln!("kiln: reloaded {}", file.name);
        }
        Err(e) => eprintln!(
            "kiln: {} has an error; still using the previous version:\n{e}",
            file.name
        ),
    }
}

/// Builds the first pipeline from the built-in text. A built-in shader that
/// doesn't compile is a bug (the shader test catches it first), so this
/// panics with the compiler's message.
pub(crate) fn initial<P>(
    gpu: &Gpu,
    file: &ShaderFile,
    build: impl FnOnce(&wgpu::ShaderModule) -> P,
) -> P {
    let module = compile(gpu, file.name, file.embedded)
        .unwrap_or_else(|e| panic!("built-in shader {} doesn't compile:\n{e}", file.name));
    let _scope = kiln_alloc::enter(Scope::Renderer);
    build(&module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The watcher thread notices an edit and hands over the new text.
    #[test]
    fn an_edited_file_is_picked_up() {
        let dir = std::env::temp_dir().join(format!("kiln-shader-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("watched.wgsl");
        std::fs::write(&path, "// first").unwrap();
        let path_str: &'static str =
            Box::leak(path.to_string_lossy().into_owned().into_boxed_str());
        let mut file = ShaderFile::new("watched.wgsl", "// built in", path_str);
        // P4: a second renderer on the same file shares the watch entry.
        let mut other = ShaderFile::new("watched.wgsl", "// built in", path_str);
        assert!(Arc::ptr_eq(
            file.watched.as_ref().unwrap(),
            other.watched.as_ref().unwrap()
        ));
        assert!(file.reloading());
        assert_eq!(file.changed(), None, "nothing changed yet");
        // Some filesystems keep modification times to the second.
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(&path, "// second").unwrap();
        let mut got = None;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            got = file.changed();
            if got.is_some() {
                break;
            }
        }
        assert_eq!(got.as_deref(), Some("// second"));
        assert_eq!(file.changed(), None, "taken once");
        assert_eq!(other.changed().as_deref(), Some("// second"), "both get it");
        assert_eq!(other.changed(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run from the repository (as `cargo test` does), the built-in shaders
    /// are found on disk and watched, including from a Windows `.exe` built
    /// in WSL.
    #[test]
    fn built_in_shaders_are_found_for_reloading() {
        if std::env::var_os("KILN_SHADER_RELOAD").is_some_and(|v| v == "0") {
            return;
        }
        let file = shader_file!("canvas.wgsl");
        assert!(
            file.reloading(),
            "canvas.wgsl not found from here (WSL_DISTRO_NAME = {:?})",
            std::env::var("WSL_DISTRO_NAME")
        );
    }

    #[test]
    fn a_missing_file_is_not_watched() {
        let file = ShaderFile::new("nope.wgsl", "", "/no/such/dir/nope.wgsl");
        assert!(!file.reloading());
    }

    /// A shader with a mistake is reported with its line, not a panic, and
    /// a pipeline that doesn't match its shader is caught too.
    #[test]
    fn errors_are_reported_not_panicked() {
        let _one = crate::gpu_test("errors_are_reported_not_panicked");
        let Ok(gpu) = Gpu::headless() else {
            return;
        };
        let err = compile(
            &gpu,
            "broken.wgsl",
            "fn f() -> f32 {\n    return oops;\n}\n",
        )
        .expect_err("should not compile");
        assert!(err.contains("broken.wgsl:2:12"), "{err}");
        assert!(err.contains("oops"), "{err}");
        let module = compile(
            &gpu,
            "ok.wgsl",
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4(0.0); }",
        )
        .expect("valid");
        let bad = checked(&gpu, || {
            gpu.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: None,
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("no_such_entry"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[],
                    },
                    fragment: None,
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
        });
        assert!(bad.is_err());
    }
}
