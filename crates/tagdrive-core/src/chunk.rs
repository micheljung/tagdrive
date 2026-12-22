//! Content-defined chunking: FastCDC 2020 (`fastcdc` crate, pinned), min 256 KiB / avg 1 MiB /
//! max 4 MiB, normalization level 1, default gear table; chunk ids are BLAKE3-256.
//!
//! The streaming chunkers keep exactly one buffer of [`MAX_SIZE`] bytes. A cut point is only
//! computed once the buffer holds `MAX_SIZE` bytes (or the input ended), so the boundaries are
//! identical to chunking the whole input in memory.

use std::io::{self, Read};

use fastcdc::v2020 as cdc;

use crate::hash::BlockHash;

/// Identifier recorded alongside manifests; bump when parameters or algorithm change.
pub const CHUNKER_ID: &str = "fastcdc-2020-v1";
/// Minimum chunk size (every chunk except a file's last one is at least this long).
pub const MIN_SIZE: u32 = 256 * 1024;
/// Target average chunk size.
pub const AVG_SIZE: u32 = 1024 * 1024;
/// Maximum chunk size; also the maximum block size accepted by the block store.
pub const MAX_SIZE: u32 = 4 * 1024 * 1024;

/// Location and hash of a chunk within the chunked input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChunkInfo {
    pub offset: u64,
    pub len: u32,
    pub hash: BlockHash,
}

/// A chunk borrowed from a streaming chunker's buffer (valid until the next call).
#[derive(Debug, Clone, Copy)]
pub struct Chunk<'a> {
    pub offset: u64,
    pub hash: BlockHash,
    pub data: &'a [u8],
}

impl Chunk<'_> {
    pub fn len(&self) -> u32 {
        // Chunks never exceed MAX_SIZE, which fits in u32.
        self.data.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn info(&self) -> ChunkInfo {
        ChunkInfo {
            offset: self.offset,
            len: self.len(),
            hash: self.hash,
        }
    }
}

/// FastCDC 2020 masks for normalization level 1 (same derivation as `fastcdc::v2020::FastCDC`).
fn masks() -> (u64, u64) {
    let bits = cdc::logarithm2(AVG_SIZE);
    (
        cdc::MASKS[(bits + 1) as usize],
        cdc::MASKS[(bits - 1) as usize],
    )
}

/// Length of the next chunk at the start of `data`. `data` must hold at least `MAX_SIZE` bytes
/// unless it is the tail of the input.
fn cut_len(data: &[u8], mask_s: u64, mask_l: u64) -> usize {
    let (_, len) = cdc::cut(
        data,
        MIN_SIZE as usize,
        AVG_SIZE as usize,
        MAX_SIZE as usize,
        mask_s,
        mask_l,
        mask_s << 1,
        mask_l << 1,
    );
    len
}

/// Chunk an in-memory buffer.
pub fn chunk_slice(data: &[u8]) -> Vec<ChunkInfo> {
    let (mask_s, mask_l) = masks();
    let mut out = Vec::with_capacity(data.len() / AVG_SIZE as usize + 1);
    let mut pos = 0;
    while pos < data.len() {
        let len = cut_len(&data[pos..], mask_s, mask_l);
        out.push(ChunkInfo {
            offset: pos as u64,
            len: len as u32,
            hash: BlockHash::of(&data[pos..pos + len]),
        });
        pos += len;
    }
    out
}

/// Buffer and cut-point state shared by the sync and async chunkers.
struct ChunkBuf {
    buf: Box<[u8]>,
    start: usize,
    end: usize,
    eof: bool,
    offset: u64,
    mask_s: u64,
    mask_l: u64,
}

impl ChunkBuf {
    fn new() -> Self {
        let (mask_s, mask_l) = masks();
        Self {
            buf: vec![0u8; MAX_SIZE as usize].into_boxed_slice(),
            start: 0,
            end: 0,
            eof: false,
            offset: 0,
            mask_s,
            mask_l,
        }
    }

    /// Whether more input must be read before a cut point can be computed.
    fn needs_fill(&self) -> bool {
        !self.eof && self.end - self.start < self.buf.len()
    }

