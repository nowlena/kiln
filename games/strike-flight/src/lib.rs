//! **Strike Flight**: kiln's first game (Phase 15), a vertical
//! shoot-'em-up. Fly up a hazy valley, shoot down red planes and ground
//! guns, pick up green gems for a wider gun, beat the bomber and then the
//! boss.
//!
//! How it is put together:
//! - [`sim`]: the simulation, stepped 60 times a second from the tick's
//!   controls; hashed and snapshotted, so runs replay exactly (Phase 8).
//! - [`level`] and [`pattern`]: the level and the bullet patterns, read
//!   from `assets/data/` (D134).
//! - [`view`]: the simulation written into instances, the camera, the
//!   ground; [`models`]: every shape, built in code (D131).
//! - [`synth`] and [`sounds`]: sound effects made at start-up (D136).
//! - This file: the [`Game`] the engine runs, the screens (title, pause,
//!   game over, replays; D137), the HUD and the high scores.
//!
//! The screens aren't simulation: they run in `render` on the frame's
//! keys. A run is a recording: starting one asks the runtime to reset
//! the game and record from tick 0; "watch" asks it to play the last
//! seconds back from a snapshot.

pub mod level;
pub mod models;
pub mod pattern;
pub mod sim;
pub mod sounds;
pub mod synth;
pub mod view;

use kiln::assets::{Assets, DataHandle};
use kiln::input::{Action, ActionMap, Axis, Key};
use kiln::math::{Color, LinearRgba, Vec2};
use kiln::render::{Canvas, CanvasRenderer, Gpu, Light, MeshRenderer};
use kiln::trace::zone;
use kiln::{Config, Formats, Game, RenderCtx, Snapshot, StateHasher, UpdateCtx};
use level::{Kind, Script};
use sim::{Controls, Phase, Sim};
use std::fmt::Write as _;
use std::path::PathBuf;
use view::View;

/// Hold to fire.
pub const FIRE: Action = Action(0);
/// Drop a bomb.
pub const BOMB: Action = Action(1);
/// Hold to move slowly.
pub const SLOW: Action = Action(2);
/// Left and right.
pub const MOVE_X: Axis = Axis(0);
/// Up and down the screen (down is positive).
pub const MOVE_Y: Axis = Axis(1);

/// The game's keys (D138): arrows or WASD to move, Z, Space or J to
/// fire, X or K to bomb, Shift to fly slowly. Actions, so replays record
/// them (D47).
#[must_use]
pub fn bindings() -> ActionMap {
    let mut m = ActionMap::new();
    m.bind(FIRE, Key::Z)
        .bind(FIRE, Key::Space)
        .bind(FIRE, Key::J)
        .bind(BOMB, Key::X)
        .bind(BOMB, Key::K)
        .bind(SLOW, Key::ShiftLeft)
        .bind(SLOW, Key::ShiftRight)
        .bind_axis(MOVE_X, Key::Left, Key::Right)
        .bind_axis(MOVE_X, Key::A, Key::D)
        .bind_axis(MOVE_Y, Key::Up, Key::Down)
        .bind_axis(MOVE_Y, Key::W, Key::S);
    m
}

/// The game's [`Config`]: its name, keys, a snapshot every 5 seconds (so
/// "watch" starts close to where it was asked), no overlay at start.
/// Escape is the game's own (the pause menu).
#[must_use]
pub fn config() -> Config {
    let mut c = Config {
        actions: bindings(),
        overlay: false,
        name: "strike-flight".into(),
        // Replays of other level data can't match: the data is part of
        // the build id the replay checks (D134).
        build_id: format!(
            "{}+{:016x}",
            env!("CARGO_PKG_VERSION"),
            Script::fingerprint(level::LEVEL, level::PATTERNS)
        ),
        snapshot_every: 300,
        ..Config::default()
    };
    c.window.title = "Strike Flight".into();
    c.window.quit_on_escape = false;
    c
}

/// Which screen is up. Not simulation: the screens run in `render`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The title: ticks paused, the ground drifting by.
    Title,
    /// A run.
    Playing,
    /// The pause menu (ticks paused).
    Paused,
    /// The run is over (won or lost): ticks paused.
    Over,
    /// Watching the end of the last run.
    Watching,
}

/// The best scores, kept in a save file (`kiln_world::save`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighScores {
    /// Best first, at most [`HighScores::KEEP`].
    pub scores: Vec<u64>,
    /// Where they are kept, if anywhere.
    pub path: Option<PathBuf>,
}

