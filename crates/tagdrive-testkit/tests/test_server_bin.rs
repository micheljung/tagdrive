//! Makes `cargo test` build the `tagdrive-test-server` binary (used by the server's integration tests).

#[test]
fn test_server_binary_is_built() {
    let path = std::path::Path::new(env!("CARGO_BIN_EXE_tagdrive-test-server"));
    assert!(path.is_file(), "{} missing", path.display());
}
