//! Physical frame allocator.
//!
//! A bitmap tracks 4 KiB frames in the first 4 GiB of physical memory.  One bit
//! means "used"; zero means "available".  The allocator is deliberately simple
//! and fully testable on the host.

pub const FRAME_SIZE: u64 = 4096;
pub const MAX_PHYSICAL_ADDRESS: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_FRAMES: usize = (MAX_PHYSICAL_ADDRESS / FRAME_SIZE) as usize;
pub const BITMAP_WORDS: usize = MAX_FRAMES / 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysFrame {
    address: u64,
}

impl PhysFrame {
    pub const fn from_address(address: u64) -> Option<Self> {
        if address % FRAME_SIZE == 0 {
            Some(Self { address })
        } else {
            None
        }
    }

    pub const fn containing(address: u64) -> Self {
        Self {
            address: address & !(FRAME_SIZE - 1),
        }
    }

    pub const fn start_address(self) -> u64 {
        self.address
    }

    pub const fn end_address(self) -> u64 {
        self.address + FRAME_SIZE
    }

    pub const fn number(self) -> usize {
        (self.address / FRAME_SIZE) as usize
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub total_frames: usize,
    pub free_frames: usize,
    pub used_frames: usize,
}

impl FrameStats {
    pub fn total_bytes(&self) -> u64 {
        self.total_frames as u64 * FRAME_SIZE
    }

    pub fn free_bytes(&self) -> u64 {
        self.free_frames as u64 * FRAME_SIZE
    }
}

pub struct FrameAllocator<'a> {
    bitmap: &'a mut [u64],
    frames: usize,
    free: usize,
    hint: usize,
}

impl<'a> FrameAllocator<'a> {
    /// Create an allocator in which every frame is initially reserved.
    pub fn new(bitmap: &'a mut [u64]) -> Self {
        let frames = (bitmap.len() * 64).min(MAX_FRAMES);
        for word in bitmap.iter_mut() {
            *word = u64::MAX;
        }
        Self {
            bitmap,
            frames,
            free: 0,
            hint: 0,
        }
    }

    pub fn total_frames(&self) -> usize {
        self.frames
    }

    pub fn free_frames(&self) -> usize {
        self.free
    }

    pub fn stats(&self) -> FrameStats {
        FrameStats {
            total_frames: self.frames,
            free_frames: self.free,
            used_frames: self.frames - self.free,
        }
    }

    /// Mark complete frames covered by an available region as free.
    pub fn mark_available(&mut self, base: u64, length: u64) {
        let (start, end) = self.full_frame_range(base, length);
        for frame in start..end {
            if self.test(frame) {
                self.clear(frame);
                self.free += 1;
            }
        }
    }

    /// Reserve every frame that overlaps `[base, base + length)`.
    pub fn mark_used(&mut self, base: u64, length: u64) {
        let (start, end) = self.overlap_frame_range(base, length);
        for frame in start..end {
            if !self.test(frame) {
                self.set(frame);
                self.free = self.free.saturating_sub(1);
            }
        }
    }

    /// Recompute the free count and prime the allocation hint.
    pub fn finalize(&mut self) {
        let mut free = 0usize;
        for frame in 0..self.frames {
            if !self.test(frame) {
                free += 1;
            }
        }
        self.free = free;
        self.hint = (0..self.frames).find(|&f| !self.test(f)).unwrap_or(0);
    }

    pub fn allocate(&mut self) -> Option<PhysFrame> {
        if self.free == 0 || self.frames == 0 {
            return None;
        }
        for offset in 0..self.frames {
            let frame = (self.hint + offset) % self.frames;
            if !self.test(frame) {
                self.set(frame);
                self.free -= 1;
                self.hint = (frame + 1) % self.frames;
                return Some(PhysFrame {
                    address: frame as u64 * FRAME_SIZE,
                });
            }
        }
        None
    }

    /// Allocate `count` physically contiguous frames.
    pub fn allocate_contiguous(&mut self, count: usize) -> Option<PhysFrame> {
        if count == 0 || count > self.free || count > self.frames {
            return None;
        }
        let mut run = 0usize;
        let mut start = 0usize;
        for frame in 0..self.frames {
            if self.test(frame) {
                run = 0;
            } else {
                if run == 0 {
                    start = frame;
                }
                run += 1;
                if run == count {
                    for f in start..start + count {
                        self.set(f);
                    }
                    self.free -= count;
                    self.hint = (start + count) % self.frames;
                    return Some(PhysFrame {
                        address: start as u64 * FRAME_SIZE,
                    });
                }
            }
        }
        None
    }