/// The save file's game name and its field.
const SCORES_GAME: kiln::Name = kiln::name!("strike-flight");
const F_SCORE: u32 = 1;

impl HighScores {
    /// How many are kept.
    pub const KEEP: usize = 5;

    /// The scores in the file at `path` (none if it's missing or bad).
    #[must_use]
    pub fn load(path: PathBuf) -> HighScores {
        let mut scores = Vec::with_capacity(HighScores::KEEP + 1);
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(file) = kiln::world::save::SaveFile::read(&bytes, SCORES_GAME)
        {
            for f in file.fields().flatten() {
                if f.number == F_SCORE
                    && let Some(s) = f.u64()
                {
                    scores.push(s);
                }
            }
        }
        scores.sort_unstable_by(|a, b| b.cmp(a));
        scores.truncate(HighScores::KEEP);
        HighScores {
            scores,
            path: Some(path),
        }
    }

    /// The default place: `%LOCALAPPDATA%\kiln\strike-flight\scores.save`
    /// on Windows, `~/.local/share/kiln/strike-flight/scores.save`
    /// elsewhere; `KILN_SCORES` overrides it.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("KILN_SCORES") {
            return Some(PathBuf::from(p));
        }
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("XDG_DATA_HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(base.join("kiln").join("strike-flight").join("scores.save"))
    }

    /// The best score.
    #[must_use]
    pub fn best(&self) -> u64 {
        self.scores.first().copied().unwrap_or(0)
    }

    /// Adds `score`; saves if it made the list. Returns its place
    /// (0 = best) if it did.
    pub fn add(&mut self, score: u64) -> Option<usize> {
        if score == 0 {
            return None;
        }
        let at = self
            .scores
            .iter()
            .position(|&s| score > s)
            .unwrap_or(self.scores.len());
        if at >= HighScores::KEEP {
            return None;
        }
        self.scores.insert(at, score);
        self.scores.truncate(HighScores::KEEP);
        if let Some(path) = &self.path {
            let mut w = kiln::world::save::SaveWriter::new(SCORES_GAME, 1);
            for &s in &self.scores {
                w.u64(F_SCORE, s);
            }
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = kiln::world::save::write_file(path, &w.finish()) {
                eprintln!("strike-flight: couldn't save the high scores: {e}");
            }
        }
        Some(at)
    }
}

/// The level files as baked assets, reloaded while the game runs (D105).
struct LiveData {
    level: DataHandle,
    patterns: DataHandle,
    /// Both files' versions when last read.
    read: (u64, u64),
}

/// The GPU side, rebuilt after a lost GPU.
struct Renderers {
    meshes: MeshRenderer,
    canvas: CanvasRenderer,
}

/// Ticks from the run's end to the game-over screen (the explosions
/// play out first).
const OVER_AFTER: u64 = 100;
/// "Watch" plays back this many ticks.
const WATCH: u64 = 600;

/// The game.
pub struct StrikeFlight {
    /// The simulation.
    pub sim: Sim,
    /// The level and patterns the simulation reads.
    pub script: Script,
    assets: Assets,
    data: Option<LiveData>,
    view: View,
    renderers: Option<Renderers>,
    canvas: Canvas,
    text: String,
    sfx: sounds::Sfx,
    /// Which screen is up.
    pub screen: Screen,
    /// Seconds on the title screen (its ground drifts).
    title_time: f32,
    /// The best scores.
    pub scores: HighScores,
    /// Where this run's score placed, once recorded.
    placed: Option<Option<usize>>,
    /// A message for the screen (a level file that didn't parse).
    problem: String,
}

impl Default for StrikeFlight {
    fn default() -> StrikeFlight {
        StrikeFlight::new()
    }
}

impl StrikeFlight {
    /// The game with its built-in level, on the title screen, keeping no
    /// high scores (see [`with_scores`](StrikeFlight::with_scores)).
    #[must_use]
    pub fn new() -> StrikeFlight {
        let mut assets = Assets::new();
        let sim = Sim::new();
        let view = View::new(assets.meshes_mut(), &sim);
        let sfx = sounds::make(assets.sounds_mut());
        StrikeFlight {
            sim,
            script: Script::builtin(),
            assets,
            data: None,
            view,
            renderers: None,
            canvas: Canvas::with_capacity(4096),
            text: String::with_capacity(1024),
            sfx,
            screen: Screen::Title,
            title_time: 0.0,
            scores: HighScores::default(),
            placed: None,
            problem: String::with_capacity(256),
        }
    }

