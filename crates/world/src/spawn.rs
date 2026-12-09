//! [`Spawners`]: the game's table of "for this kind of thing, call this",
//! run over a scene's records (D113).

use crate::NodeHandle;
use kiln_core::Name;
use kiln_format::scene::{SceneNode, SceneParam, SceneView};
use kiln_math::Transform;
use std::fmt::Write as _;

/// One record of a scene, as a spawner gets it.
#[derive(Clone, Copy, Debug)]
pub struct Spawn<'a> {
    /// The record's position in the scene.
    pub index: usize,
    /// What kind of thing.
    pub kind: Name,
    /// Its own name in the scene ([`Name::NONE`] if none).
    pub name: Name,
    /// The model that draws it ([`Name::NONE`] if none): ask the asset
    /// store for it (`assets.load_model(spawn.model)`).
    pub model: Name,
    /// Where, relative to its parent record.
    pub local: Transform,
    /// Where in the scene's space: its parents' transforms and its own.
    pub world: Transform,
    /// What the parent record's spawner returned, if it has a parent and
    /// that spawner put it in a [`Hierarchy`](crate::Hierarchy): attach
    /// this one under it.
    pub parent: Option<NodeHandle>,
    /// The tick it is due at (0: at once).
    pub tick: u32,
    params: &'a [SceneParam],
    scene: SceneView<'a>,
}

impl<'a> Spawn<'a> {
    /// A number parameter (`hp=40`), or `None` if the record has no such
    /// key or its value is a name.
    #[must_use]
    pub fn number(&self, key: Name) -> Option<f32> {
        self.param(key).filter(|p| p.text == 0).map(|p| p.number)
    }

    /// A number parameter, or `default` if it isn't there.
    #[must_use]
    pub fn number_or(&self, key: Name, default: f32) -> f32 {
        self.number(key).unwrap_or(default)
    }

    /// A name parameter (`drops=items/key`), or `None`.
    #[must_use]
    pub fn name_param(&self, key: Name) -> Option<Name> {
        self.param(key)
            .filter(|p| p.text != 0)
            .map(|p| Name::from_bits(p.text))
    }

    fn param(&self, key: Name) -> Option<&'a SceneParam> {
        self.params.iter().find(|p| p.key == key.to_bits())
    }

    /// Every parameter: `(key, number, name)`, the name
    /// [`Name::NONE`] for a number.
    pub fn params(&self) -> impl Iterator<Item = (Name, f32, Name)> + 'a {
        self.params
            .iter()
            .map(|p| (Name::from_bits(p.key), p.number, Name::from_bits(p.text)))
    }

    /// The text a name in the scene was made from (kinds, names, models,
    /// keys, name values), for messages.
    #[must_use]
    pub fn text(&self, name: Name) -> Option<&'a str> {
        self.scene.text(name)
    }
}

/// A spawner: makes the thing a record describes in the game's world `C`
/// (its stores, its asset store, its instances: whatever the game passes).
/// Returns the node it attached in a [`Hierarchy`](crate::Hierarchy), if
/// any, so the record's children can hang under it.
pub type SpawnFn<C> = fn(&mut C, &Spawn<'_>) -> Option<NodeHandle>;

/// The game's spawners, by kind: a sorted table searched once per record
/// at load (D101, D113). No reflection: a kind the game didn't register
/// is a problem it is told about, not a crash.
///
/// ```
/// use kiln_core::name;
/// use kiln_world::{NodeHandle, Spawn, Spawners, Store};
///
/// #[derive(Clone, Copy)]
/// struct Enemy { x: f32, hp: f32 }
/// struct World { enemies: Store<Enemy> }
///
/// fn enemy(w: &mut World, s: &Spawn<'_>) -> Option<NodeHandle> {
///     let hp = s.number_or(name!("hp"), 10.0);
///     w.enemies.add(Enemy { x: s.world.position.x, hp });
///     None
/// }
///
/// let mut spawners = Spawners::new();
/// spawners.add(name!("enemy"), enemy);
/// let mut world = World { enemies: Store::with_capacity(64) };
/// // let scene = assets.scene(level).unwrap();
/// // let mut problems = String::new();
/// // spawners.spawn(&mut world, &scene, &mut problems);
/// # let _ = &mut world;
/// ```
pub struct Spawners<C> {
    /// Sorted by kind.
    table: Vec<(Name, SpawnFn<C>)>,
    /// Scratch for one `spawn`: each record's world transform and node.
    worlds: Vec<(Transform, Option<NodeHandle>)>,
}

impl<C> std::fmt::Debug for Spawners<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spawners")
            .field("kinds", &self.table.len())
            .finish_non_exhaustive()
    }
}

