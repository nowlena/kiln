//! Scenes (D113): `.scene` text files and glTF nodes with a `kind`
//! custom property, into [`kiln_format::scene`] records.
//!
//! ## The text form
//! One thing per line; `#` starts a comment:
//!
//! ```text
//! # kind     x    y    z     then key=value, any order
//! boss       0    4  -30     name=boss model=models/boss.gltf hp=400
//! turret    -2    1    0     parent=boss hp=40 yaw=90
//! crate      5    0    3     model=models/crate.gltf scale=1.5 tick=120
//! ```
//!
//! Keys the engine reads itself: `name` (for `parent` and the game),
//! `parent` (an earlier line's `name`; the place is then relative to it),
//! `model` (an asset path), `yaw` / `pitch` / `roll` (degrees, about Y,
//! X, Z, applied in that order: roll, then pitch, then yaw), `scale` (one
//! number, or `x,y,z`) and `tick` (when it is due, for waves). Every other
//! key is a parameter for the game's spawner: a number (`true`/`false`
//! are 1/0) or a name.
//!
//! ## The glTF form
//! In Blender, give an object a custom property `kind` (and any others:
//! `hp`, `model`, ...); exported glTF keeps them as the node's `extras`.
//! Each node with a `kind` becomes a record, placed relative to its
//! nearest ancestor that has one (or the scene). The glTF's meshes are
//! still baked as its model, so one file can be a level's geometry and its
//! spawn points. The scene is named `<file>#scene`.

use kiln_format::scene::{NodeSource, ParamSource};
use kiln_math::{Quat, Transform, Vec3};

/// Degrees to radians.
fn radians(deg: f32) -> f32 {
    deg * (std::f32::consts::PI / 180.0)
}

fn parse_number(word: &str) -> Option<f32> {
    match word {
        "true" => Some(1.0),
        "false" => Some(0.0),
        _ => word.parse::<f32>().ok().filter(|v| v.is_finite()),
    }
}

