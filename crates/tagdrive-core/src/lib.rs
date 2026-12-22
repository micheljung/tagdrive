//! `tagdrive-core` — runtime-free building blocks shared by server and clients:
//! BLAKE3 block hashes, FastCDC chunking, manifests, file-name rules, typed ids and clocks.

pub mod api;
pub mod chunk;
pub mod clock;
pub mod error;
pub mod hash;
pub mod ids;
pub mod manifest;
pub mod name;

pub use chunk::{Chunk, ChunkInfo, StreamChunker};
pub use clock::{Clock, MockClock, SystemClock};
pub use error::{Error, NameError};
pub use hash::{BlockHash, Hasher};
pub use ids::{LabelId, NodeId, RevisionId, UploadId, UserId};
pub use manifest::{BlockRange, Manifest, ManifestEntry};
