//! The grid for moving things (D116): a uniform grid over the ground
//! (X and Z), rebuilt from the game's own stores every tick.
//!
//! Like bucketing rows by a rounded coordinate: two things that touch are
//! always in the same or neighbouring cells, so each looks only there.
//! Nothing is kept between ticks: the game hands [`Grid::build`] a slice
//! of its things and a function giving each one's [`Body`], then asks.

use crate::shapes::{Capsule, Sphere, closest_points_segments, ray_capsule};
use kiln_jobs::{JobName, Jobs};
use kiln_math::{Aabb, Vec3};

/// Two bodies that overlap: their places in the slice given to
/// [`Grid::build`], the smaller first.
pub type Pair = (u32, u32);

/// Pairs on the pool are found in this many bands (of rows, or of the
/// sorted order), each its own list, joined in band order (D116, D69).
pub const BANDS: usize = 64;

/// Below this many bodies [`Grid::pairs_on`] stays on the calling
/// thread: waking the workers costs more than the work (D116: 1,000
/// bodies take 21 µs alone, 49 µs median on the pool).
pub const PARALLEL_MIN: usize = 4096;

/// The dense layout is used while the grid's bounds hold at most this many
/// cells per body (D116); the sorted layout beyond.
pub const DENSE_CELLS_PER_BODY: usize = 4;

/// Cells along one axis at most: bodies further out share the edge
/// cells (slower, still exact).
const MAX_AXIS: u32 = 1 << 15;

static PAIRS: JobName = JobName::new("physics::pairs");

/// A moving thing as the grid sees it: an upright capsule (a sphere when
/// `half_height` is 0). Its core goes from `half_height` below `center`
/// to `half_height` above.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Body {
    /// The middle.
    pub center: Vec3,
    /// Its reach round the core: on the ground, a circle this wide.
    pub radius: f32,
    /// Half the length of its upright core (0 for a sphere).
    pub half_height: f32,
}

impl Body {
    /// A sphere (a circle on the ground).
    #[inline]
    #[must_use]
    pub const fn sphere(center: Vec3, radius: f32) -> Body {
        Body {
            center,
            radius,
            half_height: 0.0,
        }
    }

    /// An upright capsule: a character or a monster.
    #[inline]
    #[must_use]
    pub const fn upright(center: Vec3, radius: f32, half_height: f32) -> Body {
        Body {
            center,
            radius,
            half_height,
        }
    }

    /// The same shape as a [`Capsule`].
    #[inline]
    #[must_use]
    pub fn capsule(self) -> Capsule {
        Capsule::upright(self.center, self.half_height, self.radius)
    }

    /// True if the two overlap (touching doesn't count).
    #[inline]
    #[must_use]
    pub fn overlaps(self, o: Body) -> bool {
        hit(&Entry::new(self, 0), &Entry::new(o, 0))
    }
}

/// One body as the grid keeps it: copied into cell order, so the pair
/// loop reads memory in sequence.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(crate) struct Entry {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub r: f32,
    pub h: f32,
    pub id: u32,
}

const _: () = assert!(size_of::<Entry>() == 24);

impl Entry {
    #[inline]
    fn new(b: Body, id: u32) -> Entry {
        Entry {
            x: b.center.x,
            y: b.center.y,
            z: b.center.z,
            r: b.radius,
            h: b.half_height,
            id,
        }
    }

    #[inline]
    pub fn body(&self) -> Body {
        Body::upright(Vec3::new(self.x, self.y, self.z), self.r, self.h)
    }
}

/// The exact test between two upright capsules: their cores are vertical,
/// so the distance is the ground distance and the gap between their
/// heights.
#[inline(always)]
pub(crate) fn hit(a: &Entry, b: &Entry) -> bool {
    let dx = a.x - b.x;
    let dz = a.z - b.z;
    let gap = vertical_gap(a, b);
    let rr = a.r + b.r;
    dx * dx + dz * dz + gap * gap < rr * rr
}

/// How far apart two upright cores are in height (0 if their spans
/// overlap).
#[inline(always)]
pub(crate) fn vertical_gap(a: &Entry, b: &Entry) -> f32 {
    let g = (a.y - b.y).abs() - (a.h + b.h);
    if g > 0.0 { g } else { 0.0 }
}