    /// Free space to read into (compacts pending bytes to the front first).
    fn spare(&mut self) -> &mut [u8] {
        if self.start > 0 {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        &mut self.buf[self.end..]
    }

    fn filled(&mut self, n: usize) {
        if n == 0 {
            self.eof = true;
        } else {
            self.end += n;
        }
    }

    fn take(&mut self) -> Option<Chunk<'_>> {
        debug_assert!(!self.needs_fill());
        if self.start == self.end {
            return None;
        }
        let pending = &self.buf[self.start..self.end];
        let len = cut_len(pending, self.mask_s, self.mask_l);
        let data = &pending[..len];
        let chunk = Chunk {
            offset: self.offset,
            hash: BlockHash::of(data),
            data,
        };
        self.start += len;
        self.offset += len as u64;
        Some(chunk)
    }
}

/// Streaming chunker over [`std::io::Read`] with a single `MAX_SIZE` buffer.
///
/// ```
/// # use tagdrive_core::chunk::StreamChunker;
/// let mut c = StreamChunker::new(&b"hello"[..]);
/// let first = c.next_chunk().unwrap().unwrap();
/// assert_eq!((first.offset, first.data), (0, &b"hello"[..]));
/// assert!(c.next_chunk().unwrap().is_none());
/// ```
pub struct StreamChunker<R> {
    reader: R,
    state: ChunkBuf,
}

impl<R: Read> StreamChunker<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            state: ChunkBuf::new(),
        }
    }

    /// Next chunk, or `None` at end of input.
    pub fn next_chunk(&mut self) -> io::Result<Option<Chunk<'_>>> {
        while self.state.needs_fill() {
            match self.reader.read(self.state.spare()) {
                Ok(n) => self.state.filled(n),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(self.state.take())
    }

    /// Bytes consumed into chunks so far.
    pub fn position(&self) -> u64 {
        self.state.offset
    }

    pub fn into_inner(self) -> R {
        self.reader
    }
}

#[cfg(feature = "tokio")]
pub use self::async_chunker::AsyncStreamChunker;

#[cfg(feature = "tokio")]
mod async_chunker {
    use tokio::io::{AsyncRead, AsyncReadExt};

    use super::{Chunk, ChunkBuf};

    /// Streaming chunker over [`tokio::io::AsyncRead`]; same boundaries as
    /// [`super::StreamChunker`].
    pub struct AsyncStreamChunker<R> {
        reader: R,
        state: ChunkBuf,
    }

    impl<R: AsyncRead + Unpin> AsyncStreamChunker<R> {
        pub fn new(reader: R) -> Self {
            Self {
                reader,
                state: ChunkBuf::new(),
            }
        }

        /// Next chunk, or `None` at end of input.
        pub async fn next_chunk(&mut self) -> std::io::Result<Option<Chunk<'_>>> {
            while self.state.needs_fill() {
                let n = self.reader.read(self.state.spare()).await?;
                self.state.filled(n);
            }
            Ok(self.state.take())
        }

        /// Bytes consumed into chunks so far.
        pub fn position(&self) -> u64 {
            self.state.offset
        }

        pub fn into_inner(self) -> R {
            self.reader
        }
    }
}

