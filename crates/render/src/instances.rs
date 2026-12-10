//! The scene's instances, in plain memory: [`Instance`], [`Instances`].

use crate::mesh::MeshHandle;
use kiln_core::{Handle, Pool};
use kiln_math::{Color, Quat, Transform, Vec3};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// One thing to draw: where it is, how it is turned and sized, and how it
/// looks. Exactly the 48 bytes the GPU reads (D75), so a store of these
/// is uploaded as it is.
///
/// ```
/// use kiln_math::{Color, Quat, Vec3};
/// use kiln_render::Instance;
/// let i = Instance::new(Vec3::new(0.0, 1.0, -5.0))
///     .with_rotation(Quat::from_rotation_y(0.5))
///     .with_scale(Vec3::splat(2.0))
///     .with_tint(Color::rgb(255, 128, 0));
/// assert_eq!(i.position(), Vec3::new(0.0, 1.0, -5.0));
/// ```
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Instance {
    position: [f32; 3],
    /// `Color`'s `0xAARRGGBB`.
    tint: u32,
    rotation: [f32; 4],
    scale: [f32; 3],
    /// Four 0-255 values the material's shader reads as 0-1.
    values: [u8; 4],
}

const _: () = assert!(size_of::<Instance>() == 48);

impl Default for Instance {
    fn default() -> Instance {
        Instance::new(Vec3::ZERO)
    }
}

impl Instance {
    /// An instance at `position`: not rotated, scale 1, white (the mesh's
    /// own colour), all effect values 0.
    #[must_use]
    #[inline]
    pub fn new(position: Vec3) -> Instance {
        Instance {
            position: [position.x, position.y, position.z],
            tint: Color::WHITE.0,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            values: [0; 4],
        }
    }

    /// An instance placed, turned and sized by `t`: white, effect values
    /// 0. How a thing's transform reaches the renderer (D111).
    #[must_use]
    #[inline]
    pub fn from_transform(t: &Transform) -> Instance {
        Instance::new(t.position)
            .with_rotation(t.rotation)
            .with_scale(t.scale)
    }

    /// Where it is, how it is turned and how big it is.
    #[must_use]
    #[inline]
    pub fn transform(&self) -> Transform {
        Transform::new(self.position(), self.rotation(), self.scale())
    }

    /// Turned by `rotation` (unit length).
    #[must_use]
    #[inline]
    pub fn with_rotation(mut self, rotation: Quat) -> Instance {
        self.rotation = [rotation.x, rotation.y, rotation.z, rotation.w];
        self
    }

    /// Sized by `scale` along its own axes. Scale 0 hides it. Keep each
    /// axis positive: a mirrored (negative) scale turns the mesh inside
    /// out, since its back faces are the ones drawn then.
    #[must_use]
    #[inline]
    pub fn with_scale(mut self, scale: Vec3) -> Instance {
        self.scale = [scale.x, scale.y, scale.z];
        self
    }

    /// Coloured: the tint multiplies the material's colour.
    #[must_use]
    #[inline]
    pub fn with_tint(mut self, tint: Color) -> Instance {
        self.tint = tint.0;
        self
    }

    /// With the four effect values, each 0-255 for 0-1. What they mean is
    /// up to the material's shader; the built-in one reads them as
    /// [`Effects`] (D75).
    #[must_use]
    #[inline]
    pub fn with_values(mut self, values: [u8; 4]) -> Instance {
        self.values = values;
        self
    }

    /// With the built-in material's effects.
    #[must_use]
    #[inline]
    pub fn with_effects(self, effects: Effects) -> Instance {
        self.with_values([effects.decay, effects.glow, effects.flash, 0])
    }

    /// Where it is.
    #[must_use]
    #[inline]
    pub fn position(&self) -> Vec3 {
        Vec3::new(self.position[0], self.position[1], self.position[2])
    }

    /// Moves it.
    #[inline]
    pub fn set_position(&mut self, position: Vec3) {
        self.position = [position.x, position.y, position.z];
    }

    /// How it is turned.
    #[must_use]
    #[inline]
    pub fn rotation(&self) -> Quat {
        let [x, y, z, w] = self.rotation;
        Quat { x, y, z, w }
    }

    /// Its size along its own axes.
    #[must_use]
    #[inline]
    pub fn scale(&self) -> Vec3 {
        Vec3::new(self.scale[0], self.scale[1], self.scale[2])
    }

    /// Its tint.
    #[must_use]
    #[inline]
    pub fn tint(&self) -> Color {
        Color(self.tint)
    }