impl<C> Default for Spawners<C> {
    fn default() -> Spawners<C> {
        Spawners::new()
    }
}

impl<C> Spawners<C> {
    /// An empty table.
    #[must_use]
    pub const fn new() -> Spawners<C> {
        Spawners {
            table: Vec::new(),
            worlds: Vec::new(),
        }
    }

    /// Registers the spawner for `kind` (`name!("turret")`).
    ///
    /// # Panics
    /// If `kind` already has one.
    pub fn add(&mut self, kind: Name, spawn: SpawnFn<C>) -> &mut Spawners<C> {
        match self.table.binary_search_by_key(&kind, |e| e.0) {
            Ok(_) => panic!("{kind:?} already has a spawner"),
            Err(at) => self.table.insert(at, (kind, spawn)),
        }
        self
    }

    /// The spawner for `kind`, if registered.
    #[must_use]
    pub fn get(&self, kind: Name) -> Option<SpawnFn<C>> {
        self.table
            .binary_search_by_key(&kind, |e| e.0)
            .ok()
            .map(|i| self.table[i].1)
    }

    /// Calls the spawner of every record in `scene` whose tick is in
    /// `ticks` (`0..=0` for the things due at once, `0..=u32::MAX` for
    /// all), parents first. A record whose kind has no spawner is skipped
    /// and a line added to `problems`, naming it (show them with
    /// `ctx.set_problems`); its children still spawn, placed as if it
    /// were there. Returns how many spawned.
    ///
    /// Allocates (its scratch grows to the scene's size): call it at load
    /// or at a reset, not every tick.
    pub fn spawn(
        &mut self,
        ctx: &mut C,
        scene: &SceneView<'_>,
        ticks: std::ops::RangeInclusive<u32>,
        problems: &mut String,
    ) -> usize {
        self.worlds.clear();
        let mut spawned = 0;
        for (index, node) in scene.nodes.iter().enumerate() {
            let local = node.local();
            let (world, parent) = match node.parent() {
                Some(p) => {
                    let (pw, pn) = self.worlds[p];
                    (pw * local, pn)
                }
                None => (local, None),
            };
            let mut made = None;
            if ticks.contains(&node.tick) {
                match self.get(node.kind()) {
                    Some(f) => {
                        let s = spawn_of(index, node, local, world, parent, scene);
                        made = f(ctx, &s);
                        spawned += 1;
                    }
                    None => {
                        let kind = scene.text(node.kind()).unwrap_or("?");
                        let _ = writeln!(
                            problems,
                            "scene record {index}: no spawner for kind \"{kind}\""
                        );
                    }
                }
            }
            // Children of a record that made no node hang under its own
            // parent's.
            self.worlds.push((world, made.or(parent)));
        }
        spawned
    }
}

