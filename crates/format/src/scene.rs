//! Scenes: things to spawn (D113). Each record says what kind of thing,
//! where (relative to its parent record, if any), which model draws it,
//! and the game's own parameters (`hp = 40`). Parents come before their
//! children, so a loader places them in one pass (D111).
//!
//! Baked from a `.scene` text file or from a glTF's nodes that carry a
//! `kind` custom property. Loading calls the game's spawner for each
//! record's kind ([`kiln-world`'s `Spawners`]); there is no reflection.
//!
//! Sections: [`SectionKind::SCENE_NODES`], [`SectionKind::SCENE_PARAMS`],
//! and the text of every name ([`SectionKind::NAME_TEXT`] +
//! [`SectionKind::TEXT`]) so a problem can say "unknown kind `turret`"
//! rather than a number. The models the records name are dependencies:
//! loading a scene asks for them (D106).
//!
//! [`kiln-world`'s `Spawners`]: https://docs.rs/kiln-world

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;
use kiln_math::{Quat, Transform, Vec3};

/// "No parent": a record placed in the scene's own space.
pub const NO_PARENT: u32 = u32::MAX;

/// One thing to spawn.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct SceneNode {
    /// What kind of thing ([`Name`] bits): picks the game's spawner.
    pub kind: u64,
    /// Its own name in the scene ([`Name`] bits; 0 if it has none), for
    /// the game to find a particular one ("the boss's left gun").
    pub name: u64,
    /// The model that draws it ([`Name`] bits; 0 for none).
    pub model: u64,
    /// Its parent's record index (always lower), or [`NO_PARENT`].
    pub parent: u32,
    /// Its parameters: `params[first_param..first_param + param_count]`.
    pub first_param: u32,
    /// How many parameters.
    pub param_count: u32,
    /// The tick it is due at (0: at once). A wave is a scene of timed
    /// spawns.
    pub tick: u32,
    /// Where, relative to its parent.
    pub translation: [f32; 3],
    /// Zero.
    pub pad0: f32,
    /// Which way, a unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// How big, per axis.
    pub scale: [f32; 3],
    /// Zero.
    pub pad1: f32,
}

const _: () = assert!(size_of::<SceneNode>() == 88);

impl SceneNode {
    /// What kind of thing.
    #[must_use]
    pub fn kind(&self) -> Name {
        Name::from_bits(self.kind)
    }

    /// Its own name ([`Name::NONE`] if none).
    #[must_use]
    pub fn name(&self) -> Name {
        Name::from_bits(self.name)
    }

    /// The model that draws it ([`Name::NONE`] if none).
    #[must_use]
    pub fn model(&self) -> Name {
        Name::from_bits(self.model)
    }

    /// Its parent's record index.
    #[must_use]
    pub fn parent(&self) -> Option<usize> {
        (self.parent != NO_PARENT).then_some(self.parent as usize)
    }

    /// Where it is relative to its parent.
    #[must_use]
    pub fn local(&self) -> Transform {
        let [x, y, z] = self.translation;
        let [qx, qy, qz, qw] = self.rotation;
        let [sx, sy, sz] = self.scale;
        Transform::new(
            Vec3::new(x, y, z),
            Quat {
                x: qx,
                y: qy,
                z: qz,
                w: qw,
            },
            Vec3::new(sx, sy, sz),
        )
    }
}

/// One of a record's parameters: a number, or a name (a path, a word).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct SceneParam {
    /// The parameter's key ([`Name`] bits): `hp`, `drops`.
    pub key: u64,
    /// The value as a name ([`Name`] bits), or 0 for a number.
    pub text: u64,
    /// The value as a number (0 for a name). `true`/`false` are 1/0.
    pub number: f32,
    /// Zero.
    pub pad: u32,
}

const _: () = assert!(size_of::<SceneParam>() == 24);

/// A name's text: `TEXT[offset..offset + len]`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NameText {
    /// The name ([`Name`] bits).
    pub name: u64,
    /// Where its text starts in the text section.
    pub offset: u32,
    /// Its length in bytes.
    pub len: u32,
}

/// A scene's records, checked: what [`read`] gives and the loader keeps.
#[derive(Clone, Copy, Debug)]
pub struct SceneView<'a> {
    /// The records, parents first.
    pub nodes: &'a [SceneNode],
    /// Every record's parameters, one run per record.
    pub params: &'a [SceneParam],
    names: &'a [NameText],
    text: &'a [u8],
}

impl<'a> SceneView<'a> {
    /// A record's parameters.
    #[must_use]
    pub fn params_of(&self, node: &SceneNode) -> &'a [SceneParam] {
        let a = node.first_param as usize;
        &self.params[a..a + node.param_count as usize]
    }

    /// The text a name was made from, if the scene used it (kinds, node
    /// names, models, parameter keys and text values).
    #[must_use]
    pub fn text(&self, name: Name) -> Option<&'a str> {
        let i = self
            .names
            .binary_search_by_key(&name.to_bits(), |n| n.name)
            .ok()?;
        let n = self.names[i];
        let bytes = self
            .text
            .get(n.offset as usize..(n.offset + n.len) as usize)?;
        std::str::from_utf8(bytes).ok()
    }

    /// An owned copy, to keep after the file's buffer is reused.
    #[must_use]
    pub fn to_owned(&self) -> Scene {
        Scene {
            nodes: self.nodes.to_vec(),
            params: self.params.to_vec(),
            names: self.names.to_vec(),
            text: self.text.to_vec(),
        }
    }
}

