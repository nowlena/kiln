//! Hands out runs of a big buffer: where each mesh's vertices and indices
//! live inside the shared mesh buffers (D76).

/// A free-list allocator over `0..`: first fit, neighbours merged on free.
/// Meshes are added and removed rarely (loading, terrain rebuilds), so a
/// sorted `Vec` scanned front to back is plenty.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ranges {
    /// Free runs below `end`: (start, length), by start, never touching.
    free: Vec<(u32, u32)>,
    /// One past the highest element ever in use and not yet given back.
    end: u32,
}

impl Ranges {
    /// Finds room for `len` elements and returns where it starts. The
    /// buffer must be at least [`end`](Ranges::end) long afterwards.
    pub(crate) fn alloc(&mut self, len: u32) -> u32 {
        if len == 0 {
            return 0;
        }
        if let Some(i) = self.free.iter().position(|&(_, l)| l >= len) {
            let (start, l) = self.free[i];
            if l == len {
                self.free.remove(i);
            } else {
                self.free[i] = (start + len, l - len);
            }
            return start;
        }
        let start = self.end;
        self.end = start
            .checked_add(len)
            .expect("mesh buffers hold under 2^32 elements");
        start
    }

    /// Gives back a run that [`alloc`](Ranges::alloc) returned.
    pub(crate) fn free(&mut self, start: u32, len: u32) {
        if len == 0 {
            return;
        }
        let i = self.free.partition_point(|&(s, _)| s < start);
        debug_assert!(i == 0 || self.free[i - 1].0 + self.free[i - 1].1 <= start);
        debug_assert!(i == self.free.len() || start + len <= self.free[i].0);
        let (mut start, mut len) = (start, len);
        let mut at = i;
        // Merge with the run before and the run after.
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == start {
            start = self.free[i - 1].0;
            len += self.free[i - 1].1;
            self.free.remove(i - 1);
            at = i - 1;
        }
        if at < self.free.len() && start + len == self.free[at].0 {
            len += self.free[at].1;
            self.free.remove(at);
        }
        if start + len == self.end {
            // The top of the buffer: just lower the high-water mark.
            self.end = start;
        } else {
            self.free.insert(at, (start, len));
        }
    }

    /// One past the last element in use: the buffer must be this long.
    pub(crate) fn end(&self) -> u32 {
        self.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    #[test]
    fn first_fit_and_merging() {
        let mut r = Ranges::default();
        assert_eq!(r.alloc(10), 0);
        assert_eq!(r.alloc(20), 10);
        assert_eq!(r.alloc(5), 30);
        assert_eq!(r.end(), 35);
        r.free(10, 20);
        assert_eq!(r.alloc(8), 10, "the hole is used first");
        assert_eq!(r.alloc(12), 18, "and exactly filled");
        assert_eq!(r.alloc(1), 35);
        r.free(0, 10);
        r.free(18, 12);
        r.free(10, 8); // joins both neighbours
        assert_eq!(r.free, [(0, 30)]);
        r.free(35, 1);
        r.free(30, 5);
        assert_eq!(r.end(), 0, "everything given back");
        assert!(r.free.is_empty());
        assert_eq!(r.alloc(0), 0);
    }

    /// Random allocs and frees: live runs never overlap, and freeing
    /// everything returns to empty.
    #[test]
    fn live_runs_never_overlap() {
        let mut rng = Rng::new(11);
        let mut r = Ranges::default();
        let mut live: Vec<(u32, u32)> = Vec::new();
        for _ in 0..3_000 {
            if live.is_empty() || rng.chance(0.55) {
                let len = 1 + rng.below(200);
                let start = r.alloc(len);
                assert!(start + len <= r.end());
                for &(s, l) in &live {
                    assert!(start + len <= s || s + l <= start, "overlap");
                }
                live.push((start, len));
            } else {
                #[allow(clippy::cast_possible_truncation, reason = "a few thousand")]
                let i = rng.below(live.len() as u32) as usize;
                let (s, l) = live.swap_remove(i);
                r.free(s, l);
            }
            // Free runs are sorted, apart, and below the end.
            for w in r.free.windows(2) {
                assert!(w[0].0 + w[0].1 < w[1].0);
            }
            assert!(r.free.last().is_none_or(|&(s, l)| s + l < r.end()));
        }
        for (s, l) in live {
            r.free(s, l);
        }
        assert_eq!(r.end(), 0);
        assert!(r.free.is_empty());
    }
}
