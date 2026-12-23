//! The big-endian bit writer the FLAC and ALAC encoders share.

use std::borrow::{Borrow, BorrowMut};

/// Writes bits most significant first into a byte vector: its own (`Vec<u8>`), or one it
/// appends to (`&mut Vec<u8>`).
#[derive(Default)]
pub(crate) struct BitWriter<B> {
    bytes: B,
    /// The bits not yet a whole byte, in the low `count` bits.
    acc: u64,
    count: u32,
}

impl<B: BorrowMut<Vec<u8>>> BitWriter<B> {
    pub(crate) fn new(bytes: B) -> Self {
        Self {
            bytes,
            acc: 0,
            count: 0,
        }
    }

    /// Writes the low `n` (at most 32) bits of `value`, most significant first.
    pub(crate) fn put(&mut self, value: u64, n: u32) {
        if n == 0 {
            return;
        }
        self.acc = (self.acc << n) | (value & ((1u64 << n) - 1));
        self.count += n;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.borrow_mut().push((self.acc >> self.count) as u8);
        }
        self.acc &= (1u64 << self.count) - 1;
    }

    /// Writes `value` as an `n`-bit two's complement number.
    pub(crate) fn put_signed(&mut self, value: i32, n: u32) {
        self.put(i64::from(value) as u64, n);
    }

    pub(crate) fn zeros(&mut self, mut n: u64) {
        while n >= 32 {
            self.put(0, 32);
            n -= 32;
        }
        self.put(0, n as u32);
    }

    /// Pads with zeros to a whole byte.
    pub(crate) fn align(&mut self) {
        self.put(0, (8 - self.count % 8) % 8);
    }

    /// The whole bytes in the vector, those it held before included.
    pub(crate) fn bytes(&self) -> &[u8] {
        self.bytes.borrow()
    }

    /// Bits in the vector, those it held before included.
    pub(crate) fn len(&self) -> usize {
        self.bytes.borrow().len() * 8 + self.count as usize
    }

    /// Writes the bits `other` holds.
    pub(crate) fn append<C: Borrow<Vec<u8>>>(&mut self, other: &BitWriter<C>) {
        for &byte in other.bytes.borrow() {
            self.put(u64::from(byte), 8);
        }
        self.put(other.acc, other.count);
    }

    /// Pads to a whole byte and returns the vector.
    pub(crate) fn finish(mut self) -> B {
        self.align();
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bit_writer_packs_most_significant_bits_first() {
        let mut bits = BitWriter::<Vec<u8>>::default();
        bits.put(0b101, 3);
        bits.put(0xffff_ffff, 32);
        bits.put(0, 5);
        assert_eq!(bits.len(), 40);
        let mut other = BitWriter::<Vec<u8>>::default();
        other.put(1, 1);
        bits.append(&other);
        assert_eq!(
            bits.finish(),
            [0b1011_1111, 0xff, 0xff, 0xff, 0b1110_0000, 0x80]
        );
    }
}