    /// Its four effect values.
    #[must_use]
    #[inline]
    pub fn values(&self) -> [u8; 4] {
        self.values
    }
}

/// What the built-in material does with an instance's four effect values
/// (D75): one material shows a monster at every stage of an effect, with
/// no new material or draw call per state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// 0-255: how far it has rotted. Drains its colour towards a dark,
    /// sickly grey-green.
    pub decay: u8,
    /// 0-255: how strongly it glows in its own tint, lit or not. Bright
    /// enough at 255 to go past white (the scene is HDR).
    pub glow: u8,
    /// 0-255: a flash towards white, for the frame something is hit.
    pub flash: u8,
}

/// Refers to one instance in an [`Instances`] store (D79).
pub type InstanceHandle = Handle<Instance>;

/// A run of instances in consecutive slots, made by
/// [`Instances::add_run`]: a crowd, written in one go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceRun {
    first: InstanceHandle,
    len: u32,
}

impl InstanceRun {
    /// How many instances it has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// "No mesh": the slot is empty. A real mesh's generation is never 0.
pub(crate) const NO_MESH: [u32; 2] = [u32::MAX, 0];
/// Slots per change mark (D84): 256 × 48 bytes = 12 KB, about the
/// smallest block worth its own copy (D75).
pub(crate) const BLOCK: usize = 256;

/// Per block of slots, the store's epoch when it last changed (D90).
///
/// Nothing is ever cleared: each renderer remembers the epoch it last
/// synced at and sends the blocks changed after it, so several renderers
/// can draw one store and each sees every change (R4: with marks that
/// the first renderer cleared, the second missed changes).
#[derive(Clone, Debug, Default)]
pub(crate) struct BlockEpochs {
    epochs: Vec<u64>,
    /// The newest epoch of any block: nothing to look at if it is old.
    latest: u64,
}

impl BlockEpochs {
    fn reserve(&mut self, slots: usize) {
        let blocks = slots.div_ceil(BLOCK);
        if blocks > self.epochs.len() {
            self.epochs.resize(blocks, 0);
        }
    }

    #[inline]
    fn mark(&mut self, slot: usize, epoch: u64) {
        self.epochs[slot / BLOCK] = epoch;
        self.latest = epoch;
    }

    fn mark_range(&mut self, slots: std::ops::Range<usize>, epoch: u64) {
        if slots.is_empty() {
            return;
        }
        self.epochs[slots.start / BLOCK..=(slots.end - 1) / BLOCK].fill(epoch);
        self.latest = epoch;
    }

