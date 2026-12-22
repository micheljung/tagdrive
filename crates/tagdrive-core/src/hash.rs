//! BLAKE3-256 block identifiers.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Error;

/// BLAKE3-256 hash of a block's content; the block's identity.
///
/// Displays, parses and serializes as 64 lowercase hex characters (parsing also accepts uppercase).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockHash([u8; 32]);

impl BlockHash {
    /// Hash `data` in one shot.
    pub fn of(data: &[u8]) -> Self {
        Self(*blake3::hash(data).as_bytes())
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex representation (64 characters).
    pub fn to_hex(&self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for BlockHash {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .pattern(Some("^[0-9a-f]{64}$"))
            .description(Some("BLAKE3-256 of the block content, lowercase hex"))
            .into()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for BlockHash {}

impl fmt::Display for BlockHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(blake3::Hash::from_bytes(self.0).to_hex().as_str())
    }
}

impl fmt::Debug for BlockHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlockHash({self})")
    }
}

impl FromStr for BlockHash {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        if s.len() != 64 {
            return Err(Error::InvalidHash);
        }
        blake3::Hash::from_hex(s)
            .map(|h| Self(*h.as_bytes()))
            .map_err(|_| Error::InvalidHash)
    }
}

impl Serialize for BlockHash {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BlockHash {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Incremental BLAKE3 hasher producing a [`BlockHash`].
#[derive(Default, Clone)]
pub struct Hasher(blake3::Hasher);

impl Hasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, data: &[u8]) -> &mut Self {
        self.0.update(data);
        self
    }

    pub fn finalize(&self) -> BlockHash {
        BlockHash(*self.0.finalize().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // BLAKE3("") from the reference test vectors.
    const EMPTY: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

    #[test]
    fn hex_roundtrip() {
        let h = BlockHash::of(b"");
        assert_eq!(h.to_string(), EMPTY);
        assert_eq!(h.to_hex(), EMPTY);
        assert_eq!(EMPTY.parse::<BlockHash>().unwrap(), h);
        assert_eq!(EMPTY.to_uppercase().parse::<BlockHash>().unwrap(), h);
    }

    #[test]
    fn rejects_bad_hex() {
        assert!("".parse::<BlockHash>().is_err());
        assert!(EMPTY[..63].parse::<BlockHash>().is_err());
        assert!(format!("{EMPTY}0").parse::<BlockHash>().is_err());
        assert!(EMPTY.replace('a', "g").parse::<BlockHash>().is_err());
    }

    #[test]
    fn serde_as_hex_string() {
        let h = BlockHash::of(b"");
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(json, format!("\"{EMPTY}\""));
        assert_eq!(serde_json::from_str::<BlockHash>(&json).unwrap(), h);
        assert!(serde_json::from_str::<BlockHash>("\"zz\"").is_err());
        assert!(serde_json::from_str::<BlockHash>("42").is_err());
    }

    #[test]
    fn incremental_matches_one_shot() {
        let mut hs = Hasher::new();
        hs.update(b"hello ").update(b"world");
        assert_eq!(hs.finalize(), BlockHash::of(b"hello world"));
    }
}