    /// Keeps the high scores in a save file.
    #[must_use]
    pub fn with_scores(mut self, scores: HighScores) -> StrikeFlight {
        self.scores = scores;
        self
    }

    /// Reads the level and patterns from a baked folder or pack
    /// (`KILN_ASSETS`): `kiln-bake games/strike-flight/assets <folder>`.
    /// With `kiln-bake --watch`, saving either file restarts the run with
    /// it (D134). Call before the first frame.
    ///
    /// # Errors
    /// The path can't be opened as baked assets.
    pub fn open_assets(&mut self, path: &std::path::Path) -> Result<(), String> {
        let mut assets = Assets::open(path)?;
        let level = assets.load_data(kiln::name!("data/level.txt"));
        let patterns = assets.load_data(kiln::name!("data/patterns.txt"));
        // The simulation reads them: here before tick 0 (D106).
        assets.wait();
        // The meshes and sounds move into the new store.
        let mut sim = Sim::new();
        std::mem::swap(&mut sim, &mut self.sim);
        self.view = View::new(assets.meshes_mut(), &sim);
        self.sfx = sounds::make(assets.sounds_mut());
        self.sim = sim;
        self.assets = assets;
        self.data = Some(LiveData {
            level,
            patterns,
            read: (0, 0),
        });
        self.reload_data();
        Ok(())
    }

    /// Re-reads the level files if either changed. `true` if the script
    /// was replaced.
    fn reload_data(&mut self) -> bool {
        let Some(d) = &mut self.data else {
            return false;
        };
        let versions = (
            self.assets.data_version(d.level),
            self.assets.data_version(d.patterns),
        );
        if versions == d.read || versions.0 == 0 || versions.1 == 0 {
            return false;
        }
        d.read = versions;
        let _files = kiln::alloc::enter(kiln::alloc::Scope::Assets);
        let text = |h| {
            self.assets
                .data(h)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        };
        let (level, patterns) = (text(d.level), text(d.patterns));
        self.problem.clear();
        match Script::parse(&level, &patterns) {
            Ok(s) => {
                self.script = s;
                true
            }
            Err(e) => {
                let _ = write!(self.problem, "level files: {e}");
                eprintln!("strike-flight: {}", self.problem);
                false
            }
        }
    }

    /// The controls of this tick, from its actions.
    fn controls(ctx: &UpdateCtx<'_>) -> Controls {
        let a = ctx.actions;
        Controls {
            dir: a.axis_pair(MOVE_X, MOVE_Y),
            fire: a.is_down(FIRE),
            bomb: a.was_pressed(BOMB),
            slow: a.is_down(SLOW),
        }
    }

    /// The screen's menus: the frame's keys move between screens and ask
    /// the runtime for runs, pauses and replays (D137).
    fn menus(&mut self, ctx: &mut RenderCtx<'_>) {
        let key = |k: Key| ctx.input.was_pressed(k);
        let confirm = key(Key::Enter) || key(Key::NumpadEnter);
        let back = key(Key::Escape);
        let blip = |s: &Self, ctx: &mut RenderCtx<'_>| s.sfx.menu(ctx.audio);
        if ctx.replay.is_some() {
            self.screen = Screen::Watching;
        }
        match self.screen {
            Screen::Title => {
                ctx.set_paused(true);
                if confirm || key(Key::Space) || key(Key::Z) {
                    blip(self, ctx);
                    self.start(ctx);
                } else if back {
                    ctx.quit();
                }
            }
            Screen::Playing => {
                if back || key(Key::P) {
                    blip(self, ctx);
                    ctx.set_paused(true);
                    self.screen = Screen::Paused;
                } else if let Phase::GameOver(t) | Phase::Cleared(t) = self.sim.phase
                    && self.sim.tick >= t + OVER_AFTER
                {
                    ctx.set_paused(true);
                    self.screen = Screen::Over;
                    if self.placed.is_none() {
                        let _save = kiln::alloc::enter(kiln::alloc::Scope::Assets);
                        self.placed = Some(self.scores.add(self.sim.score));
                    }
                }
            }
            Screen::Paused => {
                if confirm || back || key(Key::P) {
                    blip(self, ctx);
                    ctx.set_paused(false);
                    self.screen = Screen::Playing;
                } else if key(Key::Q) {
                    blip(self, ctx);
                    self.back_to_title(ctx);
                }
            }
            Screen::Over => {
                ctx.set_paused(true);
                if confirm {
                    blip(self, ctx);
                    self.start(ctx);
                } else if key(Key::R) || key(Key::W) {
                    blip(self, ctx);
                    ctx.set_paused(false);
                    // R: the last 10 seconds; W: the whole run.
                    let from = if key(Key::W) {
                        0
                    } else {
                        self.sim.tick.saturating_sub(WATCH)
                    };
                    ctx.play_run_from(from);
                    self.screen = Screen::Watching;
                } else if back {
                    blip(self, ctx);
                    self.back_to_title(ctx);
                }
            }
            Screen::Watching => {
                if ctx.replay.is_none() {
                    // It ended where the run did.
                    ctx.set_paused(true);
                    self.screen = Screen::Over;
                } else if confirm || back || key(Key::Space) {
                    ctx.skip_replay();
                }
            }
        }
    }

