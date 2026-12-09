//! The records stored per zone and per counter sample.

/// One finished zone: 16 bytes.
///
/// `start` is the raw tick count. The other 64 bits hold the duration in
/// ticks (40 bits: about 4 minutes at 4.5 GHz, so even a long loading hitch
/// fits), the interned name (16 bits) and the nesting depth (8 bits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct ZoneEvent {
    pub start: u64,
    packed: u64,
}

const _: () = assert!(size_of::<ZoneEvent>() == 16);

const DUR_BITS: u32 = 40;
const DUR_MAX: u64 = (1 << DUR_BITS) - 1;
const NAME_SHIFT: u32 = DUR_BITS;
const DEPTH_SHIFT: u32 = DUR_BITS + 16;

impl ZoneEvent {
    #[inline(always)]
    pub(crate) fn new(start: u64, end: u64, name: u16, depth: u8) -> ZoneEvent {
        let dur = end.saturating_sub(start).min(DUR_MAX);
        ZoneEvent {
            start,
            packed: dur | (u64::from(name) << NAME_SHIFT) | (u64::from(depth) << DEPTH_SHIFT),
        }
    }

    #[inline]
    pub(crate) fn dur(self) -> u64 {
        self.packed & DUR_MAX
    }

    #[inline]
    pub(crate) fn end(self) -> u64 {
        self.start + self.dur()
    }

    #[inline]
    pub(crate) fn name(self) -> u16 {
        (self.packed >> NAME_SHIFT) as u16
    }

    #[inline]
    pub(crate) fn depth(self) -> u8 {
        (self.packed >> DEPTH_SHIFT) as u8
    }
}

/// One counter sample: a named value at a moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CounterEvent {
    pub ticks: u64,
    pub value: f64,
    pub name: u16,
}

/// One frame: from the end of the previous frame to the end of this one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameRecord {
    pub start: u64,
    pub end: u64,
    /// Ticks of the frame spent waiting (vsync, the frame limiter), as
    /// reported with `add_wait`. The rest is the CPU's work.
    pub wait: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_round_trips() {
        let e = ZoneEvent::new(1_000, 1_500, 0xABCD, 7);
        assert_eq!(
            (e.start, e.dur(), e.end(), e.name(), e.depth()),
            (1_000, 500, 1_500, 0xABCD, 7)
        );
    }

    #[test]
    fn duration_saturates_instead_of_wrapping() {
        let e = ZoneEvent::new(0, u64::MAX, 1, 255);
        assert_eq!(e.dur(), DUR_MAX);
        assert_eq!((e.name(), e.depth()), (1, 255));
        // end before start (should never happen) gives 0, not garbage
        assert_eq!(ZoneEvent::new(10, 5, 1, 0).dur(), 0);
    }
}