/// A scene's records, owned: [`SceneView::to_owned`].
#[derive(Clone, Debug, Default)]
pub struct Scene {
    nodes: Vec<SceneNode>,
    params: Vec<SceneParam>,
    names: Vec<NameText>,
    text: Vec<u8>,
}

impl Scene {
    /// Borrowed, to read.
    #[must_use]
    pub fn view(&self) -> SceneView<'_> {
        SceneView {
            nodes: &self.nodes,
            params: &self.params,
            names: &self.names,
            text: &self.text,
        }
    }
}

/// Reads and checks a scene file: parents before children, parameters
/// in bounds, finite transforms, names sorted.
///
/// # Errors
/// The first failing check's [`FormatError`].
pub fn read<'a>(file: &BakedFile<'a>) -> Result<SceneView<'a>, FormatError> {
    file.expect(AssetKind::Scene)?;
    let nodes: &[SceneNode] = file.records(SectionKind::SCENE_NODES)?;
    let params: &[SceneParam] = file.records(SectionKind::SCENE_PARAMS)?;
    let names: &[NameText] = file.records(SectionKind::NAME_TEXT)?;
    let text = file.section(SectionKind::TEXT)?;
    for (i, n) in nodes.iter().enumerate() {
        let numbers = n.translation.iter().chain(&n.rotation).chain(&n.scale);
        let params_end = u64::from(n.first_param) + u64::from(n.param_count);
        let parent_ok = n.parent == NO_PARENT || (n.parent as usize) < i;
        if n.kind == 0
            || !parent_ok
            || params_end > params.len() as u64
            || !numbers.into_iter().all(|f| f.is_finite())
        {
            return Err(FormatError::Invalid("scene node"));
        }
    }
    let sorted = names.windows(2).all(|w| w[0].name < w[1].name);
    let inside = names
        .iter()
        .all(|n| u64::from(n.offset) + u64::from(n.len) <= text.len() as u64);
    if !sorted || !inside || std::str::from_utf8(text).is_err() {
        return Err(FormatError::Invalid("scene names"));
    }
    if params.iter().any(|p| !p.number.is_finite()) {
        return Err(FormatError::Invalid("scene parameter"));
    }
    Ok(SceneView {
        nodes,
        params,
        names,
        text,
    })
}

/// A record as the baker builds it, with its text.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeSource {
    /// What kind of thing.
    pub kind: String,
    /// Its own name ("" for none).
    pub name: String,
    /// The model that draws it ("" for none).
    pub model: String,
    /// Its parent's index in the list (lower than its own), if any.
    pub parent: Option<usize>,
    /// Where, relative to its parent.
    pub local: Transform,
    /// The tick it is due at.
    pub tick: u32,
    /// Its parameters, in order.
    pub params: Vec<(String, ParamSource)>,
}

/// A parameter's value as the baker reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamSource {
    /// A number (`true`/`false` are 1/0).
    Number(f32),
    /// A name: a path, a word.
    Text(String),
}