    fn start(&mut self, ctx: &mut RenderCtx<'_>) {
        ctx.start_run();
        ctx.set_paused(false);
        self.screen = Screen::Playing;
        self.placed = None;
    }

    fn back_to_title(&mut self, ctx: &mut RenderCtx<'_>) {
        // A fresh simulation behind the title (and a new recording).
        ctx.start_run();
        ctx.set_paused(true);
        self.screen = Screen::Title;
        self.title_time = 0.0;
    }

    /// The HUD and the screens' text into the canvas.
    #[allow(clippy::too_many_lines, reason = "one block per screen")]
    fn build_hud(&mut self, ctx: &RenderCtx<'_>) {
        zone!("strike::hud");
        let (w, h) = ctx.target.size();
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let (w, h) = (w.max(1) as f32, h.max(1) as f32);
        // The play area on screen: the whole window at 16:9 (D132).
        let (pw, ph) = if w / h > 16.0 / 9.0 {
            (h * 16.0 / 9.0, h)
        } else {
            (w, w * 9.0 / 16.0)
        };
        let origin = Vec2::new((w - pw) * 0.5, (h - ph) * 0.5);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small scale"
        )]
        let scale = ((ph / 300.0).round() as u32).max(1);
        #[allow(clippy::cast_precision_loss, reason = "a small scale")]
        let s = scale as f32;
        let c = &mut self.canvas;
        let t = &mut self.text;
        c.clear();
        let white = Color::rgb(240, 242, 246);
        let dim = Color::rgba(240, 242, 246, 170);
        let shade = Color::rgba(10, 12, 18, 150);
        let pad = 8.0 * s;

        // A line of text with a soft backing.
        let label = |c: &mut Canvas, at: Vec2, text: &str, color: Color, scale: u32| {
            #[allow(clippy::cast_precision_loss, reason = "a small scale")]
            let s = scale as f32;
            let size = Canvas::text_size(text, scale);
            c.rect(
                at - Vec2::splat(3.0 * s),
                size + Vec2::splat(6.0 * s),
                shade,
            );
            c.text(at, scale, color, text);
            size
        };

        if self.screen != Screen::Title {
            let sim = &self.sim;
            t.clear();
            let _ = write!(t, "SCORE {:08}", sim.score);
            label(c, origin + Vec2::splat(pad), t, white, scale);
            t.clear();
            let _ = write!(t, "HI {:08}", self.scores.best().max(sim.score));
            let size = Canvas::text_size(t, scale);
            label(c, origin + Vec2::new(pw - size.x - pad, pad), t, dim, scale);
            // Ships, bombs and the gun's level along the bottom.
            t.clear();
            let p = &sim.player;
            let _ = write!(
                t,
                "SHIPS {}   BOMBS {}   GUN {}",
                p.lives,
                p.bombs,
                p.power + 1
            );
            let size = Canvas::text_size(t, scale);
            label(
                c,
                origin + Vec2::new(pad, ph - size.y - pad),
                t,
                white,
                scale,
            );
            // A boss's health across the top.
            for k in [Kind::Bomber, Kind::Boss] {
                let slots = &sim.enemies[Kind::ALL.iter().position(|&x| x == k).unwrap_or(0)];
                for (_, e) in slots.iter() {
                    if e.pos.y > -sim::HALF_H {
                        let bar = Vec2::new(pw * 0.4, 6.0 * s);
                        let at = origin + Vec2::new((pw - bar.x) * 0.5, pad + 2.0 * s);
                        let left = f32::from(e.hp) / f32::from(e.rec.hp.max(1));
                        c.rect(at, bar, shade);
                        c.rect(at, Vec2::new(bar.x * left, bar.y), models::RED);
                        c.rect_outline(at, bar, s, dim);
                    }
                }
            }
        }

        // The screens' own text, centred.
        let mid = origin + Vec2::new(pw, ph) * 0.5;
        let centre = |c: &mut Canvas, y: f32, text: &str, color: Color, scale: u32| {
            let size = Canvas::text_size(text, scale);
            label(c, Vec2::new(mid.x - size.x * 0.5, y), text, color, scale);
        };
        let big = scale * 3;
        #[allow(clippy::cast_precision_loss, reason = "a small scale")]
        let line = 12.0 * s;
        match self.screen {
            Screen::Title => {
                centre(c, mid.y - 7.0 * line, "STRIKE FLIGHT", white, big);
                t.clear();
                let _ = write!(t, "HI SCORE {:08}", self.scores.best());
                centre(c, mid.y - 2.5 * line, t, dim, scale);
                centre(c, mid.y + 0.5 * line, "ENTER  start", white, scale * 2);
                centre(
                    c,
                    mid.y + 3.5 * line,
                    "arrows / WASD  move      Shift  fly slowly",
                    dim,
                    scale,
                );
                centre(
                    c,
                    mid.y + 5.0 * line,
                    "Z / Space  fire      X  bomb      Esc  pause",
                    dim,
                    scale,
                );
                centre(c, mid.y + 6.5 * line, "Esc  quit", dim, scale);
            }
            Screen::Paused => {
                centre(c, mid.y - 3.0 * line, "PAUSED", white, big);
                centre(c, mid.y + 1.0 * line, "ENTER / Esc  carry on", white, scale);
                centre(
                    c,
                    mid.y + 2.5 * line,
                    "Q  give up (back to the title)",
                    dim,
                    scale,
                );
            }
            Screen::Over => {
                let won = matches!(self.sim.phase, Phase::Cleared(_));
                centre(
                    c,
                    mid.y - 5.0 * line,
                    if won { "MISSION COMPLETE" } else { "GAME OVER" },
                    white,
                    big,
                );
                t.clear();
                let _ = write!(t, "SCORE {:08}", self.sim.score);
                centre(c, mid.y - 1.0 * line, t, white, scale * 2);
                if let Some(Some(place)) = self.placed {
                    t.clear();
                    if place == 0 {
                        let _ = write!(t, "a new high score!");
                    } else {
                        let _ = write!(t, "number {} of the best {}", place + 1, HighScores::KEEP);
                    }
                    centre(c, mid.y + 1.5 * line, t, models::EYE, scale);
                }
                centre(c, mid.y + 4.0 * line, "ENTER  fly again", white, scale);
                centre(
                    c,
                    mid.y + 5.5 * line,
                    "R  watch the last 10 seconds",
                    dim,
                    scale,
                );
                centre(c, mid.y + 7.0 * line, "W  watch the whole run", dim, scale);
                centre(c, mid.y + 8.5 * line, "Esc  title", dim, scale);
            }
            Screen::Watching => {
                let (at, end) = ctx.replay.unwrap_or((0, 1));
                centre(c, origin.y + 3.5 * line, "REPLAY", models::EYE, scale * 2);
                centre(c, origin.y + 6.0 * line, "Space  skip", dim, scale);
                // Progress along the bottom.
                #[allow(clippy::cast_precision_loss, reason = "tick counts")]
                let done = (at as f32 / end.max(1) as f32).clamp(0.0, 1.0);
                let bar = Vec2::new(pw * 0.5, 4.0 * s);
                let at = Vec2::new(mid.x - bar.x * 0.5, origin.y + ph - 6.0 * line);
                c.rect(at, bar, shade);
                c.rect(at, Vec2::new(bar.x * done, bar.y), models::EYE);
            }
            Screen::Playing => {}
        }
        if !self.problem.is_empty() {
            label(
                c,
                origin + Vec2::new(pad, ph * 0.5),
                &self.problem,
                models::RED,
                scale,
            );
        }
    }
}

