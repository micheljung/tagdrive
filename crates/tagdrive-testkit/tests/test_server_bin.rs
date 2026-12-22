//! Makes `cargo test` build the `tagdrive-test-server` binary (used by the server's integration tests).

#[test]
fn test_server_binary_is_built() {
    let path = std::path::Path::new(env!("CARGO_BIN_EXE_tagdrive-test-server"));
    assert!(path.is_file(), "{} missing", path.display());
}

#[test]
fn test_server_refuses_non_loopback_bind() {
    let data = tagdrive_testkit::temp_dir();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tagdrive-test-server"))
        .env("TAGDRIVE_SERVER__BIND", "0.0.0.0:0")
        .env("TAGDRIVE_SERVER__PUBLIC_URL", "http://localhost:1")
        .env("TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP", "true")
        .env("TAGDRIVE_STORAGE__DATA_DIR", data.path())
        .env("TAGDRIVE_OIDC__ISSUER", "http://127.0.0.1:1/realm")
        .env("TAGDRIVE_OIDC__CLIENT_ID", "c")
        .env("TAGDRIVE_OIDC__CLIENT_SECRET", "s")
        .env_remove("TAGDRIVE_TEST_SERVER_ALLOW_ANY")
        .output()
        .expect("run tagdrive-test-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("refusing to bind 0.0.0.0:0"), "{stderr}");
}