/// Writes a scene file from its records. Names are made from the texts
/// (`Name::new`: lower-cased paths, D101). The models named become
/// dependencies.
///
/// # Panics
/// If a record's parent doesn't come before it.
#[must_use]
pub fn write(name: Name, baker_version: u32, key: u64, nodes: &[NodeSource]) -> Vec<u8> {
    fn named<'s>(texts: &mut Vec<(Name, &'s str)>, t: &'s str) -> u64 {
        if t.is_empty() {
            return 0;
        }
        let n = Name::new(t);
        texts.push((n, t));
        n.to_bits()
    }
    let mut texts: Vec<(Name, &str)> = Vec::new();
    let mut records = Vec::with_capacity(nodes.len());
    let mut params = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        assert!(
            n.parent.is_none_or(|p| p < i),
            "a parent comes before its children"
        );
        let first = u32::try_from(params.len()).expect("under 2^32 parameters");
        for (key, value) in &n.params {
            let key = named(&mut texts, key);
            params.push(match value {
                ParamSource::Number(v) => SceneParam {
                    key,
                    text: 0,
                    number: *v,
                    pad: 0,
                },
                ParamSource::Text(t) => SceneParam {
                    key,
                    text: named(&mut texts, t),
                    number: 0.0,
                    pad: 0,
                },
            });
        }
        let t = n.local;
        records.push(SceneNode {
            kind: named(&mut texts, &n.kind),
            name: named(&mut texts, &n.name),
            model: named(&mut texts, &n.model),
            parent: n
                .parent
                .map_or(NO_PARENT, |p| u32::try_from(p).expect("under 2^32 records")),
            first_param: first,
            param_count: u32::try_from(n.params.len()).expect("under 2^32 parameters"),
            tick: n.tick,
            translation: [t.position.x, t.position.y, t.position.z],
            pad0: 0.0,
            rotation: [t.rotation.x, t.rotation.y, t.rotation.z, t.rotation.w],
            scale: [t.scale.x, t.scale.y, t.scale.z],
            pad1: 0.0,
        });
    }
    // Each name's text once (lower-cased names may come from texts that
    // differ in case: the first is kept).
    texts.sort_by_key(|t| t.0);
    texts.dedup_by_key(|t| t.0);
    let mut table = Vec::with_capacity(texts.len());
    let mut text = Vec::new();
    for (n, t) in &texts {
        table.push(NameText {
            name: n.to_bits(),
            offset: u32::try_from(text.len()).expect("under 4 GiB of text"),
            len: u32::try_from(t.len()).expect("under 4 GiB of text"),
        });
        text.extend_from_slice(t.as_bytes());
    }
    let mut deps: Vec<Name> = records
        .iter()
        .map(SceneNode::model)
        .filter(|m| !m.is_none())
        .collect();
    deps.sort_unstable();
    deps.dedup();
    let mut w = Writer::new(AssetKind::Scene, name, baker_version);
    w.set_key(key)
        .records(SectionKind::SCENE_NODES, &records)
        .records(SectionKind::SCENE_PARAMS, &params)
        .records(SectionKind::NAME_TEXT, &table)
        .bytes(SectionKind::TEXT, &text)
        .dependencies(&deps);
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    fn node(kind: &str, parent: Option<usize>, x: f32) -> NodeSource {
        NodeSource {
            kind: kind.into(),
            name: String::new(),
            model: String::new(),
            parent,
            local: Transform::from_translation(Vec3::new(x, 0.0, 0.0)),
            tick: 0,
            params: Vec::new(),
        }
    }

    fn parse(bytes: &[u8], buf: &mut AlignedBytes) -> Result<Scene, FormatError> {
        buf.resize(bytes.len()).copy_from_slice(bytes);
        let file = BakedFile::parse(buf.as_bytes())?;
        read(&file).map(|v| v.to_owned())
    }

    #[test]
    fn round_trip() {
        let mut boss = node("Boss", None, 1.0);
        boss.name = "big_one".into();
        boss.model = "models/boss.gltf".into();
        boss.params = vec![
            ("hp".into(), ParamSource::Number(400.0)),
            ("drops".into(), ParamSource::Text("items/key".into())),
        ];
        let mut gun = node("turret", Some(0), 2.0);
        gun.params = vec![("hp".into(), ParamSource::Number(40.0))];
        gun.tick = 30;
        let bytes = write(name!("s.scene"), 1, 7, &[boss, gun]);
        let mut buf = AlignedBytes::new();
        let scene = parse(&bytes, &mut buf).unwrap();
        let v = scene.view();
        assert_eq!(v.nodes.len(), 2);
        assert_eq!(v.nodes[0].kind(), name!("boss"), "names are lower-cased");
        assert_eq!(v.text(name!("boss")), Some("Boss"));
        assert_eq!(v.nodes[0].model(), name!("models/boss.gltf"));
        assert_eq!(v.nodes[0].name(), name!("big_one"));
        assert_eq!(v.nodes[1].parent(), Some(0));
        assert_eq!(v.nodes[1].tick, 30);
        assert_eq!(v.nodes[1].local().position.x, 2.0);
        let p = v.params_of(&v.nodes[0]);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].key, p[0].number), (name!("hp").to_bits(), 400.0));
        assert_eq!(p[1].text, name!("items/key").to_bits());
        assert_eq!(v.text(name!("items/key")), Some("items/key"));
        assert_eq!(v.params_of(&v.nodes[1])[0].number, 40.0);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        assert_eq!(
            file.dependencies().unwrap(),
            [name!("models/boss.gltf").to_bits()]
        );
    }

    #[test]
    fn bad_records_are_refused() {
        let mut buf = AlignedBytes::new();
        // A parent after its child: built by hand (`write` refuses).
        let mut bytes = write(
            name!("s"),
            1,
            0,
            &[node("a", None, 0.0), node("b", Some(0), 0.0)],
        );
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let (entry, _) = file.find(SectionKind::SCENE_NODES).unwrap();
        // Record 1's parent field: 88 bytes in, after three names.
        let at = entry.offset as usize + 88 + 24;
        bytes[at..at + 4].copy_from_slice(&5u32.to_le_bytes());
        // A good checksum over the bad record: only the checks catch it.
        let sum = xxhash_rust::xxh3::xxh3_64(&bytes[16..]);
        bytes[8..16].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(
            parse(&bytes, &mut buf).unwrap_err(),
            FormatError::Invalid("scene node")
        );
    }
}
