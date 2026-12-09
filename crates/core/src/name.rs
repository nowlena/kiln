//! [`Name`]: an asset's path, hashed to 64 bits (D101).

use std::fmt;

/// An asset's name: the XXH3-64 hash of its path relative to the assets
/// folder, `/`-separated and lower-cased (D101).
///
/// Like a URL's path used as a key, but stored as one number: comparing
/// two names is one compare, and the game keeps no strings. Write a
/// literal name with [`name!`](crate::name!), which hashes it while
/// compiling; [`Name::new`] does the same at run time (tools, tests,
/// names built from data).
///
/// Parts of one source file are named with `#`:
/// `models/sponza.gltf#mesh/12`, `models/sponza.gltf#material/arch`.
///
/// Only ASCII letters are lower-cased, and `\` becomes `/`, so
/// `Textures\Brick.PNG` and `textures/brick.png` are one name (Windows
/// folders ignore case). With 64 bits, a 1% chance of any two names
/// colliding needs ~610 million names; the baker refuses to bake if two
/// of a game's names collide.
///
/// ```
/// use kiln_core::{Name, name};
/// const BRICK: Name = name!("textures/brick.png");
/// assert_eq!(BRICK, Name::new("Textures\\Brick.png"));
/// assert_ne!(BRICK, name!("textures/brick2.png"));
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Name(u64);

impl Name {
    /// No name: the hash 0, which no path gives in practice. Baked files
    /// use it for "no texture" and the like.
    pub const NONE: Name = Name(0);

    /// The name of `path`, hashed now. Allocates nothing.
    #[must_use]
    pub fn new(path: &str) -> Name {
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        let mut buf = [0u8; 64];
        for chunk in path.as_bytes().chunks(buf.len()) {
            let out = &mut buf[..chunk.len()];
            for (o, &b) in out.iter_mut().zip(chunk) {
                *o = normalize(b);
            }
            hasher.update(out);
        }
        Name(hasher.digest())
    }

    /// The name with this hash: for names read back from a file.
    #[must_use]
    #[inline]
    pub const fn from_bits(bits: u64) -> Name {
        Name(bits)
    }

    /// The hash, for writing to a file.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> u64 {
        self.0
    }

    /// Whether this is [`Name::NONE`].
    #[must_use]
    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Used by [`name!`](crate::name!): the hash of bytes already
    /// normalized by [`normalized`].
    #[doc(hidden)]
    #[must_use]
    pub const fn from_normalized(bytes: &[u8]) -> Name {
        Name(xxhash_rust::const_xxh3::xxh3_64(bytes))
    }
}

/// One byte of a path as [`Name`] hashes it.
const fn normalize(b: u8) -> u8 {
    if b == b'\\' {
        b'/'
    } else {
        b.to_ascii_lowercase()
    }
}

/// Used by [`name!`](crate::name!): `path`'s bytes, normalized, in an
/// array the compiler can hash.
#[doc(hidden)]
#[must_use]
pub const fn normalized<const N: usize>(path: &str) -> [u8; N] {
    let bytes = path.as_bytes();
    assert!(bytes.len() == N, "name!: length mismatch");
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = normalize(bytes[i]);
        i += 1;
    }
    out
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Name({:#018x})", self.0)
    }
}

/// The [`Name`] of an asset path, worked out while compiling:
/// `name!("textures/brick.png")`. Usable in `const` items.
#[macro_export]
macro_rules! name {
    ($path:expr) => {{
        const PATH: &str = $path;
        const BYTES: [u8; PATH.len()] = $crate::name::normalized::<{ PATH.len() }>(PATH);
        const NAME: $crate::Name = $crate::Name::from_normalized(&BYTES);
        NAME
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_time_matches_run_time() {
        assert_eq!(name!("textures/brick.png"), Name::new("textures/brick.png"));
        assert_eq!(name!(""), Name::new(""));
        assert_eq!(
            name!("models/sponza.gltf#mesh/12"),
            Name::new("models/sponza.gltf#mesh/12")
        );
    }

    #[test]
    fn case_and_separators_are_ignored() {
        let a = Name::new("textures/brick.png");
        assert_eq!(a, Name::new("Textures/Brick.PNG"));
        assert_eq!(a, Name::new("textures\\brick.png"));
        assert_eq!(a, name!("TEXTURES\\BRICK.PNG"));
        assert_ne!(a, Name::new("textures/brick.png "));
        // Only ASCII is folded: other letters keep their case.
        assert_ne!(Name::new("é"), Name::new("É"));
    }

    /// Long paths cross the 64-byte chunks `Name::new` lowers through.
    #[test]
    fn long_paths() {
        let long = "Some/Very/Long/Folder/Structure/That/Goes/On/And/On/For/More/Than/One/Hundred/Bytes/asset.PNG";
        assert!(long.len() > 64);
        assert_eq!(Name::new(long), Name::new(&long.to_ascii_lowercase()));
        assert_eq!(
            Name::new(long),
            name!(
                "Some/Very/Long/Folder/Structure/That/Goes/On/And/On/For/More/Than/One/Hundred/Bytes/asset.PNG"
            )
        );
    }

    /// The hash is XXH3-64 of the lower-cased bytes, fixed by its
    /// specification: baked files written today must load tomorrow.
    #[test]
    fn golden() {
        assert_eq!(Name::new("").to_bits(), 0x2d06_8005_38d3_94c2);
        assert_eq!(
            Name::new("textures/brick.png").to_bits(),
            xxhash_rust::xxh3::xxh3_64(b"textures/brick.png")
        );
        assert!(!Name::new("").is_none());
        assert!(Name::NONE.is_none());
        assert_eq!(Name::from_bits(5).to_bits(), 5);
        assert_eq!(
            format!("{:?}", Name::from_bits(255)),
            "Name(0x00000000000000ff)"
        );
    }
}
