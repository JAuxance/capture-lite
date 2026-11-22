#[path = "src/icon_px.rs"]
mod icon_px;

fn main() {
    println!("cargo:rerun-if-changed=src/icon_px.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    icon_px::embed_icon(&out, "");
}