#[inline(always)]
fn pair(a: u32, b: u32) -> Pair {
    if a < b { (a, b) } else { (b, a) }
}

/// How a grid holds its cells, picked at each build (D116).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Layout {
    /// A start index per cell (a counting sort): fastest when the bounds
    /// are packed with bodies.
    #[default]
    Dense,
    /// Bodies sorted by cell key, no memory per cell: for bodies spread
    /// over a big world (a cell's right neighbour follows it in the
    /// order; the next row is found by a cursor that only moves forward).
    Sorted,
}

/// A uniform grid over the ground: see the [module docs](self).
///
/// Build it each tick with [`build`](Grid::build), then ask for every
/// overlapping [`pairs`](Grid::pairs) (or [`pairs_on`](Grid::pairs_on)
/// the job pool), or what [`touches`](Grid::touching) a shape. Results
/// are places in the slice given to `build`, in an order fixed by the
/// input (grid order, then band order): the same on every machine and
/// thread count (D121).
///
/// Height is checked in the exact test, not by the grid: things at
/// different heights still separate; a game with many floors gets more
/// candidates, not wrong answers.
///
/// **Cell size:** about twice the usual radius. Bodies wider than half a
/// cell (bosses, towers) are kept aside and test the cells they cover;
/// a few are cheap (1% of bodies: +8–23%, D116).
#[derive(Clone, Debug, Default)]
pub struct Grid {
    cell: f32,
    inv: f32,
    minx: f32,
    minz: f32,
    nx: u32,
    nz: u32,
    layout: Layout,
    /// Dense: where each cell's bodies start in `sorted` (cells + 1).
    start: Vec<u32>,
    /// Sorted: each sorted body's cell key, `z * nx + x`.
    keys: Vec<u32>,
    /// The bodies narrower than a cell, in cell order.
    pub(crate) sorted: Vec<Entry>,
    /// The wider ones, in input order.
    pub(crate) big: Vec<Entry>,
    count: usize,
    // Build scratch.
    tmp: Vec<Entry>,
    tmp_keys: Vec<u32>,
    cursor: Vec<u32>,
    hist: Vec<u32>,
    bands: Vec<Vec<Pair>>,
    /// Gathered pushes, in cell order ([`separate`](Grid::separate)).
    pub(crate) pushes: Vec<Vec3>,
    grew: u64,
}

impl Grid {
    /// An empty grid with cells `cell` metres wide.
    ///
    /// # Panics
    /// If `cell` isn't a positive, finite number.
    #[must_use]
    pub fn new(cell: f32) -> Grid {
        assert!(cell > 0.0 && cell.is_finite(), "a grid cell of {cell} m");
        Grid {
            cell,
            inv: 1.0 / cell,
            nx: 1,
            nz: 1,
            bands: (0..BANDS).map(|_| Vec::new()).collect(),
            ..Grid::default()
        }
    }

    /// A grid with room for `bodies` and `pairs`, so building and pairing
    /// allocate nothing until the counts pass them. The dense layout's
    /// cells are reserved for `bodies × 4`.
    #[must_use]
    pub fn with_capacity(cell: f32, bodies: usize, pairs: usize) -> Grid {
        let mut g = Grid::new(cell);
        g.reserve(bodies, pairs);
        g
    }

    /// Reserves room for `bodies` and `pairs` (see
    /// [`with_capacity`](Grid::with_capacity)).
    pub fn reserve(&mut self, bodies: usize, pairs: usize) {
        let cells = bodies * DENSE_CELLS_PER_BODY + 64;
        reserve_to(&mut self.start, cells + 1);
        reserve_to(&mut self.cursor, cells);
        for v in [&mut self.keys, &mut self.tmp_keys] {
            reserve_to(v, bodies);
        }
        for v in [&mut self.sorted, &mut self.tmp] {
            reserve_to(v, bodies);
        }
        reserve_to(&mut self.big, bodies / 16 + 16);
        reserve_to(&mut self.hist, 2048);
        reserve_to(&mut self.pushes, bodies);
        // Bands are uneven: each gets room for a quarter of the pairs.
        let per = (pairs / 4).max(64);
        for b in &mut self.bands {
            reserve_to(b, per);
        }
    }