    pub fn deallocate(&mut self, frame: PhysFrame) -> bool {
        let index = frame.number();
        if index >= self.frames || !self.test(index) {
            return false;
        }
        self.clear(index);
        self.free += 1;
        if index < self.hint {
            self.hint = index;
        }
        true
    }

    fn full_frame_range(&self, base: u64, length: u64) -> (usize, usize) {
        let start = align_up(base, FRAME_SIZE) / FRAME_SIZE;
        let end = align_down(base.saturating_add(length), FRAME_SIZE) / FRAME_SIZE;
        let start = (start as usize).min(self.frames);
        let end = (end as usize).min(self.frames);
        if end <= start {
            (start, start)
        } else {
            (start, end)
        }
    }

    fn overlap_frame_range(&self, base: u64, length: u64) -> (usize, usize) {
        if length == 0 {
            return (0, 0);
        }
        let start = align_down(base, FRAME_SIZE) / FRAME_SIZE;
        let end = align_up(base.saturating_add(length), FRAME_SIZE) / FRAME_SIZE;
        (
            (start as usize).min(self.frames),
            (end as usize).min(self.frames),
        )
    }

    #[inline]
    fn test(&self, frame: usize) -> bool {
        let word = frame / 64;
        let bit = frame % 64;
        (self.bitmap[word] >> bit) & 1 != 0
    }

    #[inline]
    fn set(&mut self, frame: usize) {
        let word = frame / 64;
        let bit = frame % 64;
        self.bitmap[word] |= 1 << bit;
    }

    #[inline]
    fn clear(&mut self, frame: usize) {
        let word = frame / 64;
        let bit = frame % 64;
        self.bitmap[word] &= !(1 << bit);
    }
}

fn align_up(value: u64, align: u64) -> u64 {
    value.saturating_add(align - 1) & !(align - 1)
}

fn align_down(value: u64, align: u64) -> u64 {
    value & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allocator(frames: usize) -> FrameAllocator<'static> {
        let words = frames.div_ceil(64);
        let bitmap: &'static mut [u64] = Box::leak(vec![0u64; words].into_boxed_slice());
        let mut allocator = FrameAllocator::new(bitmap);
        allocator.frames = frames;
        allocator
    }

    #[test]
    fn starts_fully_reserved() {
        let allocator = allocator(128);
        assert_eq!(allocator.free_frames(), 0);
        assert_eq!(allocator.stats().used_frames, 128);
    }

    #[test]
    fn marks_only_complete_frames_available() {
        let mut allocator = allocator(128);
        allocator.mark_available(0x1000, 0x2FFF);
        allocator.finalize();
        // Frames 1 and 2 are fully covered; frame 3 is only partially covered.
        assert_eq!(allocator.free_frames(), 2);
        assert_eq!(
            allocator.allocate().unwrap().start_address(),
            0x1000
        );
        assert_eq!(
            allocator.allocate().unwrap().start_address(),
            0x2000
        );
        assert!(allocator.allocate().is_none());
    }

    #[test]
    fn reserves_overlapping_frames() {
        let mut allocator = allocator(64);
        allocator.mark_available(0, 64 * FRAME_SIZE);
        allocator.finalize();
        assert_eq!(allocator.free_frames(), 64);
        allocator.mark_used(0x1F00, 0x200);
        allocator.finalize();
        // 0x1F00..0x2100 crosses the frame 1 / frame 2 boundary.
        assert_eq!(allocator.free_frames(), 62);
    }

    #[test]
    fn allocates_and_reuses_contiguous_runs() {
        let mut allocator = allocator(64);
        allocator.mark_available(0, 64 * FRAME_SIZE);
        allocator.finalize();
        let run = allocator.allocate_contiguous(8).unwrap();
        assert_eq!(run.start_address(), 0);
        assert_eq!(allocator.free_frames(), 56);
        assert!(allocator.allocate_contiguous(57).is_none());
        assert!(allocator.allocate_contiguous(56).is_some());
    }

    #[test]
    fn deallocate_returns_frame() {
        let mut allocator = allocator(16);
        allocator.mark_available(0, 16 * FRAME_SIZE);
        allocator.finalize();
        let frame = allocator.allocate().unwrap();
        assert_eq!(allocator.free_frames(), 15);
        assert!(allocator.deallocate(frame));
        assert_eq!(allocator.free_frames(), 16);
        assert!(!allocator.deallocate(frame));
    }
}