impl Game for StrikeFlight {
    fn setup_gpu(&mut self, gpu: &Gpu, formats: Formats) {
        self.assets.setup_gpu(gpu);
        let mut meshes = MeshRenderer::new(gpu, formats.scene);
        meshes.set_light(Light {
            direction: view::SUN,
            sun: LinearRgba::rgb(1.25, 1.2, 1.12),
            ambient: LinearRgba::rgb(0.24, 0.27, 0.34),
        });
        self.renderers = Some(Renderers {
            meshes,
            canvas: CanvasRenderer::new(gpu, formats.screen, 4096),
        });
    }

    fn reset(&mut self, seed: u64) {
        self.sim.reset(seed);
        self.view.snap_all = true;
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
        zone!("strike::update");
        let c = StrikeFlight::controls(ctx);
        self.sim.step(&self.script, c);
        self.sfx
            .play(ctx.audio, &self.sim.events, self.sim.player.pos.x);
        let scroll = self.sim.scroll(&self.script);
        zone!("strike::write");
        self.view.write(&self.sim, scroll);
    }

    fn hash_state(&self, h: &mut StateHasher) {
        self.sim.hash_into(h);
    }

    fn save_snapshot(&self, s: &mut Snapshot) -> bool {
        s.save(&self.sim);
        true
    }

