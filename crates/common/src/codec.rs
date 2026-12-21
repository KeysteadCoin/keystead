//! Canonical binary serialization.
//!
//! Every value has exactly one encoding: integers are fixed-width
//! little-endian and lists carry a `u32` length. Decoders take an explicit
//! maximum length for every list, so hostile input cannot force a large
//! allocation.

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum DecodeError {
    #[error("unexpected end of input")]
    UnexpectedEof,
    #[error("length {len} exceeds maximum {max}")]
    TooLong { len: usize, max: usize },
    #[error("trailing bytes after value")]
    TrailingBytes,
    #[error("invalid value: {0}")]
    Invalid(&'static str),
}

pub trait Encode {
    fn encode(&self, out: &mut Vec<u8>);

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }
}

pub trait Decode: Sized {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError>;

    /// Decodes a value that must occupy the whole buffer.
    fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let v = Self::decode(&mut r)?;
        r.finish()?;
        Ok(v)
    }
}

pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len()
    }

    pub fn finish(&self) -> Result<(), DecodeError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.buf.len() < n {
            return Err(DecodeError::UnexpectedEof);
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Reads a list length and rejects it if it exceeds `max`.
    pub fn len(&mut self, max: usize) -> Result<usize, DecodeError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(DecodeError::TooLong { len, max });
        }
        Ok(len)
    }

    /// Reads a length-prefixed list of at most `max` items.
    pub fn vec<T: Decode>(&mut self, max: usize) -> Result<Vec<T>, DecodeError> {
        let len = self.len(max)?;
        let mut out = Vec::with_capacity(reservation::<T>(len, self.remaining()));
        for _ in 0..len {
            out.push(T::decode(self)?);
        }
        Ok(out)
    }

    /// Reads a length-prefixed byte string of at most `max` bytes.
    pub fn bytes(&mut self, max: usize) -> Result<Vec<u8>, DecodeError> {
        let len = self.len(max)?;
        Ok(self.take(len)?.to_vec())
    }
}

/// How many `T`s to reserve for a list claiming `len` items with
/// `remaining` input bytes left: never more memory than the input itself
/// (pentest F-16). Every item takes at least a byte to encode, so capping
/// the count at `remaining` alone still let a 1 MB block claiming 62,500
/// transactions reserve 62,500 whole `Tx`s; the list grows past this as
/// items actually decode. Only a capacity hint: what decodes is unchanged.
fn reservation<T>(len: usize, remaining: usize) -> usize {
    let per_item = std::mem::size_of::<T>().max(1);
    len.min(remaining / per_item)
}

/// Writes a `u32` list length. Lists longer than `u32::MAX` cannot be built
/// from decodable input, so the length saturates instead of panicking.
pub fn write_len(out: &mut Vec<u8>, len: usize) {
    u32::try_from(len).unwrap_or(u32::MAX).encode(out);
}

pub fn write_vec<T: Encode>(out: &mut Vec<u8>, items: &[T]) {
    write_len(out, items.len());
    for item in items {
        item.encode(out);
    }
}

pub fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_len(out, bytes.len());
    out.extend_from_slice(bytes);
}

impl Encode for u8 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
}

impl Decode for u8 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.u8()
    }
}

impl Encode for u32 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

impl Decode for u32 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.u32()
    }
}

impl Encode for u64 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

impl Decode for u64 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.u64()
    }
}

impl<const N: usize> Encode for [u8; N] {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self);
    }
}

impl<const N: usize> Decode for [u8; N] {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.array()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_little_endian() {
        assert_eq!(0x0102_0304u32.to_bytes(), vec![4, 3, 2, 1]);
        assert_eq!(u64::from_bytes(&[1, 0, 0, 0, 0, 0, 0, 0]), Ok(1));
    }

    #[test]
    fn rejects_trailing_and_truncated_input() {
        assert_eq!(u32::from_bytes(&[0; 5]), Err(DecodeError::TrailingBytes));
        assert_eq!(u32::from_bytes(&[0; 3]), Err(DecodeError::UnexpectedEof));
    }

    #[test]
    fn list_length_is_bounded_before_allocating() {
        let mut bytes = Vec::new();
        write_len(&mut bytes, 1_000_000);
        let mut r = Reader::new(&bytes);
        assert_eq!(
            r.vec::<u64>(10),
            Err(DecodeError::TooLong {
                len: 1_000_000,
                max: 10
            })
        );
        // Within the cap but longer than the input: fails without a big alloc.
        let mut r = Reader::new(&bytes);
        assert_eq!(r.vec::<u64>(2_000_000), Err(DecodeError::UnexpectedEof));
    }

    /// Pentest F-16: a list's reservation is capped by the input's bytes,
    /// not just its item count, whatever an item's size in memory.
    #[test]
    fn a_reservation_never_exceeds_the_input_in_bytes() {
        struct Big([u8; 4_096]);
        for (len, remaining) in [(62_500, 1_000_000), (1, 4_095), (10, 1 << 20), (0, 9)] {
            let reserved = reservation::<Big>(len, remaining);
            assert!(reserved <= len);
            assert!(reserved * std::mem::size_of::<Big>() <= remaining);
        }
        // Small items: one per input byte at most, as before.
        assert_eq!(reservation::<u8>(1_000_000, 10), 10);
        assert_eq!(reservation::<u64>(3, 1_000), 3);
        // A zero-sized item reserves nothing real; no division by zero.
        assert_eq!(reservation::<()>(5, 2), 2);
        // And a list of big items still decodes past its reservation.
        let mut bytes = Vec::new();
        write_vec(&mut bytes, &[[7u8; 64]; 3]);
        let mut r = Reader::new(&bytes);
        assert_eq!(r.vec::<[u8; 64]>(3), Ok(vec![[7u8; 64]; 3]));
        let _ = Big([0; 4_096]).0;
    }

    #[test]
    fn vec_round_trip() {
        let mut bytes = Vec::new();
        write_vec(&mut bytes, &[1u32, 2, 3]);
        let mut r = Reader::new(&bytes);
        assert_eq!(r.vec::<u32>(3), Ok(vec![1, 2, 3]));
        assert!(r.finish().is_ok());
    }
}
