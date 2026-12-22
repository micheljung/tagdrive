//! Personal access tokens: `tdp_` + 256-bit random (base64url), SHA-256 at rest.

use super::{random_b64, sha256};

pub const PAT_PREFIX: &str = "tdp_";
/// Length of the base64url body of a PAT (32 bytes).
const BODY_LEN: usize = 43;
/// Characters of the secret kept as a display prefix (`tdp_` + 6).
const DISPLAY_PREFIX_LEN: usize = PAT_PREFIX.len() + 6;
/// Minimum interval between `last_used_at` writes for one token.
pub const LAST_USED_INTERVAL_MS: i64 = 60_000;

/// A freshly generated token: the secret (returned to the user once), its hash and display prefix.
pub struct NewPat {
    pub secret: String,
    pub hash: Vec<u8>,
    pub prefix: String,
}

pub fn generate() -> NewPat {
    let secret = format!("{PAT_PREFIX}{}", random_b64(32));
    NewPat {
        hash: sha256(secret.as_bytes()),
        prefix: secret[..DISPLAY_PREFIX_LEN].to_owned(),
        secret,
    }
}

/// Hash of a syntactically valid PAT, `None` for anything else (no DB lookup for garbage).
pub fn hash_if_well_formed(token: &str) -> Option<Vec<u8>> {
    let body = token.strip_prefix(PAT_PREFIX)?;
    (body.len() == BODY_LEN
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| sha256(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_well_formed() {
        let t = generate();
        assert!(t.secret.starts_with("tdp_"));
        assert_eq!(t.secret.len(), 4 + 43);
        assert_eq!(t.prefix.len(), 10);
        assert!(t.secret.starts_with(&t.prefix));
        assert_eq!(hash_if_well_formed(&t.secret), Some(t.hash));
        assert_eq!(hash_if_well_formed("tdp_short"), None);
        assert_eq!(hash_if_well_formed(&t.secret.replace("tdp_", "xxx_")), None);
        assert_eq!(hash_if_well_formed(&format!("{}!", &t.secret[..46])), None);
    }
}
