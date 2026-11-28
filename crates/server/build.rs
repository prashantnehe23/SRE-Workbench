//! Chooses the folder embedded as the UI: `ui/dist` when the UI has been built, otherwise a
//! one-page "UI not built" fallback, so a plain `cargo build` still works.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

const FALLBACK: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>SRE Workbench</title></head>\n<body><h1>SRE Workbench</h1><p>The UI has not been built. Run <code>npm run build</code> in <code>ui/</code>, then rebuild the server.</p></body></html>\n";

fn main() -> io::Result<()> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").map_err(io::Error::other)?);
    let out = PathBuf::from(env::var("OUT_DIR").map_err(io::Error::other)?);
    let dist = manifest.join("../../ui/dist");
    let chosen = if dist.join("index.html").is_file() {
        dist.canonicalize()?
    } else {
        let fallback = out.join("ui-fallback");
        fs::create_dir_all(&fallback)?;
        fs::write(fallback.join("index.html"), FALLBACK)?;
        fallback
    };
    println!("cargo:rustc-env=UI_DIST_DIR={}", chosen.display());
    println!("cargo:rerun-if-changed=../../ui/dist");
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
