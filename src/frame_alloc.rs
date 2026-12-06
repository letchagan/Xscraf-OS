//! Physical frame bookkeeping: one bit per 4 KiB frame (1 = in use, 0 = free).
//!
//! This module is pure logic over a byte slice (no hardware access), so it can be
//! unit-tested on the host. `memory.rs` places the bitmap in physical RAM and
//! decides which frames may ever be freed.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// Frame number is beyond the end of physical memory tracked by the bitmap.
    OutOfRange,
    /// Frame is not general-purpose RAM (e.g. kernel image, bootloader data,
    /// the bitmap itself, or frame 0) and must never be returned to the pool.
    NotFreeable,
    /// Frame is already free: freeing it again would let two owners share it.
    DoubleFree,
}

pub struct FrameBitmap<'a> {
    bits: &'a mut [u8],
    frames: u64,
    free: u64,
    /// Where the next search starts (keeps allocation roughly O(1) when memory is sparse-used).
    hint: u64,
}

impl<'a> FrameBitmap<'a> {
    /// Create a bitmap tracking `frames` frames, all initially marked in use.
    pub fn new(bits: &'a mut [u8], frames: u64) -> Self {
        assert!((bits.len() as u64) * 8 >= frames, "bitmap too small");
        bits.fill(0xFF);
        FrameBitmap { bits, frames, free: 0, hint: 0 }
    }

    pub fn is_used(&self, n: u64) -> bool {
        self.bits[(n / 8) as usize] & (1 << (n % 8)) != 0
    }

    fn set_used(&mut self, n: u64) {
        self.bits[(n / 8) as usize] |= 1 << (n % 8);
    }

    fn set_free(&mut self, n: u64) {
        self.bits[(n / 8) as usize] &= !(1 << (n % 8));
    }

    /// Setup only: mark frames `start..end` as available.
    pub fn release_range(&mut self, start: u64, end: u64) {
        for n in start..end.min(self.frames) {
            if self.is_used(n) {
                self.set_free(n);
                self.free += 1;
            }
        }
    }

    /// Setup only: mark one frame as permanently in use.
    pub fn reserve(&mut self, n: u64) {
        if n < self.frames && !self.is_used(n) {
            self.set_used(n);
            self.free -= 1;
        }
    }

    /// Take a free frame; returns its frame number.
    pub fn alloc(&mut self) -> Option<u64> {
        if self.free == 0 {
            return None;
        }
        let total_bytes = self.frames.div_ceil(8);
        let start_byte = (self.hint / 8) % total_bytes;
        for i in 0..total_bytes {
            let b = (start_byte + i) % total_bytes;
            let v = self.bits[b as usize];
            if v != 0xFF {
                let n = b * 8 + (!v).trailing_zeros() as u64;
                if n < self.frames {
                    self.set_used(n);
                    self.free -= 1;
                    self.hint = (n + 1) % self.frames;
                    return Some(n);
                }
            }
        }
        None
    }

    /// Return frame `n` to the pool. `freeable` says whether the frame is
    /// general-purpose RAM that may ever be handed out.
    pub fn free(&mut self, n: u64, freeable: impl Fn(u64) -> bool) -> Result<(), FrameError> {
        if n >= self.frames {
            return Err(FrameError::OutOfRange);
        }
        if !freeable(n) {
            return Err(FrameError::NotFreeable);
        }
        if !self.is_used(n) {
            return Err(FrameError::DoubleFree);
        }
        self.set_free(n);
        self.free += 1;
        // Reuse low frames first (keeps memory compact).
        self.hint = self.hint.min(n);
        Ok(())
    }

    pub fn free_count(&self) -> u64 {
        self.free
    }
}
