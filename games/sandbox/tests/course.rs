//! Phase 13 end to end: the sandbox's character walks its course through
//! the real `Runner` (headless frames, the crowd on the pool), and the
//! course's glTF in `assets/` still matches the code that builds it.

use kiln::input::{InputState, Key};
use kiln::math::Vec3;
use kiln::physics::Level;
use kiln::platform::{Frame, FrameHandler, WindowState};
use kiln::runtime::Runner;
use sandbox::Sandbox;
use sandbox::course::{self, START};
use std::path::PathBuf;
use std::time::Duration;

fn asset(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/levels")
        .join(name)
}

#[test]
fn the_course_file_matches_the_code() {
    let (json, bin) = course::gltf(&course::triangles(&course::blocks()));
    let on_disk = std::fs::read_to_string(asset("course.gltf")).expect("course.gltf");
    assert!(
        on_disk == json && std::fs::read(asset("course.bin")).ok() == Some(bin),
        "assets/levels/course.gltf is out of date: run\n  \
         cargo test -p sandbox --test course -- --ignored write_the_course"
    );
}

/// Rewrites `assets/levels/course.gltf` and `course.bin` from the code.
#[test]
#[ignore = "writes the course's glTF; run by hand after changing course.rs"]
fn write_the_course() {
    let tris = course::triangles(&course::blocks());
    let (json, bin) = course::gltf(&tris);
    std::fs::write(asset("course.gltf"), json).expect("writes");
    std::fs::write(asset("course.bin"), bin).expect("writes");
    println!("wrote {} triangles", tris.len());
}

#[test]
fn the_built_level_holds_the_course() {
    let tris = course::triangles(&course::blocks());
    let level = Level::build(&tris);
    assert_eq!(level.triangles().len(), tris.len(), "no degenerate boxes");
    // The floor under the start, the top of the stairs' platform.
    let down = |x: f32, z: f32| {
        level
            .ray(Vec3::new(x, 10.0, z), Vec3::NEG_Y, 20.0)
            .map(|h| h.point.y)
    };
    assert_eq!(down(START.x, START.z), Some(0.0));
    assert_eq!(down(-32.8, 26.0), Some(2.0));
}

/// Runs `frames` 60 Hz frames (a fixed seed: the crowd is the same each
/// run), `keys(i)` saying which keys are held at frame `i`.
fn walk(frames: u64, keys: impl Fn(u64) -> Vec<Key>) -> Sandbox {
    let mut game = Sandbox::new();
    let mut config = sandbox::config();
    config.seed = Some(0x5EED);
    {
        let mut runner = Runner::new(&config, &mut game);
        let mut input = InputState::default();
        let mut held: Vec<Key> = Vec::new();
        let window = WindowState::new(1280, 720);
        for i in 0..frames {
            let now = keys(i);
            for k in &held {
                if !now.contains(k) {
                    input.key_event(*k, false);
                }
            }
            for k in &now {
                if !held.contains(k) {
                    input.key_event(*k, true);
                }
            }
            held = now;
            let dt = Duration::from_nanos(16_666_667);
            let mut f = Frame::headless(&input, None, None, window, dt, i);
            runner.frame(&mut f);
            input.end_tick();
        }
    }
    game
}

#[test]
fn the_character_climbs_the_stairs_and_walks_down_the_ramp() {
    // V to walk; W (north, the camera looks along −Z) to the stairs' lane
    // at z = 26, then A (west) up the stairs, over the platform, down the
    // 20° ramp.
    let game = walk(420, |i| match i {
        0..=1 => vec![Key::V],
        2..=49 => vec![Key::W],
        50..=419 => vec![Key::A],
        _ => vec![],
    });
    let p = game.player();
    assert!(game.walking());
    // 370 ticks west at 5 m/s from x = −24: past the ramp's foot (−40.5).
    assert!(p.position.x < -42.0, "stopped at {:?}", p.position);
    assert!(
        (p.position.z - 26.0).abs() < 0.5,
        "drifted: {:?}",
        p.position
    );
    assert!(p.grounded && (p.position.y - 0.9).abs() < 0.05, "{p:?}");
}

#[test]
fn the_wall_round_the_clearing_stops_the_character() {
    // A (west) along z = 30, between the lanes and the pillars, through
    // the crowd (which parts), into the wall whose inner face is at
    // x = −66: the character stops a radius and a skin short of it.
    let game = walk(800, |i| match i {
        0..=1 => vec![Key::V],
        2..=799 => vec![Key::A],
        _ => vec![],
    });
    let p = game.player();
    let stop = -66.0 + 0.35 + 0.01;
    assert!(p.position.x > stop - 0.005, "into the wall: {p:?}");
    assert!(p.position.x < stop + 0.05, "didn't reach the wall: {p:?}");
    assert!(p.grounded, "{p:?}");
}