/// Deterministic test-data generator shared with the golden-vector fixture (and a future
/// TypeScript port): SplitMix64 seeded with `seed`, each output emitted as 8 little-endian bytes,
/// truncated to `len`.
#[cfg(test)]
pub(crate) fn splitmix_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        out.extend_from_slice(&z.to_le_bytes());
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use proptest::prelude::*;
    use serde::{Deserialize, Serialize};

    use super::*;

    const GOLDEN_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/chunks.json");
    const GOLDEN: &str = include_str!("../tests/golden/chunks.json");

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Golden {
        chunker: String,
        min_size: u32,
        avg_size: u32,
        max_size: u32,
        generator: String,
        cases: Vec<GoldenCase>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct GoldenCase {
        /// "splitmix64" or "zeros".
        input: String,
        seed: u64,
        len: u64,
        /// BLAKE3 of the whole input, to validate generator ports.
        input_hash: BlockHash,
        chunks: Vec<ChunkInfo>,
    }

    fn case_input(input: &str, seed: u64, len: u64) -> Vec<u8> {
        match input {
            "splitmix64" => splitmix_bytes(seed, len as usize),
            "zeros" => vec![0; len as usize],
            other => panic!("unknown golden input kind {other}"),
        }
    }

    fn compute_golden() -> Golden {
        let specs: &[(&str, u64, u64)] = &[
            ("splitmix64", 0, 0),
            ("splitmix64", 1, 100),
            ("splitmix64", 2, MIN_SIZE as u64),
            ("splitmix64", 3, MIN_SIZE as u64 + 1),
            ("splitmix64", 42, 5 * 1024 * 1024 + 123),
            ("splitmix64", 7, 16 * 1024 * 1024),
            ("zeros", 0, 9 * 1024 * 1024 + 7),
        ];
        let cases = specs
            .iter()
            .map(|&(input, seed, len)| {
                let data = case_input(input, seed, len);
                GoldenCase {
                    input: input.to_string(),
                    seed,
                    len,
                    input_hash: BlockHash::of(&data),
                    chunks: chunk_slice(&data),
                }
            })
            .collect();
        Golden {
            chunker: CHUNKER_ID.to_string(),
            min_size: MIN_SIZE,
            avg_size: AVG_SIZE,
            max_size: MAX_SIZE,
            generator: "splitmix64: state += 0x9E3779B97F4A7C15; z = state; \
                        z = (z ^ z>>30) * 0xBF58476D1CE4E5B9; z = (z ^ z>>27) * 0x94D049BB133111EB; \
                        z ^= z>>31; emit z as 8 little-endian bytes; truncate to len"
                .to_string(),
            cases,
        }
    }

    fn stream_all<R: Read>(r: R) -> Vec<ChunkInfo> {
        let mut c = StreamChunker::new(r);
        let mut out = Vec::new();
        while let Some(chunk) = c.next_chunk().unwrap() {
            out.push(chunk.info());
        }
        out
    }

    /// Reader that returns at most `step` bytes per call, to exercise refills.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(buf.len()).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// Set `TAGDRIVE_REGEN_GOLDEN=1` to rewrite the fixture (only after an intentional change,
    /// together with a new `CHUNKER_ID`).
    #[test]
    fn golden_vectors() {
        let computed = compute_golden();
        if std::env::var_os("TAGDRIVE_REGEN_GOLDEN").is_some() {
            let json = serde_json::to_string_pretty(&computed).unwrap() + "\n";
            std::fs::write(GOLDEN_PATH, json).unwrap();
            return;
        }
        let expected: Golden = serde_json::from_str(GOLDEN).unwrap();
        assert_eq!(
            computed, expected,
            "chunker output changed vs {GOLDEN_PATH}"
        );
        // Streaming paths must reproduce the in-memory boundaries.
        for case in &expected.cases {
            let data = case_input(&case.input, case.seed, case.len);
            assert_eq!(stream_all(&data[..]), case.chunks);
            let trickle = Trickle {
                data: &data,
                step: 65_537,
            };
            assert_eq!(stream_all(trickle), case.chunks);
        }
    }

    #[test]
    fn matches_fastcdc_reference_iterator() {
        let data = splitmix_bytes(42, 5 * 1024 * 1024 + 123);
        let ours: Vec<(u64, u32)> = chunk_slice(&data)
            .iter()
            .map(|c| (c.offset, c.len))
            .collect();
        let reference: Vec<(u64, u32)> = cdc::FastCDC::new(&data, MIN_SIZE, AVG_SIZE, MAX_SIZE)
            .map(|c| (c.offset as u64, c.length as u32))
            .collect();
        assert_eq!(ours, reference);
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn async_matches_sync() {
        let data = splitmix_bytes(9, 6 * 1024 * 1024 + 5);
        let expected = chunk_slice(&data);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let got = rt.block_on(async {
            let mut c = AsyncStreamChunker::new(&data[..]);
            let mut out = Vec::new();
            while let Some(chunk) = c.next_chunk().await.unwrap() {
                out.push(chunk.info());
            }
            out
        });
        assert_eq!(got, expected);
    }

    #[test]
    fn sizes_within_bounds() {
        for (seed, len) in [(11u64, 20 * 1024 * 1024usize), (12, 7 * 1024 * 1024 + 3)] {
            let data = splitmix_bytes(seed, len);
            let chunks = chunk_slice(&data);
            let (last, rest) = chunks.split_last().unwrap();
            for c in rest {
                assert!(
                    (MIN_SIZE..=MAX_SIZE).contains(&c.len),
                    "chunk len {}",
                    c.len
                );
            }
            assert!(last.len >= 1 && last.len <= MAX_SIZE);
            let mut expected_offset = 0;
            for c in &chunks {
                assert_eq!(c.offset, expected_offset);
                expected_offset += c.len as u64;
            }
            assert_eq!(expected_offset, len as u64);
            // Average should be in the neighbourhood of AVG_SIZE for random data.
            let avg = len as f64 / chunks.len() as f64;
            assert!(avg > 0.5 * AVG_SIZE as f64 && avg < 2.0 * AVG_SIZE as f64);
        }
        // Pathological (all zeros) input is cut at MAX_SIZE.
        let zeros = vec![0u8; 3 * MAX_SIZE as usize + 1];
        let lens: Vec<u32> = chunk_slice(&zeros).iter().map(|c| c.len).collect();
        assert_eq!(lens, vec![MAX_SIZE, MAX_SIZE, MAX_SIZE, 1]);
    }

    /// 64 MiB base input and its chunk hashes, computed once for all proptest cases.
    fn base_64mib() -> &'static (Vec<u8>, HashSet<BlockHash>) {
        static BASE: std::sync::OnceLock<(Vec<u8>, HashSet<BlockHash>)> =
            std::sync::OnceLock::new();
        BASE.get_or_init(|| {
            let data = splitmix_bytes(64, 64 * 1024 * 1024);
            let hashes = chunk_slice(&data).iter().map(|c| c.hash).collect();
            (data, hashes)
        })
    }

    proptest! {
        // Fixed RNG seed keeps CI deterministic; failures found earlier are replayed from
        // proptest-regressions/chunk.txt.
        #![proptest_config(ProptestConfig {
            cases: 32,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x7461_6764_7269_7665),
            ..ProptestConfig::default()
        })]

        /// Inserting 1 MiB into a 64 MiB file must leave almost all chunks reusable, so a
        /// re-upload transfers only a small delta (AC3: < 5% of a 256 MiB file).
        #[test]
        fn insert_locality(pos_frac in 0.05f64..0.95, seed in any::<u64>()) {
            let (base, known) = base_64mib();
            let pos = (base.len() as f64 * pos_frac) as usize;
            let mut modified = Vec::with_capacity(base.len() + 1024 * 1024);
            modified.extend_from_slice(&base[..pos]);
            modified.extend_from_slice(&splitmix_bytes(seed, 1024 * 1024));
            modified.extend_from_slice(&base[pos..]);

            let chunks = chunk_slice(&modified);
            let new_bytes: u64 = chunks
                .iter()
                .filter(|c| !known.contains(&c.hash))
                .map(|c| c.len as u64)
                .sum();
            let new_chunks = chunks.iter().filter(|c| !known.contains(&c.hash)).count();
            // Measured over 800 random insertions (4 bases): new bytes p50 ≈ 2.8 MiB, p90 ≈ 4.5 MiB,
            // p99 ≈ 7.2 MiB, max ≈ 11.1 MiB — normalized chunking can take a few chunks to resync.
            // Bound: the AC3 budget, 5% of a 256 MiB file (12.8 MiB).
            let budget = 256 * 1024 * 1024 / 20;
            let unchanged = 1.0 - new_bytes as f64 / modified.len() as f64;
            prop_assert!(
                new_bytes < budget,
                "{new_bytes} new bytes in {new_chunks} chunks (unchanged ratio {unchanged})"
            );
            prop_assert!(unchanged >= 0.8, "unchanged ratio {unchanged}");
        }
    }
}
