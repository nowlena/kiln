//! A fixed-capacity ring buffer: keeps the newest `capacity` items and
//! overwrites the oldest. Memory is allocated once and stays bounded forever.

pub(crate) struct Ring<T> {
    buf: Vec<T>,
    /// Index the next push writes to.
    head: usize,
    len: usize,
}

impl<T: Copy + Default> Ring<T> {
    /// Allocates room for `capacity` items, once.
    pub(crate) fn new(capacity: usize) -> Ring<T> {
        assert!(capacity > 0);
        Ring {
            buf: vec![T::default(); capacity],
            head: 0,
            len: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Adds an item, overwriting the oldest if full. Never allocates.
    #[inline]
    pub(crate) fn push(&mut self, v: T) {
        self.buf[self.head] = v;
        self.head += 1;
        if self.head == self.buf.len() {
            self.head = 0;
        }
        self.len = (self.len + 1).min(self.buf.len());
    }

    /// Adds many items (as if pushed one by one, but copied in at most two
    /// blocks).
    pub(crate) fn extend_from_slice(&mut self, items: &[T]) {
        let cap = self.buf.len();
        let items = if items.len() > cap {
            &items[items.len() - cap..]
        } else {
            items
        };
        let first = items.len().min(cap - self.head);
        self.buf[self.head..self.head + first].copy_from_slice(&items[..first]);
        let rest = &items[first..];
        self.buf[..rest.len()].copy_from_slice(rest);
        self.head = (self.head + items.len()) % cap;
        self.len = (self.len + items.len()).min(cap);
    }

    /// The newest item.
    pub(crate) fn last(&self) -> Option<T> {
        (self.len > 0).then(|| self.buf[(self.head + self.buf.len() - 1) % self.buf.len()])
    }

    /// Items from oldest to newest, as (up to) two slices.
    pub(crate) fn as_slices(&self) -> (&[T], &[T]) {
        let start = (self.head + self.buf.len() - self.len) % self.buf.len();
        if start + self.len <= self.buf.len() {
            (&self.buf[start..start + self.len], &[])
        } else {
            (&self.buf[start..], &self.buf[..self.head])
        }
    }

    /// Items from oldest to newest.
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        let (a, b) = self.as_slices();
        a.iter().chain(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contents(r: &Ring<u32>) -> Vec<u32> {
        r.iter().copied().collect()
    }

    #[test]
    fn keeps_newest() {
        let mut r = Ring::new(3);
        assert!(r.len() == 0 && r.last().is_none());
        for i in 1..=5 {
            r.push(i);
        }
        assert_eq!(contents(&r), [3, 4, 5]);
        assert_eq!((r.len(), r.last()), (3, Some(5)));
    }

    #[test]
    fn extend_matches_repeated_push() {
        for cap in 1..7 {
            for start in 0..9u32 {
                for n in 0..12u32 {
                    let mut a = Ring::new(cap);
                    let mut b = Ring::new(cap);
                    for i in 0..start {
                        a.push(i);
                        b.push(i);
                    }
                    let items: Vec<u32> = (100..100 + n).collect();
                    a.extend_from_slice(&items);
                    for &i in &items {
                        b.push(i);
                    }
                    assert_eq!(contents(&a), contents(&b), "cap {cap} start {start} n {n}");
                }
            }
        }
    }
}
