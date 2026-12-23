//! Build script: content-hashes every file in `static/` so templates can emit
//! versioned URLs like `/static/style.4912d2f3be85.css`. When a file's bytes
//! change, its hash — and therefore its URL — changes too, giving automatic
//! cache busting for Cloudflare ("Cache Everything") without any purge step.
//!
//! Emits constants named with underscores (valid in `env!` macro paths), e.g.:
//!   ASSET_STYLE_CSS -> "style.4912d2f3be85.css"
//!   ASSET_TREE_JS   -> "tree.21e4d72cb8f2.js"
use std::{fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=static");
    let dir = Path::new("static");
    let entries = match fs::read_dir(dir) {
        Ok(e) => e.collect::<Vec<_>>(),
        // Missing static/ only happens during the Docker dependency-cache stage,
        // where the stub binary never references the emitted constants.
        Err(_) => Vec::new(),
    };
    for entry in entries.into_iter().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let bytes = match fs::read(entry.path()) {
            Ok(b) => b,
            Err(e) => panic!("cannot read static/{name}: {e}"),
        };
        // First 12 hex chars of a fast digest; collision risk is irrelevant here.
        let hash = format!("{:x}", content_digest(&bytes));
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s, e),
            None => (name.as_ref(), ""),
        };
        let ident = |s: &str| s.to_ascii_uppercase().replace(['-', '.'], "_");
        if ext.is_empty() {
            println!("cargo:rustc-env=ASSET_{}={name}", ident(stem));
        } else {
            println!(
                "cargo:rustc-env=ASSET_{}_{}={stem}.{hash}.{ext}",
                ident(stem),
                ident(ext)
            );
        }
    }
}

/// Fast, deterministic, dependency-free digest used as a cache-busting
/// fingerprint (FNV-1a variant over two mixing constants).
fn content_digest(bytes: &[u8]) -> u64 {
    const P1: u64 = 0xcbf29ce484222325;
    const P2: u64 = 0x100000001b3;
    let mut h1 = P1;
    let mut h2 = P2 ^ 0x9e3779b97f4a7c15;
    for &b in bytes {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(P2);
        h2 = (h2 ^ b as u64).wrapping_mul(P1);
    }
    h1.rotate_left(21) ^ h2
}
