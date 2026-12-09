//! Compresses the app + FFmpeg into the installer and gives it the app's icon.
//!
//! The payload files are expected in `installer/payload/` (put there by
//! `scripts/release.ps1`); each one is deflated into OUT_DIR, where
//! `src/main.rs` picks it up with `include_bytes!`.

// Same pixel drawing as the app, included by path rather than duplicated.
#[path = "../src/icon_px.rs"]
mod icon_px;

use flate2::{write::DeflateEncoder, Compression};
use std::io::Write;
use std::path::PathBuf;

/// Files embedded in the installer. The names are data: they are the names
/// of the installed files ("LICENCES.txt" is spelled as shipped).
const FILES: [&str; 3] = ["Lookout.exe", "ffmpeg.exe", "LICENCES.txt"];

/// Compresses the payload and embeds the icon and the manifest.
fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../src/icon_px.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    for f in FILES {
        let src = root.join("payload").join(f);
        println!("cargo:rerun-if-changed={}", src.display());
        let data = std::fs::read(&src).unwrap_or_else(|e| panic!("missing payload {}: {e}", src.display()));
        // Best compression: the build runs once per release, while every
        // user downloads the result.
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&data).unwrap();
        let z = enc.finish().unwrap();
        std::fs::write(out.join(format!("{f}.z")), z).unwrap();
        // The uncompressed size goes in a side file, so the installer can
        // allocate the buffer up front and check the result.
        std::fs::write(out.join(format!("{f}.len")), (data.len() as u64).to_le_bytes()).unwrap();
    }
    // Manifest path escaped for the .rc file (backslashes doubled).
    // "1 24" = resource ID 1 of type RT_MANIFEST.
    let manifest = root.join("app.manifest").to_string_lossy().replace('\\', "\\\\");
    icon_px::embed_icon(&out, &format!("1 24 \"{manifest}\"\n"));
}
