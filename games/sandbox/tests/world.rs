//! Phase 12's "done when", as a test: a scene file loads into things the
//! player can move (G carries a tower), save (F3) and load back (F4)
//! after a restart (R); the whole run then replays exactly, from tick 0
//! and from a snapshot (D113). No GPU: the ticks only.

use kiln::input::{InputState, Key};
use kiln::math::{Transform, Vec3};
use kiln::platform::{Frame, FrameHandler, WindowState};
use kiln::replay::Recording;
use kiln::runtime::Runner;
use kiln::world::save::SaveFile;
use kiln_format::scene::{NodeSource, ParamSource};
use sandbox::Sandbox;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn folder() -> PathBuf {
    let d = std::env::temp_dir().join(format!("kiln-sandbox-world-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A baked `levels/arena.scene`: a slowing tower 8 m in front of the
/// start, a poison tower far off, and a prop on the first.
fn arena(dir: &Path) {
    let tower = |x: f32, z: f32, effect: &str| NodeSource {
        kind: "tower".into(),
        name: String::new(),
        model: String::new(),
        parent: None,
        local: Transform::from_translation(Vec3::new(x, 0.0, z)),
        tick: 0,
        params: vec![
            ("effect".into(), ParamSource::Text(effect.into())),
            ("radius".into(), ParamSource::Number(10.0)),
        ],
    };
    let mut prop = tower(0.0, 0.0, "");
    prop.kind = "prop".into();
    prop.parent = Some(0);
    prop.local = Transform::from_translation(Vec3::Y);
    prop.params.clear();
    let mut mystery = prop.clone();
    mystery.kind = "dragon".into();
    let name = kiln::name!("levels/arena.scene");
    let nodes = [
        tower(0.0, 20.0, "slow"),
        prop,
        tower(-40.0, -40.0, "poison"),
        mystery,
    ];
    let bytes = kiln_format::scene::write(name, 1, 0, &nodes);
    std::fs::create_dir_all(dir.join("levels")).unwrap();
    std::fs::write(
        dir.join(kiln_format::LooseFileName::new(name).as_str()),
        bytes,
    )
    .unwrap();
}

/// Drives a runner one tick per frame (1/60 s exactly).
struct Driver {
    input: InputState,
    frame: u64,
}

impl Driver {
    fn new() -> Driver {
        Driver {
            input: InputState::default(),
            frame: 0,
        }
    }

    /// `frames` frames, `keys` tapped in the first.
    fn run(&mut self, runner: &mut Runner<'_>, frames: u64, keys: &[Key]) {
        for n in 0..frames {
            let keys = if n == 0 { keys } else { &[] };
            for &k in keys {
                self.input.key_event(k, true);
            }
            let dt = Duration::from_nanos(16_666_667);
            let window = WindowState::new(1280, 720);
            let mut f = Frame::headless(&self.input, None, None, window, dt, self.frame);
            runner.frame(&mut f);
            for &k in keys {
                self.input.key_event(k, false);
            }
            self.input.end_tick();
            self.frame += 1;
        }
    }

    /// Plays `rec` to its end: the game is back where it was.
    fn replay(&mut self, runner: &mut Runner<'_>, rec: Recording) {
        runner.play(rec).expect("plays");
        while runner.replay_progress().is_some() {
            self.run(runner, 1, &[]);
        }
        let r = runner.last_replay().expect("a report");
        assert_eq!(
            (r.diverged, r.checked, r.finished),
            (None, true, true),
            "{r:?}"
        );
    }
}

fn tower(game: &Sandbox, record: u32) -> Vec3 {
    game.towers().find(|t| t.0 == record).expect("the tower").1
}

/// The runner borrows the game while it runs, so each step ends the
/// runner to look, and the next replays the recording so far to get back
/// to the same state (which checks the replay on the way).
#[test]
fn a_scene_loads_into_things_to_move_save_and_load() {
    let dir = folder();
    arena(&dir);
    let save = dir.join("slot.save");
    let mut game = Sandbox::new();
    game.open_assets(&dir).expect("opens");
    game.set_save_path(save.clone());
    let mut config = sandbox::config();
    config.seed = Some(11);
    config.snapshot_every = 60;
    let mut d = Driver::new();

    // G at the start (camera at z = 28): the tower at z = 20 is in reach.
    // It is carried 6 m ahead of the camera, and put down there.
    let mut runner = Runner::new(&config, &mut game);
    d.run(&mut runner, 10, &[]);
    d.run(&mut runner, 1, &[Key::G]);
    d.run(&mut runner, 150, &[]);
    d.run(&mut runner, 1, &[Key::G]);
    let rec = runner.recording().clone();
    drop(runner);
    assert_eq!(game.towers().count(), 2, "the dragon has no spawner");
    assert_eq!(tower(&game, 0), Vec3::new(0.0, 0.0, 22.0));
    assert_eq!(tower(&game, 2), Vec3::new(-40.0, 0.0, -40.0));

    // F3 saves; R restarts: the tower is back where the scene says.
    let mut runner = Runner::new(&config, &mut game);
    d.replay(&mut runner, rec);
    d.run(&mut runner, 1, &[Key::F3]);
    d.run(&mut runner, 200, &[]);
    d.run(&mut runner, 1, &[Key::R]);
    d.run(&mut runner, 5, &[]);
    let rec = runner.recording().clone();
    drop(runner);
    assert!(game.note().starts_with("saved"), "{}", game.note());
    assert_eq!(tower(&game, 0), Vec3::new(0.0, 0.0, 20.0));
    let bytes = std::fs::read(&save).unwrap();
    let file = SaveFile::read(&bytes, kiln::name!("sandbox")).expect("a good save");
    assert_eq!(file.version(), 1);
    // Field 7: every monster, 5 floats each.
    let monsters = file
        .fields()
        .map(Result::unwrap)
        .find(|f| f.number == 7)
        .and_then(|f| f.f32s().map(|v| v.len()));
    assert_eq!(monsters, Some(5 * sandbox::MONSTERS));

    // F4 loads it: the tower where it was put down, the whole crowd back.
    let mut runner = Runner::new(&config, &mut game);
    d.replay(&mut runner, rec);
    d.run(&mut runner, 1, &[Key::F4]);
    d.run(&mut runner, 20, &[]);
    let rec = runner.recording().clone();
    drop(runner);
    assert!(game.note().starts_with("loaded"), "{}", game.note());
    assert_eq!(tower(&game, 0), Vec3::new(0.0, 0.0, 22.0));
    assert_eq!(game.crowd().len(), sandbox::MONSTERS);

    // The whole run replays exactly (the save file is unchanged), and
    // again from a snapshot taken after the save and before the restart.
    let mut runner = Runner::new(&config, &mut game);
    d.replay(&mut runner, rec);
    let kept: Vec<u64> = runner.snapshot_ticks().collect();
    assert!(kept.len() >= 6, "{kept:?}");
    assert_eq!(runner.seek(330), 300);
    while runner.replay_progress().is_some() {
        d.run(&mut runner, 1, &[]);
    }
    let r = runner.last_replay().unwrap();
    assert_eq!((r.diverged, r.finished), (None, true), "{r:?}");
    drop(runner);
    assert_eq!(tower(&game, 0), Vec3::new(0.0, 0.0, 22.0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Phase 12's numbers for the sandbox's world at steady state (D114):
/// `cargo test -p sandbox --release --test world -- --ignored --nocapture`
/// on an idle machine.
#[test]
#[ignore = "a measurement; run by hand"]
#[allow(clippy::disallowed_methods, reason = "a measurement times itself")]
fn measure_the_world() {
    use kiln::Game;
    use kiln::runtime::Snapshot;
    use std::time::Instant;
    let p50 = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let dir = folder();
    arena(&dir);
    let mut game = Sandbox::new();
    game.open_assets(&dir).expect("opens");
    game.set_save_path(dir.join("m.save"));
    let config = sandbox::config();
    let mut d = Driver::new();
    let mut runner = Runner::new(&config, &mut game);
    // 40 s of play: the effect lists are full and monsters die.
    d.run(&mut runner, 2_400, &[]);
    let mut frames = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        d.run(&mut runner, 1, &[]);
        frames.push(t.elapsed().as_secs_f64() * 1e6);
    }
    let ticks = runner.sim_tick();
    drop(runner);
    println!("sandbox world after {ticks} ticks, {} died:", game.deaths());
    println!(
        "  a frame of one tick (crowd + effects + fake work; no GPU): p50 {:.0} µs",
        p50(&mut frames)
    );
    let mut h = kiln::StateHasher::new();
    let mut hash = Vec::new();
    for _ in 0..50 {
        h.reset();
        let t = Instant::now();
        game.hash_state(&mut h);
        hash.push(t.elapsed().as_secs_f64() * 1e6);
    }
    println!("  hash_state: p50 {:.0} µs", p50(&mut hash));
    let mut snap = Snapshot::new();
    let t = Instant::now();
    game.save_snapshot(&mut snap);
    let first = t.elapsed().as_secs_f64() * 1e6;
    let (mut save, mut load) = (Vec::new(), Vec::new());
    for _ in 0..50 {
        snap.rewind();
        let t = Instant::now();
        game.save_snapshot(&mut snap);
        save.push(t.elapsed().as_secs_f64() * 1e6);
        snap.rewind();
        let t = Instant::now();
        game.load_snapshot(&snap);
        load.push(t.elapsed().as_secs_f64() * 1e6);
    }
    println!(
        "  snapshot: first {first:.0} µs (allocates), then save p50 {:.0} µs, load p50 {:.0} µs",
        p50(&mut save),
        p50(&mut load)
    );
    let t = Instant::now();
    game.save(ticks);
    let saved = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    game.load();
    let loaded = t.elapsed().as_secs_f64() * 1e3;
    let size = std::fs::metadata(dir.join("m.save")).unwrap().len();
    println!(
        "  save game: {:.1} MB, written in {saved:.1} ms, loaded in {loaded:.1} ms ({})",
        size as f64 / 1e6,
        game.note()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