    /// Calls `f` with each run of blocks changed after epoch `seen`, as a
    /// range of slots cut off at `slots`.
    pub(crate) fn runs_since(
        &self,
        seen: u64,
        slots: usize,
        mut f: impl FnMut(std::ops::Range<usize>),
    ) {
        if self.latest <= seen {
            return;
        }
        let blocks = slots.div_ceil(BLOCK);
        let mut run_start: Option<usize> = None;
        for (block, &epoch) in self.epochs[..blocks].iter().enumerate() {
            match (epoch > seen, run_start) {
                (true, None) => run_start = Some(block),
                (false, Some(start)) => {
                    f(start * BLOCK..block * BLOCK);
                    run_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = run_start {
            f(start * BLOCK..slots);
        }
    }
}

/// One bit per slot.
#[derive(Clone, Debug, Default)]
struct SlotBits(Vec<u64>);

impl SlotBits {
    fn reserve(&mut self, slots: usize) {
        let words = slots.div_ceil(64);
        if words > self.0.len() {
            self.0.resize(words, 0);
        }
    }

    #[inline]
    fn get(&self, slot: usize) -> bool {
        self.0[slot / 64] & (1 << (slot % 64)) != 0
    }

    #[inline]
    fn set(&mut self, slot: usize, on: bool) {
        if on {
            self.0[slot / 64] |= 1 << (slot % 64);
        } else {
            self.0[slot / 64] &= !(1 << (slot % 64));
        }
    }
}

/// The scene's instances: every "this mesh, here, looking like this" a
/// [`MeshRenderer`](crate::MeshRenderer) draws.
///
/// Plain memory, owned by the game: no GPU inside, so it lives through a
/// lost GPU (D83). The renderer keeps a copy on the GPU and, each frame,
/// sends only the blocks that changed since the last (D74, D84):
/// instances that never move cost nothing. Several renderers may draw
/// the same store (shadow views, split screen): each sends what changed
/// since *its* last frame (D90).
///
/// Two ways in:
/// - one by one: [`add`](Instances::add), [`set`](Instances::set),
///   [`remove`](Instances::remove), by handle;
/// - crowds: [`add_run`](Instances::add_run) makes many at once in
///   consecutive slots, and [`run_mut`](Instances::run_mut) lends them as
///   one slice to fill on every core (`ctx.jobs.map_into(..)`).
///
/// ```
/// use kiln_math::Vec3;
/// use kiln_render::{Instance, Instances, MeshHandle};
/// # fn f(cube: MeshHandle) {
/// let mut scene = Instances::with_capacity(1024);
/// let a = scene.add(cube, Instance::new(Vec3::ZERO));
/// scene.set(a, Instance::new(Vec3::Y));
///
/// let crowd = scene.add_run(cube, 1000);
/// for (i, slot) in scene.run_mut(crowd).iter_mut().enumerate() {
///     *slot = Instance::new(Vec3::new(i as f32, 0.0, 0.0));
/// }
/// # }
/// ```
#[derive(Debug)]
pub struct Instances {
    /// Tells stores apart, so a renderer knows when it is given another.
    id: u64,
    /// Which slots are alive, and their generations.
    pool: Pool<()>,
    /// By slot. Empty slots keep whatever was there.
    records: Vec<Instance>,
    /// By slot: the mesh handle's slot number and generation, or
    /// [`NO_MESH`]. The GPU's cull compares the generation with the live
    /// mesh's, so an instance of a removed mesh never draws as whatever
    /// mesh takes over its slot (D79).
    meshes: Vec<[u32; 2]>,
    /// By slot: it belongs to a run, so only `remove_run` may free it
    /// (`run_mut` hands the whole run out to be overwritten).
    in_run: SlotBits,
    /// Changes are stamped with this; a renderer's sync moves it on.
    epoch: u64,
    changed_records: BlockEpochs,
    changed_meshes: BlockEpochs,
    /// By mesh slot: how many instances name it, whatever the generation
    /// of their handle. The renderer sizes each mesh's region of the
    /// visible list by this: never too small.
    per_mesh: Vec<u32>,
    /// The epoch `per_mesh` last changed in.
    counts_epoch: u64,
    /// Runs of slots to draw unblended until the next tick (D112), with
    /// the epoch they were snapped in: `(epoch, first slot, count)`, in
    /// epoch order. Kept for [`SNAP_EPOCHS`] syncs, so every renderer of
    /// the store sees each one.
    snaps: Vec<(u64, u32, u32)>,
    /// Snaps stamped with an epoch below this were dropped: a renderer
    /// that last synced before it sends the store's previous copy whole.
    snaps_floor: u64,
}

/// Syncs a snap is kept for: enough for this many renderers drawing one
/// store each frame.
const SNAP_EPOCHS: u64 = 16;

impl Default for Instances {
    fn default() -> Instances {
        Instances::new()
    }
}

impl Clone for Instances {
    /// A copy with an identity of its own: a renderer given it sends it
    /// whole, as for any other store.
    fn clone(&self) -> Instances {
        Instances {
            id: Instances::next_id(),
            pool: self.pool.clone(),
            records: self.records.clone(),
            meshes: self.meshes.clone(),
            in_run: self.in_run.clone(),
            epoch: self.epoch,
            changed_records: self.changed_records.clone(),
            changed_meshes: self.changed_meshes.clone(),
            per_mesh: self.per_mesh.clone(),
            counts_epoch: self.counts_epoch,
            snaps: self.snaps.clone(),
            snaps_floor: self.snaps_floor,
        }
    }
}

impl Instances {
    /// An empty store. Allocates as it grows: see
    /// [`with_capacity`](Instances::with_capacity).
    #[must_use]
    pub fn new() -> Instances {
        Instances::with_capacity(0)
    }

    /// An empty store with room for `n` instances before it allocates.
    #[must_use]
    pub fn with_capacity(n: usize) -> Instances {
        let mut s = Instances {
            id: Instances::next_id(),
            pool: Pool::with_capacity(n),
            records: Vec::with_capacity(n),
            meshes: Vec::with_capacity(n),
            in_run: SlotBits::default(),
            epoch: 1,
            changed_records: BlockEpochs::default(),
            changed_meshes: BlockEpochs::default(),
            per_mesh: Vec::with_capacity(64),
            counts_epoch: 0,
            snaps: Vec::with_capacity(256),
            snaps_floor: 0,
        };
        s.changed_records.reserve(n);
        s.changed_meshes.reserve(n);
        s.in_run.reserve(n);
        s
    }

    fn next_id() -> u64 {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        NEXT_ID.fetch_add(1, Relaxed)
    }

    /// How many instances there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pool.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    /// How many slots exist, in use or free: what the GPU's cull pass
    /// walks each frame. It never shrinks.
    #[must_use]
    pub fn slots(&self) -> usize {
        self.records.len()
    }

    fn count_mesh(&mut self, mesh: MeshHandle, by: u32) {
        let slot = mesh.index() as usize;
        if slot >= self.per_mesh.len() {
            self.per_mesh.resize(slot + 1, 0);
        }
        self.per_mesh[slot] += by;
        self.counts_epoch = self.epoch;
    }

    fn uncount_mesh(&mut self, mesh: [u32; 2]) {
        self.per_mesh[mesh[0] as usize] -= 1;
        self.counts_epoch = self.epoch;
    }

    /// Makes room in the per-slot arrays for a slot the pool just made or
    /// reused, and fills it in.
    fn fill(&mut self, slot: usize, mesh: MeshHandle, instance: Instance) {
        let entry = [mesh.index(), mesh.generation()];
        if slot == self.records.len() {
            self.records.push(instance);
            self.meshes.push(entry);
            self.changed_records.reserve(slot + 1);
            self.changed_meshes.reserve(slot + 1);
            self.in_run.reserve(slot + 1);
        } else {
            self.records[slot] = instance;
            self.meshes[slot] = entry;
        }
        self.changed_records.mark(slot, self.epoch);
        self.changed_meshes.mark(slot, self.epoch);
        // Nothing to blend from: a new instance appears where it is.
        #[allow(clippy::cast_possible_truncation, reason = "slots are u32")]
        self.snap_slots(slot as u32, 1);
    }

    /// Marks `n` slots from `first` to be drawn unblended until the next
    /// tick. Runs that follow each other in one epoch merge.
    fn snap_slots(&mut self, first: u32, n: u32) {
        if let Some(last) = self.snaps.last_mut()
            && last.0 == self.epoch
            && last.1 + last.2 == first
        {
            last.2 += n;
            return;
        }
        self.snaps.push((self.epoch, first, n));
    }

    /// Adds an instance of `mesh`. Reuses a removed instance's slot if
    /// there is one.
    pub fn add(&mut self, mesh: MeshHandle, instance: Instance) -> InstanceHandle {
        let h = self.pool.insert(());
        self.fill(h.index() as usize, mesh, instance);
        self.count_mesh(mesh, 1);
        h.cast()
    }

    /// Adds `n` instances of `mesh` in consecutive new slots, all hidden
    /// (scale 0) until written through [`run_mut`](Instances::run_mut).
    ///
    /// Remove them together with [`remove_run`](Instances::remove_run). To
    /// hide one of a run for a while, give it scale 0.
    pub fn add_run(&mut self, mesh: MeshHandle, n: usize) -> InstanceRun {
        let hidden = Instance::new(Vec3::ZERO).with_scale(Vec3::ZERO);
        let len = u32::try_from(n).expect("a run has under 2^32 instances");
        let mut first = None;
        for _ in 0..n {
            let h = self.pool.insert_at_end(());
            first.get_or_insert(h);
            self.fill(h.index() as usize, mesh, hidden);
            self.in_run.set(h.index() as usize, true);
        }
        if n > 0 {
            self.count_mesh(mesh, len);
        }
        InstanceRun {
            // An empty run still needs a handle: one that matches nothing.
            first: first.map_or_else(
                || Handle::from_bits(u64::MAX).expect("generation isn't 0"),
                Handle::cast,
            ),
            len,
        }
    }

    /// Removes an instance. `false` if the handle was stale.
    ///
    /// # Panics
    /// If it belongs to a run: a run is removed whole with
    /// [`remove_run`](Instances::remove_run), since
    /// [`run_mut`](Instances::run_mut) hands out all its slots. To hide
    /// one instance of a run, give it scale 0.
    pub fn remove(&mut self, handle: InstanceHandle) -> bool {
        if !self.pool.contains(handle.cast()) {
            return false;
        }
        assert!(
            !self.in_run.get(handle.index() as usize),
            "this instance belongs to a run: remove the run with remove_run, or hide it with scale 0"
        );
        self.remove_slot(handle);
        true
    }

    fn remove_slot(&mut self, handle: InstanceHandle) {
        self.pool.remove(handle.cast());
        let slot = handle.index() as usize;
        let mesh = std::mem::replace(&mut self.meshes[slot], NO_MESH);
        self.changed_meshes.mark(slot, self.epoch);
        self.uncount_mesh(mesh);
    }

    /// Removes every instance of a run. `false` if it was already removed.
    pub fn remove_run(&mut self, run: InstanceRun) -> bool {
        if !self.pool.contains(run.first.cast()) {
            return false;
        }
        let first = run.first.index();
        for slot in first..first + run.len {
            let h = self
                .pool
                .handle_at(slot)
                .expect("a run's instances live until the run is removed");
            self.in_run.set(slot as usize, false);
            self.remove_slot(h.cast());
        }
        true
    }

    /// Removes everything. Every handle and run is stale afterwards.
    ///
    /// The slots stay ([`slots`](Instances::slots) never shrinks) and
    /// [`add`](Instances::add) reuses them, but a new run always takes
    /// fresh slots at the end. A game that rebuilds its runs for each
    /// level should make a new store instead, or the cull walks ever more
    /// empty slots.
    pub fn clear(&mut self) {
        self.pool.clear();
        self.meshes.fill(NO_MESH);
        self.in_run.0.fill(0);
        self.changed_meshes
            .mark_range(0..self.meshes.len(), self.epoch);
        self.per_mesh.fill(0);
        self.counts_epoch = self.epoch;
    }

    /// The instance, or `None` if the handle is stale.
    #[must_use]
    pub fn get(&self, handle: InstanceHandle) -> Option<&Instance> {
        self.pool
            .contains(handle.cast())
            .then(|| &self.records[handle.index() as usize])
    }

    /// Replaces an instance. `false` if the handle was stale.
    #[inline]
    pub fn set(&mut self, handle: InstanceHandle, instance: Instance) -> bool {
        if !self.pool.contains(handle.cast()) {
            return false;
        }
        let slot = handle.index() as usize;
        self.records[slot] = instance;
        self.changed_records.mark(slot, self.epoch);
        true
    }

    /// Gives an instance another mesh. `false` if the handle was stale.
    pub fn set_mesh(&mut self, handle: InstanceHandle, mesh: MeshHandle) -> bool {
        if !self.pool.contains(handle.cast()) {
            return false;
        }
        let slot = handle.index() as usize;
        let old = std::mem::replace(&mut self.meshes[slot], [mesh.index(), mesh.generation()]);
        self.changed_meshes.mark(slot, self.epoch);
        self.uncount_mesh(old);
        self.count_mesh(mesh, 1);
        true
    }

    /// Draws the instance where it is now, unblended, until the next tick
    /// (D112): for a teleport, a respawn, anything that shouldn't slide
    /// from where it was. (New instances need nothing: they are snapped.)
    /// `false` if the handle was stale.
    ///
    /// Each frame the renderer blends every instance between its last two
    /// ticks; one changed in the game's `render` rather than
    /// on a tick would blend from its last tick's place until the next
    /// tick, so snap it too.
    pub fn snap(&mut self, handle: InstanceHandle) -> bool {
        if !self.pool.contains(handle.cast()) {
            return false;
        }
        self.snap_slots(handle.index(), 1);
        true
    }

    /// Makes room to record `n` snaps (one per run of consecutive slots
    /// snapped in one frame) without growing. The store keeps each frame's
    /// snaps for 16 frames, starting with room for 256: a game that snaps
    /// many single slots every tick (bullets spawning into freed slots)
    /// reserves more once at setup, so a busy moment never allocates
    /// mid-game.
    pub fn reserve_snaps(&mut self, n: usize) {
        self.snaps.reserve(n.saturating_sub(self.snaps.len()));
    }

    /// [`snap`](Instances::snap)s instance `i` of a run. `false` if `i` is
    /// past the end or the run was removed.
    pub fn snap_in_run(&mut self, run: InstanceRun, i: usize) -> bool {
        self.handle_in_run(run, i).is_some_and(|h| self.snap(h))
    }

    /// [`snap`](Instances::snap)s every instance of a run.
    pub fn snap_run(&mut self, run: InstanceRun) {
        if run.len > 0 && self.pool.contains(run.first.cast()) {
            self.snap_slots(run.first.index(), run.len);
        }
    }

    /// A run's instances as one slice, to rewrite: all of it is sent to
    /// the GPU with the next frame. Built for
    /// `ctx.jobs.map_into(&monsters, scene.run_mut(crowd), |m| ..)`.
    ///
    /// # Panics
    /// If the run was removed.
    pub fn run_mut(&mut self, run: InstanceRun) -> &mut [Instance] {
        if run.len == 0 {
            return &mut [];
        }
        assert!(
            self.pool.contains(run.first.cast()),
            "this run of instances was removed"
        );
        let first = run.first.index() as usize;
        let slots = first..first + run.len as usize;
        self.changed_records.mark_range(slots.clone(), self.epoch);
        &mut self.records[slots]
    }

    /// The handle of a run's `i`th instance, to [`set`](Instances::set) it
    /// alone. `None` if `i` is past the end or the run was removed.
    #[must_use]
    pub fn handle_in_run(&self, run: InstanceRun, i: usize) -> Option<InstanceHandle> {
        if i >= run.len as usize || !self.pool.contains(run.first.cast()) {
            return None;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "below the run's u32 length"
        )]
        self.pool
            .handle_at(run.first.index() + i as u32)
            .map(Handle::cast)
    }

    // What the renderer reads.

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    #[cfg(test)]
    pub(crate) fn records(&self) -> &[Instance] {
        &self.records
    }

    #[cfg(test)]
    pub(crate) fn mesh_slots(&self) -> &[[u32; 2]] {
        &self.meshes
    }

    /// By mesh slot: how many instances name it (any generation).
    pub(crate) fn per_mesh(&self) -> &[u32] {
        &self.per_mesh
    }

    /// A renderer starts a sync: returns the epoch every change so far
    /// is stamped with (at most), and moves on to the next, so changes
    /// made after this are newer. The renderer sends what changed after
    /// the epoch its previous sync returned.
    pub(crate) fn begin_sync(&mut self) -> u64 {
        let now = self.epoch;
        self.epoch += 1;
        // Old snaps go; a renderer that last synced before them sends the
        // whole previous copy instead.
        let floor = now.saturating_sub(SNAP_EPOCHS);
        if floor > self.snaps_floor {
            let keep = self.snaps.partition_point(|s| s.0 < floor);
            self.snaps.drain(..keep);
            self.snaps_floor = floor;
        }
        now
    }

    /// The runs of slots snapped after epoch `seen`, or `None` if some
    /// were dropped since (snap everything then).
    pub(crate) fn snaps_since(&self, seen: u64) -> Option<impl Iterator<Item = (u32, u32)> + '_> {
        if seen < self.snaps_floor {
            return None;
        }
        let from = self.snaps.partition_point(|s| s.0 <= seen);
        Some(self.snaps[from..].iter().map(|s| (s.1, s.2)))
    }

    /// Whether the per-mesh counts changed after epoch `seen`.
    pub(crate) fn counts_changed_since(&self, seen: u64) -> bool {
        self.counts_epoch > seen
    }

    /// The records and mesh slots, by slot, and each one's change epochs.
    pub(crate) fn sync_parts(&self) -> (&[Instance], &BlockEpochs, &[[u32; 2]], &BlockEpochs) {
        (
            &self.records,
            &self.changed_records,
            &self.meshes,
            &self.changed_meshes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mesh(index: u32) -> MeshHandle {
        Handle::from_bits((1 << 32) | u64::from(index)).unwrap()
    }

    fn runs(bits: &BlockEpochs, seen: u64, slots: usize) -> Vec<std::ops::Range<usize>> {
        let mut v = Vec::new();
        bits.runs_since(seen, slots, |r| v.push(r));
        v
    }

    #[test]
    fn add_set_remove() {
        let mut s = Instances::new();
        let a = s.add(mesh(0), Instance::new(Vec3::X));
        let b = s.add(mesh(2), Instance::new(Vec3::Y));
        assert_eq!((s.len(), s.slots()), (2, 2));
        assert_eq!(s.get(a).unwrap().position(), Vec3::X);
        assert!(s.set(a, Instance::new(Vec3::Z)));
        assert_eq!(s.get(a).unwrap().position(), Vec3::Z);
        assert_eq!(s.per_mesh(), [1, 0, 1]);
        assert!(s.set_mesh(a, mesh(2)));
        assert_eq!(s.per_mesh(), [0, 0, 2]);
        assert!(s.remove(a));
        assert!(!s.remove(a) && !s.set(a, Instance::default()) && s.get(a).is_none());
        assert!(!s.set_mesh(a, mesh(0)));
        assert_eq!(s.mesh_slots(), [NO_MESH, [2, 1]]);
        // The slot is reused, the old handle stays dead.
        let c = s.add(mesh(0), Instance::default());
        assert_eq!(c.index(), a.index());
        assert!(s.get(a).is_none() && s.get(c).is_some() && s.get(b).is_some());
        assert_eq!(s.slots(), 2);
        s.clear();
        assert!(s.is_empty() && s.get(b).is_none());
        assert_eq!(s.mesh_slots(), [NO_MESH, NO_MESH]);
        assert!(s.per_mesh().iter().all(|&m| m == 0));
    }

    /// D79: an instance keeps the generation of the mesh handle it was
    /// given, so a mesh that later reuses the slot isn't drawn for it; the
    /// count covers both, so the renderer's region is never too small.
    #[test]
    fn instances_remember_their_mesh_generation() {
        let old = mesh(1);
        let new = Handle::from_bits((2 << 32) | 1).unwrap();
        let mut s = Instances::new();
        s.add(old, Instance::default());
        s.add(new, Instance::default());
        assert_eq!(s.mesh_slots(), [[1, 1], [1, 2]]);
        assert_eq!(s.per_mesh(), [0, 2]);
    }

    fn snaps(s: &Instances, seen: u64) -> Option<Vec<(u32, u32)>> {
        s.snaps_since(seen).map(Iterator::collect)
    }

    /// D112: new instances are snapped (merged into runs), snaps are seen
    /// by every renderer that syncs within `SNAP_EPOCHS`, and one that
    /// fell behind is told to resend everything.
    #[test]
    fn snaps_are_kept_per_epoch() {
        let mut s = Instances::new();
        let a = s.add(mesh(0), Instance::default());
        s.add(mesh(0), Instance::default());
        let run = s.add_run(mesh(0), 10);
        assert_eq!(snaps(&s, 0), Some(vec![(0, 12)]), "one merged run");
        let first = s.begin_sync();
        assert_eq!(snaps(&s, first), Some(vec![]));
        assert!(s.snap(a));
        s.snap_run(run);
        assert!(s.snap_in_run(run, 3));
        assert!(!s.snap_in_run(run, 10));
        assert_eq!(snaps(&s, first), Some(vec![(0, 1), (2, 10), (5, 1)]));
        // A second renderer that synced at `first` too still sees them
        // after this sync.
        let second = s.begin_sync();
        assert_eq!(snaps(&s, first).map(|v| v.len()), Some(3));
        assert_eq!(snaps(&s, second), Some(vec![]));
        for _ in 0..SNAP_EPOCHS + 1 {
            s.begin_sync();
        }
        assert_eq!(snaps(&s, first), None, "dropped: resend everything");
        assert!(s.snaps.is_empty());
    }

    #[test]
    #[should_panic(expected = "belongs to a run")]
    fn a_run_member_isnt_removed_alone() {
        let mut s = Instances::new();
        let run = s.add_run(mesh(0), 4);
        let h = s.handle_in_run(run, 2).unwrap();
        s.remove(h);
    }

    #[test]
    fn a_clone_is_another_store() {
        let mut s = Instances::new();
        s.add(mesh(0), Instance::default());
        let c = s.clone();
        assert_ne!(c.id(), s.id());
        assert_eq!((c.len(), c.per_mesh()), (1, s.per_mesh()));
    }

    #[test]
    fn a_run_is_consecutive_hidden_and_writable() {
        let mut s = Instances::new();
        let a = s.add(mesh(0), Instance::default());
        let b = s.add(mesh(0), Instance::default());
        s.remove(a); // a free slot the run must not use
        let run = s.add_run(mesh(1), 600);
        assert_eq!((run.len(), s.len(), s.slots()), (600, 601, 602));
        assert_eq!(s.per_mesh()[1], 600);
        assert!(s.records()[2..].iter().all(|i| i.scale() == Vec3::ZERO));
        for (i, slot) in s.run_mut(run).iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss, reason = "small")]
            let x = i as f32;
            *slot = Instance::new(Vec3::new(x, 0.0, 0.0));
        }
        let h = s.handle_in_run(run, 599).unwrap();
        assert_eq!(h.index(), 601);
        assert_eq!(s.get(h).unwrap().position().x, 599.0);
        assert!(s.handle_in_run(run, 600).is_none());
        assert!(s.remove_run(run));
        assert!(!s.remove_run(run));
        assert_eq!((s.len(), s.per_mesh()[1]), (1, 0));
        assert!(s.get(h).is_none() && s.get(b).is_some());
        assert!(s.handle_in_run(run, 0).is_none());
        // Its slots are free again, and plain instances may use them.
        let d = s.add(mesh(0), Instance::default());
        assert!(d.index() >= 2);
        assert!(s.remove(d));
        // An empty run is harmless.
        let none = s.add_run(mesh(1), 0);
        assert!(none.is_empty() && s.run_mut(none).is_empty());
        assert!(!s.remove_run(none));
    }

