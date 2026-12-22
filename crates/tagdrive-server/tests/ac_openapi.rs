//! AC21 (OpenAPI part): `docs/openapi.json` equals the document generated from the code and the one served at
//! `GET /api/v1/openapi.json`, and every route registered with the router is documented.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use common::TestServer;
use reqwest::StatusCode;
use serde_json::Value;

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn committed_path() -> PathBuf {
    manifest_dir().join("../../docs/openapi.json")
}

#[test]
fn ac21_openapi_up_to_date() {
    let generated = tagdrive_server::openapi::spec_json();
    let committed = std::fs::read_to_string(committed_path()).unwrap_or_default();
    assert!(
        committed == generated,
        "docs/openapi.json is out of date (or missing): run `cargo xtask openapi` and commit the result"
    );
}

/// Router files and the prefix their routes are mounted under.
const ROUTER_SOURCES: &[(&str, &str)] = &[
    ("src/api/mod.rs", "/api/v1"),
    ("src/app.rs", ""),
    ("src/auth/oidc.rs", ""),
];
/// Routes that are deliberately not part of the document: `/metrics` is served by the separate metrics listener.
const UNDOCUMENTED: &[&str] = &["/metrics"];
const METHODS: &[&str] = &["get", "head", "post", "put", "patch", "delete"];

/// `(path, method)` of every `.route("<path>", get(..).post(..))` call in `src`.
fn routes_in(src: &str, prefix: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(".route(") {
        rest = &rest[i + ".route(".len()..];
        // The argument list up to the matching `)`.
        let mut depth = 1;
        let mut end = rest.len();
        for (j, c) in rest.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = j;
                        break;
                    }
                }
                _ => {}
            }
        }
        let args = &rest[..end];
        let path = args
            .split('"')
            .nth(1)
            .unwrap_or_else(|| panic!("route without a string literal path: {args}"));
        if UNDOCUMENTED.contains(&path) {
            continue;
        }
        let after_path = &args[args.find(path).unwrap() + path.len() + 1..];
        let bytes = after_path.as_bytes();
        let mut k = 0;
        while k < bytes.len() {
            if bytes[k].is_ascii_alphabetic() || bytes[k] == b'_' {
                let start = k;
                while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_') {
                    k += 1;
                }
                let ident = &after_path[start..k];
                let preceded_by_path = start >= 2 && &after_path[start - 2..start] == "::";
                if bytes.get(k) == Some(&b'(') && !preceded_by_path && METHODS.contains(&ident) {
                    out.push((format!("{prefix}{path}"), ident.to_owned()));
                }
            } else {
                k += 1;
            }
        }
    }
    out
}

fn registered_routes() -> BTreeSet<(String, String)> {
    let mut routes = BTreeSet::new();
    for (file, prefix) in ROUTER_SOURCES {
        let src = std::fs::read_to_string(manifest_dir().join(file)).unwrap();
        routes.extend(routes_in(&src, prefix));
    }
    routes
}

fn documented_routes(spec: &Value) -> BTreeSet<(String, String)> {
    spec["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .keys()
                .filter(|m| METHODS.contains(&m.as_str()))
                .map(move |m| (path.clone(), m.clone()))
        })
        .collect()
}

fn generated() -> Value {
    serde_json::to_value(tagdrive_server::openapi::spec()).unwrap()
}

#[test]
fn openapi_documents_all_routes() {
    let registered = registered_routes();
    // Guards the source scan itself: a broken parser must not make the comparison vacuous.
    for probe in [
        ("/healthz", "get"),
        ("/auth/logout", "post"),
        ("/api/v1/openapi.json", "get"),
        ("/api/v1/uploads/{id}", "head"),
        ("/api/v1/nodes/{id}", "patch"),
        ("/api/v1/nodes/{id}/labels/{label_id}", "delete"),
    ] {
        assert!(
            registered.contains(&(probe.0.to_owned(), probe.1.to_owned())),
            "route scan missed {probe:?}: {registered:?}"
        );
    }
    let documented = documented_routes(&generated());
    let missing: Vec<_> = registered.difference(&documented).collect();
    assert!(
        missing.is_empty(),
        "routes without #[utoipa::path]: {missing:?}"
    );
    let stale: Vec<_> = documented.difference(&registered).collect();
    assert!(
        stale.is_empty(),
        "documented routes that are not registered: {stale:?}"
    );
}

/// Every `$ref` resolves and every operation has a unique `operationId`.
#[test]
fn openapi_is_well_formed() {
    let spec = generated();
    fn refs<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(r)) = m.get("$ref") {
                    out.push(r);
                }
                m.values().for_each(|v| refs(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| refs(v, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    refs(&spec, &mut all);
    assert!(!all.is_empty());
    for r in all {
        let pointer = r
            .strip_prefix('#')
            .unwrap_or_else(|| panic!("external ref {r}"));
        assert!(spec.pointer(pointer).is_some(), "dangling $ref {r}");
    }
    let mut ids = BTreeSet::new();
    for (path, method) in documented_routes(&spec) {
        let id = spec["paths"][&path][&method]["operationId"]
            .as_str()
            .unwrap_or_else(|| panic!("{method} {path} has no operationId"));
        assert!(ids.insert(id.to_owned()), "duplicate operationId {id}");
    }
    let schemes = spec["components"]["securitySchemes"].as_object().unwrap();
    for s in ["bearer", "session", "csrf"] {
        assert!(schemes.contains_key(s), "security scheme {s} missing");
    }
    assert_eq!(spec["info"]["title"], "TagDrive");
    assert_eq!(spec["info"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        spec["info"]["license"]["name"],
        "PolyForm-Noncommercial-1.0.0"
    );
}

#[tokio::test]
async fn served_openapi_equals_generated() {
    let srv = TestServer::start().await;
    // Public: no credentials.
    let r = reqwest::get(srv.url("/api/v1/openapi.json")).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let served: Value = r.json().await.unwrap();
    assert_eq!(
        served,
        generated(),
        "served /api/v1/openapi.json differs from the generated document"
    );
}