    /// The cell size, in metres.
    #[must_use]
    pub fn cell(&self) -> f32 {
        self.cell
    }

    /// Bodies in the last build.
    #[must_use]
    pub fn len(&self) -> usize {
        self.count
    }

    /// True if the last build had no bodies.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The layout the last build picked.
    #[must_use]
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Cells along X and Z in the last build.
    #[must_use]
    pub fn dims(&self) -> (u32, u32) {
        (self.nx, self.nz)
    }

    /// Bodies the last build kept aside as wider than half a cell.
    #[must_use]
    pub fn big_count(&self) -> usize {
        self.big.len()
    }

    /// How many times the grid's own memory grew (an allocation each)
    /// since it was made. Once warmed up, or reserved with
    /// [`with_capacity`](Grid::with_capacity), it stays put.
    #[must_use]
    pub fn grew(&self) -> u64 {
        self.grew
    }

    /// Rebuilds the grid from `items`: `body` says where each one is and
    /// how big. Its place in `items` is the id every answer uses.
    ///
    /// # Panics
    /// With 2³² − 1 items or more.
    pub fn build<T>(&mut self, items: &[T], body: impl Fn(&T) -> Body) {
        self.build_with(items.len(), |i| body(&items[i]));
    }

    /// [`build`](Grid::build) from a function of the index: for bodies
    /// that aren't one slice (several stores, or the player plus a
    /// crowd).
    ///
    /// # Panics
    /// With 2³² − 1 bodies or more.
    pub fn build_with(&mut self, count: usize, body: impl Fn(usize) -> Body) {
        assert!(count < u32::MAX as usize, "{count} bodies in one grid");
        let caps = self.capacities();
        self.count = count;
        self.tmp.clear();
        self.big.clear();
        let half = self.cell * 0.5;
        let (mut lox, mut loz, mut hix, mut hiz) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for i in 0..count {
            let b = body(i);
            #[allow(clippy::cast_possible_truncation, reason = "checked above")]
            let e = Entry::new(b, i as u32);
            if b.radius > half {
                self.big.push(e);
                continue;
            }
            lox = lox.min(e.x);
            loz = loz.min(e.z);
            hix = hix.max(e.x);
            hiz = hiz.max(e.z);
            self.tmp.push(e);
        }
        let n = self.tmp.len();
        if n == 0 {
            (lox, loz, hix, hiz) = (0.0, 0.0, 0.0, 0.0);
        }
        self.minx = lox;
        self.minz = loz;
        self.nx = axis_cells(hix - lox, self.inv);
        self.nz = axis_cells(hiz - loz, self.inv);
        let cells = self.nx as usize * self.nz as usize;
        self.layout = if cells <= n * DENSE_CELLS_PER_BODY + 64 {
            Layout::Dense
        } else {
            Layout::Sorted
        };
        // Every body's cell key, then a stable sort by it.
        self.tmp_keys.clear();
        for i in 0..n {
            let e = &self.tmp[i];
            let k = self.cz(e.z) * self.nx + self.cx(e.x);
            self.tmp_keys.push(k);
        }
        match self.layout {
            Layout::Dense => self.counting_sort(cells),
            Layout::Sorted => self.radix_sort(),
        }
        if self.capacities() != caps {
            self.grew += 1;
        }
    }

