//! `config/tagdrive.example.toml` parses, validates for `serve`, documents every configuration key and states the
//! real defaults.

use std::collections::BTreeSet;
use std::path::PathBuf;

use tagdrive_server::config::{Config, Secret};

fn repo_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

#[test]
fn example_config_parses_and_validates() {
    let c = Config::load(Some(&repo_file("config/tagdrive.example.toml"))).expect("example loads");
    c.validate_for_serve().expect("example validates");
    assert_eq!(c.oidc.client_secret.expose(), "change-me");

    // Apart from the REQUIRED placeholders every value equals the built-in default.
    let mut expected = Config::default();
    expected.server.public_url = Some("https://drive.example.org".parse().unwrap());
    expected.oidc.issuer = Some("https://idp.example.org/realms/tagdrive".parse().unwrap());
    expected.oidc.client_id = "tagdrive".into();
    expected.oidc.client_secret = Secret::new("change-me");
    assert_eq!(format!("{c:#?}"), format!("{expected:#?}"));
}

/// `(section, key)` pairs of every field of the section structs in `src/config.rs`.
fn config_keys() -> BTreeSet<(String, String)> {
    let src = std::fs::read_to_string(repo_file("crates/tagdrive-server/src/config.rs")).unwrap();
    let fields = |ty: &str| -> Vec<(String, String)> {
        let start = src
            .find(&format!("pub struct {ty} {{"))
            .unwrap_or_else(|| panic!("struct {ty} in config.rs"));
        let body = &src[start..];
        let body = &body[..body.find("\n}").unwrap()];
        body.lines()
            .filter_map(|l| {
                let (name, ty) = l.trim().strip_prefix("pub ")?.split_once(':')?;
                Some((
                    name.trim().to_owned(),
                    ty.trim().trim_end_matches(',').to_owned(),
                ))
            })
            .collect()
    };
    let mut keys = BTreeSet::new();
    for (section, ty) in fields("Config") {
        for (key, _) in fields(&ty) {
            keys.insert((section.clone(), key));
        }
    }
    assert!(keys.len() > 40, "parsed too few keys: {keys:?}");
    keys
}

#[test]
fn example_config_documents_every_key() {
    let text = std::fs::read_to_string(repo_file("config/tagdrive.example.toml")).unwrap();
    let mut documented = BTreeSet::new();
    let mut section = String::new();
    for line in text.lines() {
        let l = line.trim();
        if let Some(s) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = s.to_owned();
            continue;
        }
        // `key = value` or a commented-out optional `# key = value`.
        let l = l.strip_prefix("# ").unwrap_or(l);
        if let Some((key, _)) = l.split_once(" = ") {
            if key.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                documented.insert((section.clone(), key.to_owned()));
            }
        }
    }
    let missing: Vec<_> = config_keys().difference(&documented).cloned().collect();
    assert!(
        missing.is_empty(),
        "keys missing in config/tagdrive.example.toml: {missing:?}"
    );
}
