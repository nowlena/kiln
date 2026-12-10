//! Crowds push apart (D120): no rigid-body solver, a soft push per tick.
//!
//! Each body adds up its own pushes from the bodies round it (a gather,
//! not a scatter over pairs), so no two chunks of the job pool write the
//! same body and every sum runs in grid order: the same bits on 1 and 8
//! threads.

use crate::grid::{Entry, Grid, vertical_gap};
use kiln_jobs::{JobName, Jobs};
use kiln_math::Vec3;

/// Sorted bodies per chunk on the pool: fixed, so the chunks are the
/// same on every machine (D69).
pub const SEPARATE_CHUNK: usize = 1024;

static SEPARATE: JobName = JobName::new("physics::separate");

impl Grid {
    /// How far each body should move this tick to leave the bodies it
    /// overlaps, written to `pushes` by id (its place in the slice given
    /// to [`build`](Grid::build); resized to fit). Each overlapping pair
    /// shares the overlap, and `strength` of it (0.4 is soft; 1 parts
    /// them at once if nothing else moves) is pushed this tick, along
    /// the ground. Bodies at different heights that don't overlap don't
    /// push.
    ///
    /// A body the game won't move (the player, a tower) still pushes the
    /// others away: the game ignores its own push. With `jobs`, the work
    /// runs on the pool in chunks of [`SEPARATE_CHUNK`]; the result is the
    /// same bits either way.
    pub fn separate(&mut self, jobs: Option<&Jobs>, strength: f32, pushes: &mut Vec<Vec3>) {
        let n = self.sorted.len();
        let mut gathered = std::mem::take(&mut self.pushes);
        gathered.clear();
        gathered.resize(n, Vec3::ZERO);
        let k = 0.5 * strength;
        {
            let grid = &*self;
            match jobs {
                Some(jobs) if n >= 2 * SEPARATE_CHUNK && jobs.threads() > 1 => {
                    jobs.named(&SEPARATE).for_each_chunk(
                        &mut gathered,
                        SEPARATE_CHUNK,
                        |job, out| grid.gather(job.start, out, k),
                    );
                }
                _ => grid.gather(0, &mut gathered, k),
            }
        }
        pushes.clear();
        pushes.resize(self.len(), Vec3::ZERO);
        for (e, &p) in self.sorted.iter().zip(&gathered) {
            pushes[e.id as usize] = p;
        }
        self.pushes = gathered;
        // The big bodies, in order, against what they cover and each
        // other: a scatter, on one thread.
        for (i, me) in self.big.iter().enumerate() {
            let r = me.r + self.cell() * 0.5;
            self.visit_cells(me.x, me.z, r, |q| {
                let d = push(me, q, k);
                pushes[me.id as usize] += d;
                pushes[q.id as usize] -= d;
            });
            for q in &self.big[i + 1..] {
                let d = push(me, q, k);
                pushes[me.id as usize] += d;
                pushes[q.id as usize] -= d;
            }
        }
    }

    /// The pushes on sorted bodies `start..start + out.len()`.
    fn gather(&self, start: usize, out: &mut [Vec3], k: f32) {
        let reach = self.cell();
        for (i, o) in out.iter_mut().enumerate() {
            let p = &self.sorted[start + i];
            let mut sum = Vec3::ZERO;
            self.visit_cells(p.x, p.z, reach, |q| {
                if q.id != p.id {
                    sum += push(p, q, k);
                }
            });
            *o = sum;
        }
    }

    /// Calls `f` for every sorted (small) body in the cells within
    /// `reach` of (`x`, `z`), in grid order.
    #[inline]
    fn visit_cells(&self, x: f32, z: f32, reach: f32, mut f: impl FnMut(&Entry)) {
        if self.sorted.is_empty() {
            return;
        }
        let (x0, x1) = (self.cx(x - reach), self.cx(x + reach));
        for cz in self.cz(z - reach)..=self.cz(z + reach) {
            let (a, b) = self.run(cz, x0, x1);
            for q in &self.sorted[a..b] {
                f(q);
            }
        }
    }
}

/// `p`'s share of the push away from `q` (zero if they don't overlap).
#[inline(always)]
fn push(p: &Entry, q: &Entry, k: f32) -> Vec3 {
    let (dx, dz) = (p.x - q.x, p.z - q.z);
    let gap = vertical_gap(p, q);
    let flat2 = dx * dx + dz * dz;
    let rr = p.r + q.r;
    let d2 = flat2 + gap * gap;
    if d2 >= rr * rr {
        return Vec3::ZERO;
    }
    let depth = rr - d2.sqrt();
    if flat2 > 1e-12 {
        let s = depth * k / flat2.sqrt();
        Vec3::new(dx * s, 0.0, dz * s)
    } else {
        // Exactly on top of each other: part along X, by id.
        let s = if p.id < q.id { -depth * k } else { depth * k };
        Vec3::new(s, 0.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use crate::grid::{Body, Grid};
    use kiln_jobs::{Jobs, JobsConfig};
    use kiln_math::{Rng, Vec3};

    #[test]
    fn same_bits_on_any_thread_count_and_crowds_part() {
        let mut rng = Rng::new(4);
        let start: Vec<Vec3> = (0..2500)
            .map(|_| Vec3::new(rng.range_f32(-40.0, 40.0), 0.0, rng.range_f32(-40.0, 40.0)))
            .collect();
        let run = |jobs: Option<&Jobs>| {
            let mut p = start.clone();
            let mut g = Grid::new(1.2);
            let mut pushes = Vec::new();
            for _ in 0..30 {
                g.build(&p, |&c| Body::sphere(c, if c.x > 37.0 { 2.0 } else { 0.5 }));
                g.separate(jobs, 0.4, &mut pushes);
                for (x, d) in p.iter_mut().zip(&pushes) {
                    *x += *d;
                }
            }
            p
        };
        let one = run(None);
        let pool = Jobs::new(&JobsConfig {
            workers: Some(3),
            ..JobsConfig::default()
        });
        let four = run(Some(&pool));
        assert!(
            one.iter()
                .zip(&four)
                .all(|(a, b)| a.x.to_bits() == b.x.to_bits() && a.z.to_bits() == b.z.to_bits())
        );
        // The overlap's total depth shrinks fast (pairs stay barely
        // touching: soft pushes close in on contact).
        let depth = |p: &[Vec3]| {
            let r = |c: Vec3| if c.x > 37.0 { 2.0 } else { 0.5 };
            let mut g = Grid::new(1.2);
            g.build(p, |&c| Body::sphere(c, r(c)));
            let mut pairs = Vec::new();
            g.pairs(&mut pairs);
            pairs
                .iter()
                .map(|&(a, b)| {
                    let (a, b) = (p[a as usize], p[b as usize]);
                    r(a) + r(b) - (a - b).length()
                })
                .sum::<f32>()
        };
        assert!(
            depth(&one) * 20.0 < depth(&start),
            "{} vs {}",
            depth(&one),
            depth(&start)
        );
    }
}