    /// Dense: start per cell, bodies placed in cell order.
    fn counting_sort(&mut self, cells: usize) {
        self.start.clear();
        self.start.resize(cells + 1, 0);
        for &k in &self.tmp_keys {
            self.start[k as usize + 1] += 1;
        }
        for c in 0..cells {
            self.start[c + 1] += self.start[c];
        }
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.start[..cells]);
        self.sorted.clear();
        self.sorted.resize(self.tmp.len(), Entry::default());
        for (e, &k) in self.tmp.iter().zip(&self.tmp_keys) {
            let at = &mut self.cursor[k as usize];
            self.sorted[*at as usize] = *e;
            *at += 1;
        }
        self.keys.clear();
    }

    /// Sorted: an LSD radix sort on the keys, 11 bits a pass, only as
    /// many passes as the keys need.
    fn radix_sort(&mut self) {
        let n = self.tmp.len();
        let total = self.nx * self.nz;
        let bits = 32 - total.leading_zeros();
        let passes = bits.div_ceil(11).max(1);
        self.keys.clear();
        self.keys.resize(n, 0);
        self.sorted.clear();
        self.sorted.resize(n, Entry::default());
        self.hist.clear();
        self.hist.resize(2048, 0);
        // Data moves tmp → sorted, then swaps back, each pass.
        for pass in 0..passes {
            let shift = pass * 11;
            self.hist.fill(0);
            for &k in &self.tmp_keys {
                self.hist[((k >> shift) & 2047) as usize] += 1;
            }
            let mut sum = 0;
            for h in &mut self.hist {
                let c = *h;
                *h = sum;
                sum += c;
            }
            for i in 0..n {
                let k = self.tmp_keys[i];
                let d = &mut self.hist[((k >> shift) & 2047) as usize];
                self.keys[*d as usize] = k;
                self.sorted[*d as usize] = self.tmp[i];
                *d += 1;
            }
            std::mem::swap(&mut self.keys, &mut self.tmp_keys);
            std::mem::swap(&mut self.sorted, &mut self.tmp);
        }
        std::mem::swap(&mut self.keys, &mut self.tmp_keys);
        std::mem::swap(&mut self.sorted, &mut self.tmp);
        self.start.clear();
    }

    fn capacities(&self) -> [usize; 10] {
        [
            self.start.capacity(),
            self.keys.capacity(),
            self.sorted.capacity(),
            self.big.capacity(),
            self.tmp.capacity(),
            self.tmp_keys.capacity(),
            self.cursor.capacity(),
            self.hist.capacity(),
            self.pushes.capacity(),
            self.bands.iter().map(Vec::capacity).sum(),
        ]
    }

    #[inline(always)]
    pub(crate) fn cx(&self, x: f32) -> u32 {
        // A saturating cast: below the bounds (or NaN) is 0.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let c = ((x - self.minx) * self.inv) as u32;
        c.min(self.nx - 1)
    }

    #[inline(always)]
    pub(crate) fn cz(&self, z: f32) -> u32 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let c = ((z - self.minz) * self.inv) as u32;
        c.min(self.nz - 1)
    }

    /// The sorted bodies in row `cz`, columns `x0..=x1`: one run.
    #[inline]
    pub(crate) fn run(&self, cz: u32, x0: u32, x1: u32) -> (usize, usize) {
        let r = cz * self.nx;
        match self.layout {
            Layout::Dense => (
                self.start[(r + x0) as usize] as usize,
                self.start[(r + x1) as usize + 1] as usize,
            ),
            Layout::Sorted => {
                let (lo, hi) = (r + x0, r + x1);
                (
                    self.keys.partition_point(|&k| k < lo),
                    self.keys.partition_point(|&k| k <= hi),
                )
            }
        }
    }

    /// Calls `f` for every body that may touch the rectangle `x0..x1`,
    /// `z0..z1` grown by `reach` (which must cover the shape's own reach):
    /// the cells round it, then every big body.
    #[inline]
    fn visit_rect(
        &self,
        x0: f32,
        z0: f32,
        x1: f32,
        z1: f32,
        reach: f32,
        mut f: impl FnMut(&Entry),
    ) {
        if !self.sorted.is_empty() {
            let r = reach + self.cell * 0.5;
            let (cx0, cx1) = (self.cx(x0 - r), self.cx(x1 + r));
            for cz in self.cz(z0 - r)..=self.cz(z1 + r) {
                let (a, b) = self.run(cz, cx0, cx1);
                for e in &self.sorted[a..b] {
                    f(e);
                }
            }
        }
        for e in &self.big {
            f(e);
        }
    }

    // ------------------------------------------------------------ pairs

    /// Every pair of bodies that overlap, in grid order, into `out`
    /// (cleared first). One thread; see [`pairs_on`](Grid::pairs_on).
    pub fn pairs(&self, out: &mut Vec<Pair>) {
        out.clear();
        let n = self.sorted.len();
        match self.layout {
            Layout::Dense => self.pairs_rows(0..self.nz, out),
            Layout::Sorted => self.pairs_range(0..n, out),
        }
        self.pairs_big(out);
    }

    /// [`pairs`](Grid::pairs) on the job pool: 64 bands, each into its
    /// own list, joined in band order, so `out` is the same, in the same
    /// order, as one thread's (D116). Under [`PARALLEL_MIN`] bodies it
    /// stays on the calling thread.
    pub fn pairs_on(&mut self, jobs: &Jobs, out: &mut Vec<Pair>) {
        if self.sorted.len() < PARALLEL_MIN || jobs.threads() < 2 {
            self.pairs(out);
            return;
        }
        let caps = self.capacities();
        let cap_out = out.capacity();
        let mut bands = std::mem::take(&mut self.bands);
        if bands.len() != BANDS {
            bands.resize_with(BANDS, Vec::new);
        }
        {
            let grid = &*self;
            let n = grid.sorted.len();
            jobs.named(&PAIRS)
                .for_each_chunk(&mut bands, 1, |job, band| {
                    let band = &mut band[0];
                    band.clear();
                    match grid.layout {
                        Layout::Dense => {
                            let per = grid.nz.div_ceil(BANDS as u32);
                            #[allow(clippy::cast_possible_truncation, reason = "64 bands")]
                            let r0 = (job.index as u32 * per).min(grid.nz);
                            grid.pairs_rows(r0..(r0 + per).min(grid.nz), band);
                        }
                        Layout::Sorted => {
                            let per = n.div_ceil(BANDS);
                            let a = (job.index * per).min(n);
                            grid.pairs_range(a..(a + per).min(n), band);
                        }
                    }
                });
        }
        out.clear();
        for b in &bands {
            out.extend_from_slice(b);
        }
        self.bands = bands;
        self.pairs_big(out);
        if self.capacities() != caps || out.capacity() != cap_out {
            self.grew += 1;
        }
    }

    /// Dense: pairs whose first body is in rows `rows`. Each body looks at
    /// the rest of its own cell and the cell to its right (one run), and
    /// the three cells of the next row (another run): every pair once.
    fn pairs_rows(&self, rows: std::ops::Range<u32>, out: &mut Vec<Pair>) {
        let (s, e, nx, nz) = (&self.start, &self.sorted, self.nx, self.nz);
        for cz in rows {
            for cx in 0..nx {
                let c = (cz * nx + cx) as usize;
                let (a, b) = (s[c] as usize, s[c + 1] as usize);
                if a == b {
                    continue;
                }
                let end1 = if cx + 1 < nx { s[c + 2] } else { s[c + 1] } as usize;
                let (a2, b2) = if cz + 1 < nz {
                    let r = ((cz + 1) * nx) as usize;
                    (
                        s[r + cx.saturating_sub(1) as usize] as usize,
                        s[r + (cx + 1).min(nx - 1) as usize + 1] as usize,
                    )
                } else {
                    (0, 0)
                };
                for i in a..b {
                    let p = &e[i];
                    for q in &e[i + 1..end1] {
                        if hit(p, q) {
                            out.push(pair(p.id, q.id));
                        }
                    }
                    for q in &e[a2..b2] {
                        if hit(p, q) {
                            out.push(pair(p.id, q.id));
                        }
                    }
                }
            }
        }
    }

    /// Sorted: pairs whose first body is at `range` in the sorted order.
    /// The same pairs in the same order as the dense layout.
    fn pairs_range(&self, range: std::ops::Range<usize>, out: &mut Vec<Pair>) {
        let (k, e, nx) = (&self.keys, &self.sorted, self.nx);
        let n = k.len();
        let mut cur = range.start;
        for i in range {
            let key = k[i];
            let cx = key % nx;
            let p = &e[i];
            let last = if cx + 1 < nx { key + 1 } else { key };
            let mut j = i + 1;
            while j < n && k[j] <= last {
                if hit(p, &e[j]) {
                    out.push(pair(p.id, e[j].id));
                }
                j += 1;
            }
            let lo = key + nx - u32::from(cx > 0);
            let hi = key + nx + u32::from(cx + 1 < nx);
            if cur < i {
                cur = i;
            }
            while cur < n && k[cur] < lo {
                cur += 1;
            }
            let mut j = cur;
            while j < n && k[j] <= hi {
                if hit(p, &e[j]) {
                    out.push(pair(p.id, e[j].id));
                }
                j += 1;
            }
        }
    }

    /// The big bodies against the cells they cover, then each other.
    fn pairs_big(&self, out: &mut Vec<Pair>) {
        for (k, me) in self.big.iter().enumerate() {
            if !self.sorted.is_empty() {
                let r = me.r + self.cell * 0.5;
                let (x0, x1) = (self.cx(me.x - r), self.cx(me.x + r));
                for cz in self.cz(me.z - r)..=self.cz(me.z + r) {
                    let (a, b) = self.run(cz, x0, x1);
                    for q in &self.sorted[a..b] {
                        if hit(me, q) {
                            out.push(pair(me.id, q.id));
                        }
                    }
                }
            }
            for q in &self.big[k + 1..] {
                if hit(me, q) {
                    out.push(pair(me.id, q.id));
                }
            }
        }
    }

    // ------------------------------------------------------------ queries

    /// Every body overlapping `body` (exact), pushed onto `out` in grid
    /// order.
    pub fn touching(&self, body: Body, out: &mut Vec<u32>) {
        let me = Entry::new(body, u32::MAX);
        let c = body.center;
        self.visit_rect(c.x, c.z, c.x, c.z, body.radius, |e| {
            if hit(&me, e) {
                out.push(e.id);
            }
        });
    }

    /// Every body whose ground circle comes within `radius` of (`x`, `z`),
    /// whatever its height: a tower's reach. Pushed onto `out` in grid
    /// order.
    pub fn in_reach(&self, x: f32, z: f32, radius: f32, out: &mut Vec<u32>) {
        self.visit_rect(x, z, x, z, radius, |e| {
            let (dx, dz) = (e.x - x, e.z - z);
            let rr = radius + e.r;
            if dx * dx + dz * dz < rr * rr {
                out.push(e.id);
            }
        });
    }

    /// Every body overlapping the box, pushed onto `out` in grid order.
    pub fn in_box(&self, b: Aabb, out: &mut Vec<u32>) {
        self.visit_rect(b.min.x, b.min.z, b.max.x, b.max.z, 0.0, |e| {
            // An upright core against a box: the ground distance and the
            // height gap add up exactly.
            let gx = (b.min.x - e.x).max(e.x - b.max.x).max(0.0);
            let gz = (b.min.z - e.z).max(e.z - b.max.z).max(0.0);
            let gy = (b.min.y - (e.y + e.h)).max((e.y - e.h) - b.max.y).max(0.0);
            if gx * gx + gy * gy + gz * gz < e.r * e.r {
                out.push(e.id);
            }
        });
    }

    /// Every body a sphere of `radius` touches on its way from `from` to
    /// `to` (a bullet's path this tick), pushed onto `out` in grid order.
    /// Long paths visit a strip of cells, row by row.
    pub fn along(&self, from: Vec3, to: Vec3, radius: f32, out: &mut Vec<u32>) {
        self.visit_segment(from, to, radius, |e| {
            let (_, _, c1, c2) = closest_points_segments(
                from,
                to,
                Vec3::new(e.x, e.y - e.h, e.z),
                Vec3::new(e.x, e.y + e.h, e.z),
            );
            let rr = radius + e.r;
            if (c1 - c2).length_squared() < rr * rr {
                out.push(e.id);
            }
        });
    }

    /// The first body a sphere of `radius` meets on its way from `from` to
    /// `to`: its id and how far along (0 at `from`, 1 at `to`; 0 if it
    /// starts inside one). `skip` (an id, or `u32::MAX`) is ignored: the
    /// shooter itself. Ties go to the first in grid order.
    #[must_use]
    pub fn first_along(&self, from: Vec3, to: Vec3, radius: f32, skip: u32) -> Option<(u32, f32)> {
        let d = to - from;
        let mut best: Option<(u32, f32)> = None;
        self.visit_segment(from, to, radius, |e| {
            if e.id == skip {
                return;
            }
            let wide = Capsule::upright(Vec3::new(e.x, e.y, e.z), e.h, e.r + radius);
            // Starting inside counts as a hit at once (a shot point-blank).
            let (_, q) = crate::shapes::closest_point_segment(from, wide.a, wide.b);
            let inside = (from - q).length_squared() < wide.radius * wide.radius;
            let t = if inside {
                Some(0.0)
            } else {
                ray_capsule(from, d, &wide, 1.0)
            };
            if let Some(t) = t
                && best.is_none_or(|b| t < b.1)
            {
                best = Some((e.id, t));
            }
        });
        best
    }

    /// The first body a capsule moving by `d` meets: its id and the
    /// fraction of `d` done. `skip` (an id, or `u32::MAX`) is ignored.
    #[must_use]
    pub fn sweep_capsule(&self, c: &Capsule, d: Vec3, skip: u32) -> Option<(u32, f32)> {
        let lo = c.a.min(c.b);
        let hi = c.a.max(c.b);
        let lo = lo.min(lo + d);
        let hi = hi.max(hi + d);
        let mut best: Option<(u32, f32)> = None;
        self.visit_rect(lo.x, lo.z, hi.x, hi.z, c.radius, |e| {
            if e.id == skip {
                return;
            }
            let other = Capsule::upright(Vec3::new(e.x, e.y, e.z), e.h, e.r);
            if let Some(t) = crate::shapes::sweep_capsule_capsule(c, d, &other)
                && best.is_none_or(|b| t < b.1)
            {
                best = Some((e.id, t));
            }
        });
        best
    }

    /// The first body a sphere moving by `d` meets (see
    /// [`sweep_capsule`](Grid::sweep_capsule)).
    #[must_use]
    pub fn sweep_sphere(&self, s: Sphere, d: Vec3, skip: u32) -> Option<(u32, f32)> {
        self.sweep_capsule(&Capsule::new(s.center, s.center, s.radius), d, skip)
    }

    /// The body with `id` as the last build saw it, if it is there. Looks
    /// through the grid: for checks and drawing, not loops.
    #[must_use]
    pub fn body(&self, id: u32) -> Option<Body> {
        self.sorted
            .iter()
            .chain(&self.big)
            .find(|e| e.id == id)
            .map(Entry::body)
    }

    /// Every body as built, in grid order (the big ones last), with its
    /// id: for drawing.
    pub fn bodies(&self) -> impl Iterator<Item = (u32, Body)> + '_ {
        self.sorted
            .iter()
            .chain(&self.big)
            .map(|e| (e.id, e.body()))
    }

    /// The cells round a segment, row by row, then the big bodies.
    fn visit_segment(&self, from: Vec3, to: Vec3, radius: f32, mut f: impl FnMut(&Entry)) {
        if !self.sorted.is_empty() {
            let r = radius + self.cell * 0.5;
            let (z0, z1) = (from.z.min(to.z), from.z.max(to.z));
            let dz = to.z - from.z;
            for cz in self.cz(z0 - r)..=self.cz(z1 + r) {
                // The row's band of z, grown by the reach, and the part of
                // the segment inside it.
                #[allow(clippy::cast_precision_loss, reason = "cell counts")]
                let band_lo = self.minz + cz as f32 * self.cell - r;
                let band_hi = band_lo + self.cell + 2.0 * r;
                let (t0, t1) = if dz == 0.0 {
                    if from.z < band_lo || from.z > band_hi {
                        continue;
                    }
                    (0.0, 1.0)
                } else {
                    let (a, b) = ((band_lo - from.z) / dz, (band_hi - from.z) / dz);
                    let (a, b) = if a < b { (a, b) } else { (b, a) };
                    let (a, b) = (a.max(0.0), b.min(1.0));
                    if a > b {
                        continue;
                    }
                    (a, b)
                };
                let xa = from.x + (to.x - from.x) * t0;
                let xb = from.x + (to.x - from.x) * t1;
                let (cx0, cx1) = (self.cx(xa.min(xb) - r), self.cx(xa.max(xb) + r));
                let (a, b) = self.run(cz, cx0, cx1);
                for e in &self.sorted[a..b] {
                    f(e);
                }
            }
        }
        for e in &self.big {
            f(e);
        }
    }
}