    fn load_snapshot(&mut self, s: &Snapshot) {
        s.load(&mut self.sim);
        self.view.snap_all = true;
    }

    fn render(&mut self, ctx: &mut RenderCtx<'_>) {
        zone!("strike::render");
        // Level files saved while it runs: the run restarts with them.
        self.assets.poll();
        if self.reload_data() && self.screen == Screen::Playing {
            ctx.start_run_with_seed(self.sim.seed);
        }
        self.menus(ctx);

        // The camera between the last two ticks (D45); on the title, the
        // ground drifts by on the frame's clock.
        let scroll = if self.screen == Screen::Title {
            self.title_time += ctx.dt;
            let s = self.title_time * 2.0;
            self.view.snap_all = true;
            self.view.write(&self.sim, s);
            s
        } else {
            let now = self.sim.scroll(&self.script);
            let before = Sim::scroll_at(&self.script, self.sim.tick.saturating_sub(1));
            before + (now - before) * ctx.alpha
        };
        self.view.ground(self.sim.seed, scroll);
        let (w, h) = ctx.target.size();
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let aspect = w.max(1) as f32 / h.max(1) as f32;
        let (view, proj) = view::camera(scroll, aspect);
        ctx.set_camera(&view, &proj);
        let view_proj = proj * view;
        self.build_hud(ctx);
        counter_stats(&self.sim);

        let Renderers { meshes, canvas } =
            self.renderers.as_mut().expect("setup_gpu wasn't called");
        self.assets.update(ctx.encoder());
        ctx.set_problems(self.assets.problems());
        let stores = self.assets.stores().expect("setup_gpu wasn't called");
        meshes.prepare(
            ctx.encoder(),
            stores.meshes,
            stores.materials,
            stores.textures,
            &mut self.view.instances,
            &view_proj,
        );
        {
            let haze = LinearRgba::rgb(0.34, 0.38, 0.44);
            let mut pass = ctx.scene_pass(haze, "scene");
            meshes.draw(&mut pass);
        }
        {
            let mut pass = ctx.pass(None, "hud");
            canvas.draw(&mut pass, &self.canvas);
        }
    }

    fn sounds(&mut self) -> Option<&mut kiln::audio::Sounds> {
        Some(self.assets.sounds_mut())
    }
}

/// The overlay's counters (F1).
fn counter_stats(sim: &Sim) {
    kiln::trace::counter!("bullets", sim.bullet_count());
    kiln::trace::counter!("shots", sim.shots.alive());
    kiln::trace::counter!("shards", sim.shards.alive());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_scores_keep_the_best_five_in_order() {
        let mut h = HighScores::default();
        for s in [500, 100, 900, 0, 300, 700, 200] {
            h.add(s);
        }
        assert_eq!(h.scores, [900, 700, 500, 300, 200]);
        assert_eq!(h.add(50), None);
        assert_eq!(h.add(1000), Some(0));
        assert_eq!(h.best(), 1000);
    }

    #[test]
    fn high_scores_survive_a_save() {
        let dir = std::env::temp_dir().join(format!("strike-scores-{}", std::process::id()));
        let path = dir.join("scores.save");
        let mut h = HighScores::load(path.clone());
        assert!(h.scores.is_empty());
        h.add(1234);
        h.add(99);
        assert_eq!(HighScores::load(path.clone()).scores, [1234, 99]);
        std::fs::write(&path, b"junk").unwrap();
        assert!(
            HighScores::load(path).scores.is_empty(),
            "a bad file is no scores"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
