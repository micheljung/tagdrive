//! Embeds the web UI: copies `web/dist` (built by `npm run build`) to `$OUT_DIR/web`, which `src/spa.rs` embeds with
//! rust-embed. Node is never invoked here. Without `web/dist` a stub `index.html` is written so `cargo build`/`cargo
//! test` work without Node — unless `TAGDRIVE_REQUIRE_WEB=1` (release/CI packaging), which makes a missing build fatal.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const STUB: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>TagDrive</title></head>\n\
<body><h1>TagDrive</h1><p>The web UI was not built into this binary. Run <code>npm ci &amp;&amp; npm run build</code> \
in <code>web/</code> and rebuild the server.</p></body></html>\n";

fn main() {
    let manifest =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web = manifest.join("../../web");
    let dist = web.join("dist");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("web");
    println!("cargo:rerun-if-env-changed=TAGDRIVE_REQUIRE_WEB");
    let require = std::env::var("TAGDRIVE_REQUIRE_WEB").is_ok_and(|v| v == "1");

    if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        sync_dir(&dist, &out).expect("copy web/dist into OUT_DIR");
        println!("cargo:rustc-env=TAGDRIVE_WEB_STUB=0");
    } else {
        if require {
            panic!(
                "TAGDRIVE_REQUIRE_WEB=1 but {} is missing: run `npm ci && npm run build` in web/",
                dist.join("index.html").display()
            );
        }
        // Rerun once the UI gets built (creating web/dist changes web/'s contents).
        if web.is_dir() {
            println!("cargo:rerun-if-changed={}", web.display());
        }
        println!("cargo:warning=web/dist not found; embedding a stub index.html (set TAGDRIVE_REQUIRE_WEB=1 to fail instead)");
        if out.exists() {
            fs::remove_dir_all(&out).expect("clear OUT_DIR/web");
        }
        fs::create_dir_all(&out).expect("create OUT_DIR/web");
        write_if_changed(&out.join("index.html"), STUB.as_bytes()).expect("write stub index.html");
        println!("cargo:rustc-env=TAGDRIVE_WEB_STUB=1");
    }
}

/// Makes `dst` an exact copy of `src`, rewriting only files whose content changed (keeps rebuilds incremental).
fn sync_dir(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    let mut wanted = std::collections::HashSet::new();
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        wanted.insert(name.clone());
        let (from, to) = (entry.path(), dst.join(&name));
        if entry.file_type()?.is_dir() {
            if to.is_file() {
                fs::remove_file(&to)?;
            }
            sync_dir(&from, &to)?;
        } else {
            if to.is_dir() {
                fs::remove_dir_all(&to)?;
            }
            write_if_changed(&to, &fs::read(&from)?)?;
        }
    }
    for entry in fs::read_dir(dst)? {
        let entry = entry?;
        if !wanted.contains(&entry.file_name()) {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

fn write_if_changed(path: &Path, data: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|old| old == data) {
        return Ok(());
    }
    fs::write(path, data)
}