/// Cells along an axis spanning `extent` metres.
fn axis_cells(extent: f32, inv: f32) -> u32 {
    let n = extent * inv;
    if n.is_finite() && n < MAX_AXIS as f32 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked"
        )]
        let c = n as u32 + 1;
        c
    } else {
        MAX_AXIS
    }
}

fn reserve_to<T>(v: &mut Vec<T>, n: usize) {
    v.reserve(n.saturating_sub(v.len()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    fn bodies(n: usize, half: f32, seed: u64) -> Vec<Body> {
        let mut rng = Rng::new(seed);
        (0..n)
            .map(|_| {
                let c = Vec3::new(
                    rng.range_f32(-half, half),
                    rng.range_f32(0.0, 1.0),
                    rng.range_f32(-half, half),
                );
                if rng.chance(0.02) {
                    Body::sphere(c, 3.0)
                } else if rng.chance(0.5) {
                    Body::upright(c, rng.range_f32(0.2, 0.6), rng.range_f32(0.0, 0.8))
                } else {
                    Body::sphere(c, rng.range_f32(0.2, 0.6))
                }
            })
            .collect()
    }

    fn brute(b: &[Body]) -> Vec<Pair> {
        let mut out = Vec::new();
        for i in 0..b.len() {
            for j in i + 1..b.len() {
                if b[i].overlaps(b[j]) {
                    #[allow(clippy::cast_possible_truncation, reason = "a test")]
                    out.push((i as u32, j as u32));
                }
            }
        }
        out
    }

    #[test]
    fn pairs_match_brute_force_in_both_layouts() {
        for (n, half, seed) in [(0, 1.0, 1), (1, 1.0, 2), (500, 12.0, 3), (400, 300.0, 4)] {
            let b = bodies(n, half, seed);
            let want = brute(&b);
            let mut g = Grid::new(1.2);
            g.build(&b, |x| *x);
            let mut got = Vec::new();
            g.pairs(&mut got);
            let mut sorted = got.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, want, "n {n}, layout {:?}", g.layout());
        }
    }

    #[test]
    fn layouts_agree_in_order() {
        let b = bodies(800, 15.0, 9);
        let mut g = Grid::new(1.2);
        g.build(&b, |x| *x);
        assert_eq!(g.layout(), Layout::Dense);
        let mut dense = Vec::new();
        g.pairs(&mut dense);
        // Force the sorted layout on the same bounds.
        g.layout = Layout::Sorted;
        g.keys.clear();
        let nx = g.nx;
        for e in &g.sorted {
            let k = g.cz(e.z) * nx + g.cx(e.x);
            g.keys.push(k);
        }
        let mut sorted = Vec::new();
        g.pairs(&mut sorted);
        assert_eq!(dense, sorted);
    }

    #[test]
    fn queries() {
        let b = bodies(600, 10.0, 5);
        let mut g = Grid::new(1.2);
        g.build(&b, |x| *x);
        let mut got = Vec::new();
        let probe = Body::upright(Vec3::new(1.0, 0.5, -2.0), 1.5, 0.5);
        g.touching(probe, &mut got);
        got.sort_unstable();
        let want: Vec<u32> = (0..b.len() as u32)
            .filter(|&i| b[i as usize].overlaps(probe))
            .collect();
        assert_eq!(got, want);
        got.clear();
        g.in_reach(1.0, -2.0, 4.0, &mut got);
        got.sort_unstable();
        let want: Vec<u32> = (0..b.len() as u32)
            .filter(|&i| {
                let c = b[i as usize].center;
                let rr = 4.0 + b[i as usize].radius;
                (c.x - 1.0) * (c.x - 1.0) + (c.z + 2.0) * (c.z + 2.0) < rr * rr
            })
            .collect();
        assert_eq!(got, want);
    }
}