fn spawn_of<'a>(
    index: usize,
    node: &SceneNode,
    local: Transform,
    world: Transform,
    parent: Option<NodeHandle>,
    scene: &SceneView<'a>,
) -> Spawn<'a> {
    Spawn {
        index,
        kind: node.kind(),
        name: node.name(),
        model: node.model(),
        local,
        world,
        parent,
        tick: node.tick,
        params: scene.params_of(node),
        scene: *scene,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hierarchy;
    use kiln_core::name;
    use kiln_format::scene::{NodeSource, ParamSource, write};
    use kiln_format::{AlignedBytes, BakedFile};
    use kiln_math::Vec3;

    struct Game {
        tree: Hierarchy,
        log: Vec<(String, Vec3, Option<NodeHandle>)>,
    }

    fn ship(g: &mut Game, s: &Spawn<'_>) -> Option<NodeHandle> {
        let n = g.tree.add(s.parent, s.local);
        g.log.push(("ship".into(), s.world.position, s.parent));
        Some(n)
    }

    fn gun(g: &mut Game, s: &Spawn<'_>) -> Option<NodeHandle> {
        let n = g.tree.add(s.parent, s.local);
        let hp = s.number_or(name!("hp"), 1.0);
        assert_eq!(s.name_param(name!("fires")), Some(name!("bullets/small")));
        assert_eq!(s.number(name!("fires")), None);
        assert_eq!(s.text(name!("bullets/small")), Some("bullets/small"));
        g.log
            .push((format!("gun {hp}"), s.world.position, s.parent));
        Some(n)
    }

    fn node(kind: &str, parent: Option<usize>, x: f32, tick: u32) -> NodeSource {
        NodeSource {
            kind: kind.into(),
            name: String::new(),
            model: String::new(),
            parent,
            local: Transform::from_translation(Vec3::new(x, 0.0, 0.0)),
            tick,
            params: Vec::new(),
        }
    }

    #[test]
    fn records_spawn_parents_first() {
        let mut g1 = node("gun", Some(0), 2.0, 0);
        g1.params = vec![
            ("hp".into(), ParamSource::Number(40.0)),
            ("fires".into(), ParamSource::Text("bullets/small".into())),
        ];
        let mut g2 = node("gun", Some(1), 1.0, 0);
        g2.params = g1.params.clone();
        let nodes = [
            node("ship", None, 10.0, 0),
            node("mystery", Some(0), 100.0, 0),
            g2,
            g1,
            node("ship", None, 0.0, 300),
        ];
        let bytes = write(name!("s"), 1, 0, &nodes);
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let scene = kiln_format::scene::read(&file).unwrap();

        let mut spawners = Spawners::new();
        spawners.add(name!("ship"), ship).add(name!("gun"), gun);
        let mut g = Game {
            tree: Hierarchy::new(),
            log: Vec::new(),
        };
        let mut problems = String::new();
        let n = spawners.spawn(&mut g, &scene, 0..=0, &mut problems);
        assert_eq!(n, 3, "the later ship isn't due; the mystery has no spawner");
        assert_eq!(
            problems,
            "scene record 1: no spawner for kind \"mystery\"\n"
        );
        let ship_node = g.tree.iter().next().map(|(h, _)| h);
        assert_eq!(g.log[0], ("ship".into(), Vec3::new(10.0, 0.0, 0.0), None));
        // Under the mystery record (110), under the ship's node.
        assert_eq!(
            g.log[1],
            ("gun 40".into(), Vec3::new(111.0, 0.0, 0.0), ship_node)
        );
        assert_eq!(
            g.log[2],
            ("gun 40".into(), Vec3::new(12.0, 0.0, 0.0), ship_node)
        );
        g.tree.update();
        assert_eq!(g.tree.len(), 3);

        // The wave at tick 300 alone.
        g.log.clear();
        let mut problems = String::new();
        assert_eq!(spawners.spawn(&mut g, &scene, 1..=300, &mut problems), 1);
        assert!(problems.is_empty());
        assert_eq!(g.log[0].1, Vec3::ZERO);
    }

    #[test]
    #[should_panic(expected = "already has a spawner")]
    fn a_kind_has_one_spawner() {
        let mut s: Spawners<Game> = Spawners::new();
        s.add(name!("ship"), ship).add(name!("ship"), ship);
    }
}