    #[test]
    #[should_panic(expected = "was removed")]
    fn writing_a_removed_run_panics() {
        let mut s = Instances::new();
        let run = s.add_run(mesh(0), 4);
        s.remove_run(run);
        let _ = s.run_mut(run);
    }

    /// D84: changes are tracked per 256-slot block and handed to the
    /// renderer as merged runs: the blocks changed since its last sync.
    #[test]
    fn changes_are_tracked_by_block() {
        let mut s = Instances::new();
        let run = s.add_run(mesh(0), 1000);
        let seen = 0;
        assert!(s.counts_changed_since(seen));
        let (_, records, _, meshes) = s.sync_parts();
        assert_eq!(runs(records, seen, 1000), vec![0..1000]);
        assert_eq!(runs(meshes, seen, 1000), vec![0..1000]);
        let seen = s.begin_sync();
        let (_, records, _, _) = s.sync_parts();
        assert!(runs(records, seen, 1000).is_empty(), "synced");
        assert!(!s.counts_changed_since(seen));

        // One instance: its block.
        let h = s.handle_in_run(run, 300).unwrap();
        s.set(h, Instance::default());
        // Two more blocks, not adjacent to it; the last one is cut short.
        let h = s.handle_in_run(run, 999).unwrap();
        s.set(h, Instance::default());
        let h = s.handle_in_run(run, 0).unwrap();
        s.set(h, Instance::default());
        let (_, records, _, meshes) = s.sync_parts();
        assert_eq!(runs(records, seen, 1000), [0..512, 768..1000]);
        assert!(runs(meshes, seen, 1000).is_empty(), "no mesh changed");
        s.begin_sync();

        // A removal changes only the mesh table.
        let lone = s.add(mesh(0), Instance::default());
        assert_eq!(lone.index(), 1000);
        let seen = s.begin_sync();
        s.remove(lone);
        assert!(s.counts_changed_since(seen));
        let (_, records, _, meshes) = s.sync_parts();
        assert!(runs(records, seen, 1001).is_empty());
        assert_eq!(runs(meshes, seen, 1001), vec![768..1001]);
        let seen = s.begin_sync();

        // Rewriting the run marks all of it: whole blocks, so the slot
        // after it (in its last block) goes too.
        let _ = s.run_mut(run);
        let (_, records, _, _) = s.sync_parts();
        assert_eq!(runs(records, seen, 1001), vec![0..1001]);
    }

