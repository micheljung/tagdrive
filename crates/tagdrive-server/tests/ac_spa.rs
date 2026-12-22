//! AC22: the embedded SPA is served by the binary — `index.html` at `/` and at client-side deep links, hashed assets
//! with their content type and `immutable` caching, baseline security headers + CSP, and JSON 404s for unknown
//! `/api` / `/auth` paths.
//!
//! Works with both a real `web/dist` build and the build.rs stub (`cargo test` without Node): asset checks use
//! whatever `index.html` references.

mod common;

use common::TestServer;
use reqwest::header::{self, HeaderMap};
use reqwest::{Client, StatusCode};

fn client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn hdr<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_else(|| panic!("missing header {name}: {h:?}"))
}

fn assert_security_headers(h: &HeaderMap) {
    assert_eq!(hdr(h, "x-content-type-options"), "nosniff");
    assert_eq!(hdr(h, "x-frame-options"), "DENY");
    assert_eq!(hdr(h, "referrer-policy"), "no-referrer");
    let csp = hdr(h, "content-security-policy");
    for directive in [
        "default-src 'self'",
        "frame-ancestors 'none'",
        "object-src 'none'",
        "base-uri 'none'",
        "style-src 'self'",
        "img-src 'self' data: blob:",
    ] {
        assert!(csp.contains(directive), "CSP {csp:?} lacks {directive:?}");
    }
    assert!(
        !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"),
        "{csp}"
    );
}

/// `src="/assets/…"` / `href="/assets/…"` references in `index.html`.
fn asset_refs(html: &str) -> Vec<String> {
    html.split(['"', '\''])
        .filter(|s| s.starts_with("/assets/"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn ac22_spa_served_from_binary() {
    let srv = TestServer::start().await;
    let c = client();

    // `/` and deep links → the same index.html, revalidated on every load.
    let root = c.get(srv.url("/")).send().await.unwrap();
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(
        hdr(root.headers(), "content-type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(hdr(root.headers(), "cache-control"), "no-cache");
    assert_security_headers(root.headers());
    let etag = hdr(root.headers(), "etag").to_owned();
    let index = root.text().await.unwrap();
    assert!(index.contains("<title>TagDrive</title>"), "{index}");

    for path in [
        "/labels",
        "/trash",
        "/tokens",
        "/admin",
        "/folders/0190a1b2-0000-7000-8000-000000000000",
        "/labels?ids=a,b&mode=any",
    ] {
        let r = c.get(srv.url(path)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{path}");
        assert_eq!(
            hdr(r.headers(), "content-type"),
            "text/html; charset=utf-8",
            "{path}"
        );
        assert_eq!(hdr(r.headers(), "cache-control"), "no-cache", "{path}");
        assert_security_headers(r.headers());
        assert_eq!(r.text().await.unwrap(), index, "{path}");
    }

    // Conditional GET of index.html.
    let r = c
        .get(srv.url("/trash"))
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_MODIFIED);

    // HEAD works and has no body.
    let r = c.head(srv.url("/labels")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.bytes().await.unwrap().is_empty());

    // Hashed assets: correct content type, cached forever.
    let refs = asset_refs(&index);
    if tagdrive_server::spa::IS_STUB {
        assert!(refs.is_empty());
    } else {
        assert!(refs.iter().any(|r| r.ends_with(".js")), "{refs:?}");
        assert!(refs.iter().any(|r| r.ends_with(".css")), "{refs:?}");
    }
    for asset in &refs {
        let r = c.get(srv.url(asset)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{asset}");
        let want = if asset.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else if asset.ends_with(".css") {
            "text/css; charset=utf-8"
        } else {
            continue;
        };
        assert_eq!(hdr(r.headers(), "content-type"), want, "{asset}");
        assert_eq!(
            hdr(r.headers(), "cache-control"),
            "public, max-age=31536000, immutable",
            "{asset}"
        );
        assert_security_headers(r.headers());
        assert!(!r.bytes().await.unwrap().is_empty());
    }

    // A missing hashed asset is a plain 404, never index.html.
    let r = c
        .get(srv.url("/assets/missing-0000.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert!(!r.text().await.unwrap().contains("<html"));

    // Unknown API / auth paths stay JSON 404s.
    for path in [
        "/api/v1/definitely-not-a-route",
        "/api/v1/nodes/x/y/z",
        "/api/v2/me",
        "/api",
        "/auth/nope",
    ] {
        let r = c.get(srv.url(path)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(
            hdr(r.headers(), "content-type").starts_with("application/json"),
            "{path}"
        );
        assert_security_headers(r.headers());
        let body: serde_json::Value = r.json().await.unwrap();
        assert_eq!(body["error"], "not_found", "{path}");
    }

    // Non-GET on a client route is not served HTML.
    let r = c.post(srv.url("/labels")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);

    // API responses carry the baseline headers too.
    let r = c.get(srv.url("/api/v1/me")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_security_headers(r.headers());
}