/// Parses a `.scene` text file.
///
/// # Errors
/// The first bad line, with its number and what is wrong.
pub fn parse_text(text: &str) -> Result<Vec<NodeSource>, String> {
    let mut nodes: Vec<NodeSource> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut words = line.split_whitespace();
        let kind = words.next().unwrap_or_default();
        if kind.contains('=') {
            return Err(format!(
                "line {n}: starts with `{kind}`; a line starts with a kind"
            ));
        }
        let mut xyz = [0.0f32; 3];
        for (k, v) in xyz.iter_mut().enumerate() {
            let w = words
                .next()
                .ok_or_else(|| format!("line {n}: `{kind}` needs x y z after it"))?;
            *v = parse_number(w)
                .ok_or_else(|| format!("line {n}: `{w}` isn't a number (coordinate {k})"))?;
        }
        let mut node = NodeSource {
            kind: kind.to_string(),
            name: String::new(),
            model: String::new(),
            parent: None,
            local: Transform::from_translation(Vec3::new(xyz[0], xyz[1], xyz[2])),
            tick: 0,
            params: Vec::new(),
        };
        let (mut yaw, mut pitch, mut roll) = (0.0, 0.0, 0.0);
        for w in words {
            let (key, value) = w
                .split_once('=')
                .ok_or_else(|| format!("line {n}: `{w}` should be key=value"))?;
            if key.is_empty() || value.is_empty() {
                return Err(format!("line {n}: `{w}` should be key=value"));
            }
            let number = |what: &str| {
                parse_number(value)
                    .ok_or_else(|| format!("line {n}: {what} `{value}` isn't a number"))
            };
            match key {
                "name" => node.name = value.to_string(),
                "model" => node.model = value.to_string(),
                "parent" => {
                    let p = nodes.iter().rposition(|o| o.name == value).ok_or_else(|| {
                        format!("line {n}: no earlier line is named `{value}` (parent)")
                    })?;
                    node.parent = Some(p);
                }
                "yaw" => yaw = number("yaw")?,
                "pitch" => pitch = number("pitch")?,
                "roll" => roll = number("roll")?,
                "scale" => {
                    let parts: Vec<&str> = value.split(',').collect();
                    let s = match parts[..] {
                        [_] => Vec3::splat(number("scale")?),
                        [a, b, c] => {
                            let p = |t: &str| {
                                parse_number(t)
                                    .ok_or_else(|| format!("line {n}: scale `{value}` isn't x,y,z"))
                            };
                            Vec3::new(p(a)?, p(b)?, p(c)?)
                        }
                        _ => return Err(format!("line {n}: scale `{value}`: one number or x,y,z")),
                    };
                    node.local.scale = s;
                }
                "tick" => {
                    node.tick = value
                        .parse()
                        .map_err(|_| format!("line {n}: tick `{value}` isn't a whole number"))?;
                }
                _ => {
                    let v = match parse_number(value) {
                        Some(x) => ParamSource::Number(x),
                        None => ParamSource::Text(value.to_string()),
                    };
                    node.params.push((key.to_string(), v));
                }
            }
        }
        node.local.rotation = Quat::from_rotation_y(radians(yaw))
            * Quat::from_rotation_x(radians(pitch))
            * Quat::from_rotation_z(radians(roll));
        nodes.push(node);
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_become_records() {
        let text = "\
# a comment line
boss   0 4 -30   name=boss model=models/Boss.gltf hp=400 angry=true
turret -2 1 0    parent=boss hp=40 yaw=90 drops=items/key   # trailing comment

crate  5 0 3     scale=1.5 tick=120
wall   0 0 0     scale=4,1,0.5 roll=180
";
        let n = parse_text(text).unwrap();
        assert_eq!(n.len(), 4);
        assert_eq!(n[0].kind, "boss");
        assert_eq!(n[0].name, "boss");
        assert_eq!(n[0].model, "models/Boss.gltf");
        assert_eq!(
            n[0].params,
            [
                ("hp".to_string(), ParamSource::Number(400.0)),
                ("angry".to_string(), ParamSource::Number(1.0)),
            ]
        );
        assert_eq!(n[1].parent, Some(0));
        assert_eq!(n[1].local.position, Vec3::new(-2.0, 1.0, 0.0));
        // Yaw 90°: -Z (ahead) turns to -X.
        let ahead = n[1].local.rotation * Vec3::NEG_Z;
        assert!(ahead.abs_diff_eq(Vec3::NEG_X, 1e-6), "{ahead:?}");
        assert_eq!(
            n[1].params[1],
            ("drops".to_string(), ParamSource::Text("items/key".into()))
        );
        assert_eq!(n[2].local.scale, Vec3::splat(1.5));
        assert_eq!(n[2].tick, 120);
        assert_eq!(n[3].local.scale, Vec3::new(4.0, 1.0, 0.5));
    }

    #[test]
    fn mistakes_name_their_line() {
        let err = |t: &str| parse_text(t).unwrap_err();
        assert!(err("a 1 2\n").contains("line 1"), "{}", err("a 1 2\n"));
        assert!(err("\na 1 2 x\n").contains("line 2"));
        assert!(err("a 1 2 3 hp\n").contains("key=value"));
        assert!(err("a 1 2 3 parent=nobody\n").contains("nobody"));
        assert!(err("a 1 2 3 yaw=left\n").contains("yaw"));
        assert!(err("a 1 2 3 scale=1,2\n").contains("scale"));
        assert!(err("a 1 2 3 tick=-4\n").contains("tick"));
        assert!(err("hp=3 1 2 3\n").contains("starts with a kind"));
        // A parent must come first: names later in the file don't count.
        assert!(err("a 0 0 0 parent=b\nb 0 0 0 name=b\n").contains("line 1"));
    }
}
