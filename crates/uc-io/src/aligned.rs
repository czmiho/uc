/// Direct I/O needs memory, offsets and lengths aligned to the logical block.
/// 4 KiB satisfies every common device, including 512e disks.
pub const ALIGN: usize = 4096;

/// Heap buffer whose slice starts at a 4 KiB boundary.
pub struct AlignedBuf {
    raw: Vec<u8>,
    start: usize,
    cap: usize,
    pub len: usize,
}

impl AlignedBuf {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(ALIGN).next_multiple_of(ALIGN);
        let raw = vec![0; cap + ALIGN];
        let addr = raw.as_ptr() as usize;
        Self { start: addr.next_multiple_of(ALIGN) - addr, raw, cap, len: 0 }
    }
    pub fn space(&mut self) -> &mut [u8] {
        &mut self.raw[self.start..self.start + self.cap]
    }
    pub fn data(&self) -> &[u8] {
        &self.raw[self.start..self.start + self.len]
    }
    pub fn capacity(&self) -> usize {
        self.cap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn is_aligned() {
        for n in [1, 4096, 5000, 1 << 20] {
            let mut b = AlignedBuf::new(n);
            assert_eq!(b.space().as_ptr() as usize % ALIGN, 0);
            assert!(b.space().len() >= n && b.space().len().is_multiple_of(ALIGN));
        }
    }
}
