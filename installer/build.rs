//! Compresse l'app + FFmpeg dans l'installeur et lui donne l'icône de l'app.
#[path = "../src/icon_px.rs"]
mod icon_px;

use flate2::{write::DeflateEncoder, Compression};
use std::io::Write;
use std::path::PathBuf;

const FILES: [&str; 3] = ["CaptureLite.exe", "ffmpeg.exe", "LICENCES.txt"];

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../src/icon_px.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    for f in FILES {
        let src = root.join("payload").join(f);
        println!("cargo:rerun-if-changed={}", src.display());
        let data = std::fs::read(&src).unwrap_or_else(|e| panic!("payload manquant {} : {e}", src.display()));
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&data).unwrap();
        let z = enc.finish().unwrap();
        std::fs::write(out.join(format!("{f}.z")), z).unwrap();
        std::fs::write(out.join(format!("{f}.len")), (data.len() as u64).to_le_bytes()).unwrap();
    }
    // Chemin du manifeste échappé pour le fichier .rc (\ doublés).
    let manifest = root.join("app.manifest").to_string_lossy().replace('\\', "\\\\");
    icon_px::embed_icon(&out, &format!("1 24 \"{manifest}\"\n"));
}
