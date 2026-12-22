//! IdP signing keys (JWKS) with a refresh on unknown `kid`, rate-limited to once per `auth.jwks_refresh_min_secs`.

use std::sync::RwLock;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey};
use serde_json::Value;

use super::http::HttpClient;

/// id_token signature algorithms accepted (never `none`, never HMAC).
pub const ALLOWED_ALGS: [Algorithm; 3] = [Algorithm::RS256, Algorithm::ES256, Algorithm::EdDSA];

#[derive(Clone)]
struct Key {
    kid: Option<String>,
    jwk: Jwk,
    decoding: DecodingKey,
}

/// Cached JWKS of one issuer.
pub struct Jwks {
    uri: String,
    min_refresh: Duration,
    keys: RwLock<Vec<Key>>,
    /// Time of the last refresh triggered by an unknown `kid` (the initial load does not count). The async mutex
    /// also serializes concurrent refreshes.
    last_refresh: tokio::sync::Mutex<Option<Instant>>,
}

impl Jwks {
    pub fn new(uri: String, min_refresh: Duration) -> Self {
        Self {
            uri,
            min_refresh,
            keys: RwLock::new(Vec::new()),
            last_refresh: tokio::sync::Mutex::new(None),
        }
    }

    /// Fetches the key set and replaces the cache.
    pub async fn load(&self, http: &HttpClient) -> anyhow::Result<()> {
        let doc = http
            .get_json(&self.uri, None)
            .await
            .and_then(super::http::JsonResponse::success)
            .context("fetch JWKS")?;
        let keys = parse_keys(&doc);
        if keys.is_empty() {
            tracing::warn!("JWKS contains no usable signing keys");
        }
        *self.keys.write().expect("jwks lock") = keys;
        Ok(())
    }

    fn candidates(&self, kid: Option<&str>, alg: Algorithm) -> Vec<DecodingKey> {
        self.keys
            .read()
            .expect("jwks lock")
            .iter()
            .filter(|k| match kid {
                Some(kid) => k.kid.as_deref() == Some(kid),
                None => true,
            })
            .filter(|k| key_matches_alg(&k.jwk, alg))
            .map(|k| k.decoding.clone())
            .collect()
    }

    /// Keys that may verify a token with header `kid`/`alg`. On a miss the JWKS is re-fetched once, unless the last
    /// such refresh happened less than `min_refresh` ago.
    pub async fn keys_for(
        &self,
        http: &HttpClient,
        kid: Option<&str>,
        alg: Algorithm,
    ) -> Vec<DecodingKey> {
        let found = self.candidates(kid, alg);
        if !found.is_empty() {
            return found;
        }
        let mut last = self.last_refresh.lock().await;
        // Another task may have refreshed while we waited.
        let found = self.candidates(kid, alg);
        if !found.is_empty() {
            return found;
        }
        if last.is_some_and(|t| t.elapsed() < self.min_refresh) {
            tracing::debug!("unknown JWKS kid; refresh rate-limited");
            return Vec::new();
        }
        *last = Some(Instant::now());
        if let Err(e) = self.load(http).await {
            tracing::warn!(error = format!("{e:#}"), "JWKS refresh failed");
        }
        self.candidates(kid, alg)
    }
}

/// Parses each key individually so that one unsupported entry (e.g. an encryption key with an unknown `alg`) does
/// not invalidate the whole set. Skips encryption and symmetric keys.
fn parse_keys(doc: &Value) -> Vec<Key> {
    let Some(arr) = doc.get("keys").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| serde_json::from_value::<Jwk>(v.clone()).ok())
        .filter(|jwk| {
            !matches!(
                jwk.common.public_key_use,
                Some(PublicKeyUse::Encryption | PublicKeyUse::Other(_))
            )
        })
        .filter(|jwk| {
            matches!(
                jwk.algorithm,
                AlgorithmParameters::RSA(_)
                    | AlgorithmParameters::EllipticCurve(_)
                    | AlgorithmParameters::OctetKeyPair(_)
            )
        })
        .filter_map(|jwk| {
            let decoding = DecodingKey::from_jwk(&jwk).ok()?;
            Some(Key {
                kid: jwk.common.key_id.clone(),
                jwk,
                decoding,
            })
        })
        .collect()
}

/// Key type (and the JWK's own `alg`, if present) must fit the token's `alg`.
fn key_matches_alg(jwk: &Jwk, alg: Algorithm) -> bool {
    if let Some(ka) = jwk.common.key_algorithm {
        if ka.to_string() != format!("{alg:?}") {
            return false;
        }
    }
    match (alg, &jwk.algorithm) {
        (Algorithm::RS256, AlgorithmParameters::RSA(_)) => true,
        (Algorithm::ES256, AlgorithmParameters::EllipticCurve(p)) => p.curve == EllipticCurve::P256,
        (Algorithm::EdDSA, AlgorithmParameters::OctetKeyPair(p)) => {
            p.curve == EllipticCurve::Ed25519
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skips_unusable_keys_and_matches_alg() {
        let rsa = json!({"kty":"RSA","use":"sig","alg":"RS256","kid":"k1",
            "n":"sXchDaQebHnPiGvyDOAT4saGEUetSyo9MKLOoWFsueri23bOdgWp4Dy1WlUzewbgBHod5pcM9H95GQRV3JDXboIRROSBigeC5yjU1hGzHHyXss8UDprecbAYxknTcQkhslANGRUZmdTOQ5qTRsLAt6BTYuyvVRdhS8exSZEy_c4gs_7svlJJQ4H9_NxsiIoLwAEk7-Q3UXERGYw_75IDrGA84-lA_-Ct4eTlXHBIY2EaV7t7LjJaynVJCpkv4LKjTTAumiGUIuQhrNhZLuF_RJLqHpM2kgWFLU7-VTdL1VbC2tejvcI2BlMkEpk1BzBZI0KQB0GaDWFLN-aEAw3vRw",
            "e":"AQAB"});
        let enc =
            json!({"kty":"RSA","use":"enc","alg":"RSA-OAEP-256","kid":"e1","n":"AQAB","e":"AQAB"});
        let hmac = json!({"kty":"oct","k":"c2VjcmV0","kid":"h1"});
        let junk = json!({"kty":"weird"});
        let keys = parse_keys(&json!({"keys":[rsa, enc, hmac, junk]}));
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].kid.as_deref(), Some("k1"));
        assert!(key_matches_alg(&keys[0].jwk, Algorithm::RS256));
        assert!(!key_matches_alg(&keys[0].jwk, Algorithm::ES256));
        assert!(!key_matches_alg(&keys[0].jwk, Algorithm::HS256));
    }
}
