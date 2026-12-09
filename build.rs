//! Build script of the app: generates the Windows icon from the shared pixel
//! drawing in `src/icon_px.rs` and embeds it in the executable.

// The drawing code is shared with the app itself (window and tray icons), so
// it is included by path rather than duplicated.
#[path = "src/icon_px.rs"]
mod icon_px;

/// Writes the .ico and its resource file into OUT_DIR and links them.
fn main() {
    println!("cargo:rerun-if-changed=src/icon_px.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    icon_px::embed_icon(&out, "");
}
