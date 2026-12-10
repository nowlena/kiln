//! Levels: a static level's collision triangles and the tree of boxes
//! over them (D117), built by `kiln-physics` (in `kiln-bake`, or at run
//! time) and read back by it.
//!
//! Two sections: [`SectionKind::LEVEL_NODES`] (32-byte [`LevelNode`]s,
//! the root first) and [`SectionKind::LEVEL_TRIANGLES`] (36-byte
//! [`LevelTriangle`]s in leaf order). [`check`] proves the tree is a
//! tree before anything walks it.

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;

/// One box of a level's tree. A leaf (`count > 0`) holds triangles
/// `first..first + count`; an inner node (`count == 0`) has its children
/// at `first` and `first + 1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LevelNode {
    /// The box's low corner.
    pub min: [f32; 3],
    /// A leaf's first triangle, or an inner node's left child.
    pub first: u32,
    /// The box's high corner.
    pub max: [f32; 3],
    /// A leaf's triangle count; 0 for an inner node.
    pub count: u32,
}

const _: () = assert!(size_of::<LevelNode>() == 32);

/// One collision triangle: corners `a`, `b`, `c` as nine numbers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LevelTriangle {
    /// `[ax, ay, az, bx, by, bz, cx, cy, cz]`.
    pub corners: [f32; 9],
}

const _: () = assert!(size_of::<LevelTriangle>() == 36);

/// Checks that the nodes form a tree over the triangles no deeper than
/// `max_depth` (the root at depth 0): every child comes after its parent
/// (so there are no loops), every leaf's triangles exist, every number
/// is finite. Returns the deepest leaf's depth. A level with no
/// triangles passes whatever its nodes say (nothing walks them).
///
/// # Errors
/// [`FormatError::Invalid`] naming the first failed check.
pub fn check(
    nodes: &[LevelNode],
    tris: &[LevelTriangle],
    max_depth: usize,
) -> Result<u32, FormatError> {
    if tris.is_empty() {
        return Ok(0);
    }
    if nodes.is_empty() {
        return Err(FormatError::Invalid("level without nodes"));
    }
    if !tris.iter().all(|t| t.corners.iter().all(|f| f.is_finite())) {
        return Err(FormatError::Invalid("level triangle not finite"));
    }
    let mut deepest = 0usize;
    // (node, depth): children always have larger indices, so the walk
    // ends; the stack holds at most one pending child per level.
    let mut stack = Vec::with_capacity(max_depth + 1);
    stack.push((0usize, 0usize));
    while let Some((i, d)) = stack.pop() {
        if d >= max_depth {
            return Err(FormatError::Invalid("level tree too deep"));
        }
        let n = &nodes[i];
        if !n.min.iter().chain(&n.max).all(|f| f.is_finite()) {
            return Err(FormatError::Invalid("level node not finite"));
        }
        if n.count > 0 {
            let end = u64::from(n.first) + u64::from(n.count);
            if end > tris.len() as u64 {
                return Err(FormatError::Invalid("level leaf past its triangles"));
            }
            deepest = deepest.max(d);
        } else {
            let c = n.first as usize;
            if c <= i || c + 1 >= nodes.len() {
                return Err(FormatError::Invalid("level node's children out of order"));
            }
            stack.push((c + 1, d + 1));
            stack.push((c, d + 1));
        }
    }
    #[allow(clippy::cast_possible_truncation, reason = "under max_depth")]
    Ok(deepest as u32)
}

/// Reads a level file's records (their tree is checked by [`check`],
/// which `kiln_physics::Level::from_records` runs).
///
/// # Errors
/// The first failing check's [`FormatError`].
pub fn read<'a>(
    file: &BakedFile<'a>,
) -> Result<(&'a [LevelNode], &'a [LevelTriangle]), FormatError> {
    file.expect(AssetKind::Level)?;
    let nodes = file.records(SectionKind::LEVEL_NODES)?;
    let tris = file.records(SectionKind::LEVEL_TRIANGLES)?;
    Ok((nodes, tris))
}

/// Writes a level file.
#[must_use]
pub fn write(
    name: Name,
    baker_version: u32,
    key: u64,
    nodes: &[LevelNode],
    tris: &[LevelTriangle],
) -> Vec<u8> {
    let mut w = Writer::new(AssetKind::Level, name, baker_version);
    w.set_key(key)
        .records(SectionKind::LEVEL_NODES, nodes)
        .records(SectionKind::LEVEL_TRIANGLES, tris);
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    fn leaf(first: u32, count: u32) -> LevelNode {
        LevelNode {
            min: [0.0; 3],
            first,
            max: [1.0; 3],
            count,
        }
    }

    #[test]
    fn round_trip_and_checks() {
        let tris = vec![LevelTriangle::default(); 3];
        // Root (inner) → nodes 2 and 3 (node 1 is padding).
        let nodes = vec![leaf(2, 0), leaf(0, 0), leaf(0, 2), leaf(2, 1)];
        assert_eq!(check(&nodes, &tris, 64), Ok(1));
        let bytes = write(name!("levels/a.gltf#level"), 1, 7, &nodes, &tris);
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let (n, t) = read(&file).unwrap();
        assert_eq!((n, t), (&nodes[..], &tris[..]));

        let mut looped = nodes.clone();
        looped[0].first = 0;
        assert!(check(&looped, &tris, 64).is_err());
        let mut past = nodes.clone();
        past[3].count = 9;
        assert!(check(&past, &tris, 64).is_err());
        assert!(check(&nodes, &tris, 1).is_err(), "too deep");
        let mut nan = tris.clone();
        nan[0].corners[4] = f32::NAN;
        assert!(check(&nodes, &nan, 64).is_err());
        assert_eq!(check(&[], &[], 64), Ok(0));
    }
}