    /// R4: two renderers syncing one store at different times each get
    /// every change made since their own last sync.
    #[test]
    fn two_renderers_each_see_every_change() {
        let mut s = Instances::new();
        let run = s.add_run(mesh(0), 2000);
        let mut a = s.begin_sync();
        let mut b = s.begin_sync();
        let set = |s: &mut Instances, i: usize| {
            let h = s.handle_in_run(run, i).unwrap();
            s.set(h, Instance::default());
        };
        set(&mut s, 10);
        let (_, records, _, _) = s.sync_parts();
        assert_eq!(runs(records, a, 2000), vec![0..256]);
        a = s.begin_sync();
        set(&mut s, 1500);
        let (_, records, _, _) = s.sync_parts();
        assert_eq!(runs(records, a, 2000), vec![1280..1536]);
        assert_eq!(
            runs(records, b, 2000),
            vec![0..256, 1280..1536],
            "B missed nothing"
        );
        b = s.begin_sync();
        let (_, records, _, _) = s.sync_parts();
        assert!(runs(records, b, 2000).is_empty());
        assert_eq!(
            runs(records, a, 2000),
            vec![1280..1536],
            "A's view is unchanged"
        );
    }

    #[test]
    fn with_capacity_adds_without_allocating() {
        let mut s = Instances::with_capacity(5000);
        let before = kiln_alloc::thread_stats();
        let run = s.add_run(mesh(3), 4000);
        for i in 0..1000 {
            #[allow(clippy::cast_precision_loss, reason = "small")]
            s.add(mesh(3), Instance::new(Vec3::splat(i as f32)));
        }
        let _ = s.run_mut(run);
        let after = kiln_alloc::thread_stats();
        assert_eq!(after.allocs - before.allocs, 0);
    }
}
