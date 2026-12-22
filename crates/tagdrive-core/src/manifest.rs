//! File manifests: the ordered list of blocks making up a file revision.

use serde::{Deserialize, Serialize};

use crate::chunk::MAX_SIZE;
use crate::error::Error;
use crate::hash::BlockHash;

/// One block of a file, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ManifestEntry {
    pub hash: BlockHash,
    pub size: u32,
}

/// Validated, ordered list of blocks with precomputed offsets.
///
/// Serializes as a plain JSON array of entries; deserialization validates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<ManifestEntry>", into = "Vec<ManifestEntry>")]
pub struct Manifest {
    entries: Vec<ManifestEntry>,
    /// `offsets[i]` = file offset of `entries[i]`; `offsets.len() == entries.len()`.
    offsets: Vec<u64>,
    total_size: u64,
}

/// Part of a block that overlaps a requested byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockRange {
    /// Index into [`Manifest::entries`].
    pub index: usize,
    pub hash: BlockHash,
    /// Offset of the block's first byte within the file.
    pub file_offset: u64,
    /// First byte to read within the block.
    pub start: u32,
    /// Number of bytes to read from the block.
    pub len: u32,
}

impl Manifest {
    /// Build a manifest; every block size must be in `1..=MAX_SIZE`.
    pub fn new(entries: Vec<ManifestEntry>) -> Result<Self, Error> {
        let mut offsets = Vec::with_capacity(entries.len());
        let mut total: u64 = 0;
        for e in &entries {
            if e.size == 0 {
                return Err(Error::InvalidManifest("block size must be positive"));
            }
            if e.size > MAX_SIZE {
                return Err(Error::InvalidManifest("block size exceeds maximum"));
            }
            offsets.push(total);
            total += u64::from(e.size);
        }
        Ok(Self {
            entries,
            offsets,
            total_size: total,
        })
    }

    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            offsets: Vec::new(),
            total_size: 0,
        }
    }

    pub fn entries(&self) -> &[ManifestEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// File size in bytes (sum of block sizes).
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// File offset of each block, in order.
    pub fn offsets(&self) -> &[u64] {
        &self.offsets
    }

    /// Iterate `(file_offset, entry)` pairs.
    pub fn iter_with_offsets(&self) -> impl Iterator<Item = (u64, &ManifestEntry)> + '_ {
        self.offsets.iter().copied().zip(self.entries.iter())
    }

    /// Index of the block containing byte `offset`, or `None` if `offset >= total_size`.
    pub fn block_at(&self, offset: u64) -> Option<usize> {
        if offset >= self.total_size {
            return None;
        }
        Some(match self.offsets.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        })
    }

    /// Blocks overlapping the half-open byte range `[start, end)` (clamped to the file size),
    /// with the slice of each block to read. Empty if the range is empty or past the end.
    pub fn range(&self, start: u64, end: u64) -> Vec<BlockRange> {
        let end = end.min(self.total_size);
        let mut out = Vec::new();
        if start >= end {
            return out;
        }
        let Some(first) = self.block_at(start) else {
            return out;
        };
        for index in first..self.entries.len() {
            let file_offset = self.offsets[index];
            if file_offset >= end {
                break;
            }
            let size = u64::from(self.entries[index].size);
            let from = start.max(file_offset) - file_offset;
            let to = end.min(file_offset + size) - file_offset;
            out.push(BlockRange {
                index,
                hash: self.entries[index].hash,
                file_offset,
                start: from as u32,
                len: (to - from) as u32,
            });
        }
        out
    }
}

impl Default for Manifest {
    fn default() -> Self {
        Self::empty()
    }
}

impl TryFrom<Vec<ManifestEntry>> for Manifest {
    type Error = Error;

    fn try_from(entries: Vec<ManifestEntry>) -> Result<Self, Error> {
        Self::new(entries)
    }
}

impl From<Manifest> for Vec<ManifestEntry> {
    fn from(m: Manifest) -> Self {
        m.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tag: u8, size: u32) -> ManifestEntry {
        ManifestEntry {
            hash: BlockHash::of(&[tag]),
            size,
        }
    }

    fn sample() -> Manifest {
        Manifest::new(vec![entry(1, 10), entry(2, 20), entry(3, 5)]).unwrap()
    }

    #[test]
    fn offsets_and_total() {
        let m = sample();
        assert_eq!(m.offsets(), &[0, 10, 30]);
        assert_eq!(m.total_size(), 35);
        let pairs: Vec<u64> = m.iter_with_offsets().map(|(o, _)| o).collect();
        assert_eq!(pairs, vec![0, 10, 30]);
        assert_eq!(Manifest::empty().total_size(), 0);
    }

    #[test]
    fn rejects_invalid_sizes() {
        assert!(Manifest::new(vec![entry(1, 0)]).is_err());
        assert!(Manifest::new(vec![entry(1, MAX_SIZE + 1)]).is_err());
        assert!(Manifest::new(vec![entry(1, MAX_SIZE)]).is_ok());
    }

    #[test]
    fn block_at() {
        let m = sample();
        assert_eq!(m.block_at(0), Some(0));
        assert_eq!(m.block_at(9), Some(0));
        assert_eq!(m.block_at(10), Some(1));
        assert_eq!(m.block_at(29), Some(1));
        assert_eq!(m.block_at(34), Some(2));
        assert_eq!(m.block_at(35), None);
    }

    #[test]
    fn range_mapping() {
        let m = sample();
        let r = m.range(5, 32);
        let parts: Vec<(usize, u64, u32, u32)> = r
            .iter()
            .map(|b| (b.index, b.file_offset, b.start, b.len))
            .collect();
        assert_eq!(parts, vec![(0, 0, 5, 5), (1, 10, 0, 20), (2, 30, 0, 2)]);
        assert_eq!(r.iter().map(|b| u64::from(b.len)).sum::<u64>(), 27);
        // Inside one block.
        let r = m.range(12, 15);
        assert_eq!((r.len(), r[0].index, r[0].start, r[0].len), (1, 1, 2, 3));
        // Clamped to end, empty and out-of-range requests.
        assert_eq!(m.range(30, 1000).iter().map(|b| b.len).sum::<u32>(), 5);
        assert!(m.range(7, 7).is_empty());
        assert!(m.range(35, 40).is_empty());
        assert!(Manifest::empty().range(0, 10).is_empty());
    }

    #[test]
    fn serde_roundtrip_validates() {
        let m = sample();
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.starts_with("[{\"hash\":\""));
        let back: Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
        let bad = format!("[{{\"hash\":\"{}\",\"size\":0}}]", BlockHash::of(b"x"));
        assert!(serde_json::from_str::<Manifest>(&bad).is_err());
    }
}
