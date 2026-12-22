//! Deterministic test data: a seeded ChaCha8 generator so failures reproduce byte-for-byte.

use std::io::{self, Read, Write};
use std::path::Path;

use rand_chacha::rand_core::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;

/// Seed used by [`DataGen::default`].
pub const DEFAULT_SEED: u64 = 0x7a6d_6472_6976_6531;

/// Deterministic random data generator.
#[derive(Clone, Debug)]
pub struct DataGen {
    rng: ChaCha8Rng,
}

impl Default for DataGen {
    fn default() -> Self {
        Self::new(DEFAULT_SEED)
    }
}

impl DataGen {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: ChaCha8Rng::seed_from_u64(seed),
        }
    }

    pub fn fill(&mut self, buf: &mut [u8]) {
        self.rng.fill_bytes(buf);
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        self.fill(&mut v);
        v
    }

    /// Uniform integer in `0..bound` (`bound > 0`).
    pub fn below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "bound must be positive");
        self.rng.next_u64() % bound
    }

    /// Random lowercase alphanumeric string (e.g. file names).
    pub fn name(&mut self, len: usize) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        (0..len)
            .map(|_| ALPHABET[self.below(ALPHABET.len() as u64) as usize] as char)
            .collect()
    }

    /// Streams `len` bytes into `path` (creating/truncating it) without holding them in memory.
    pub fn write_file(&mut self, path: impl AsRef<Path>, len: u64) -> io::Result<()> {
        let mut f = io::BufWriter::new(std::fs::File::create(path)?);
        io::copy(&mut self.reader(len), &mut f)?;
        f.flush()
    }

    /// A reader yielding `len` deterministic bytes (constant memory; for large-transfer tests).
    pub fn reader(&mut self, len: u64) -> DataReader {
        DataReader {
            rng: ChaCha8Rng::seed_from_u64(self.rng.next_u64()),
            remaining: len,
        }
    }

    /// Returns `data` with `len` fresh random bytes inserted at `offset`.
    pub fn insert(&mut self, data: &[u8], offset: usize, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + len);
        out.extend_from_slice(&data[..offset]);
        out.extend_from_slice(&self.bytes(len));
        out.extend_from_slice(&data[offset..]);
        out
    }

    /// Overwrites `data[offset..offset + len]` with fresh random bytes.
    pub fn overwrite(&mut self, data: &mut [u8], offset: usize, len: usize) {
        self.fill(&mut data[offset..offset + len]);
    }
}

/// See [`DataGen::reader`].
#[derive(Debug)]
pub struct DataReader {
    rng: ChaCha8Rng,
    remaining: u64,
}

impl Read for DataReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        self.rng.fill_bytes(&mut buf[..n]);
        self.remaining -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_for_seed() {
        assert_eq!(DataGen::new(7).bytes(64), DataGen::new(7).bytes(64));
        assert_ne!(DataGen::new(7).bytes(64), DataGen::new(8).bytes(64));
        assert_eq!(DataGen::default().name(12), DataGen::default().name(12));
    }

    #[test]
    fn reader_and_file() {
        let mut out = Vec::new();
        DataGen::new(1)
            .reader(100_000)
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out.len(), 100_000);
        let dir = crate::harness::temp_dir();
        let p = dir.path().join("f");
        DataGen::new(1).write_file(&p, 100_000).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), out);
    }

    #[test]
    fn mutations() {
        let mut g = DataGen::new(3);
        let base = g.bytes(1000);
        let ins = g.insert(&base, 500, 10);
        assert_eq!(ins.len(), 1010);
        assert_eq!(&ins[..500], &base[..500]);
        assert_eq!(&ins[510..], &base[500..]);
        let mut ow = base.clone();
        g.overwrite(&mut ow, 100, 50);
        assert_eq!(&ow[..100], &base[..100]);
        assert_ne!(&ow[100..150], &base[100..150]);
    }
}
