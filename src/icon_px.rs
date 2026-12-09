//! App icon (teal spyglass on a rounded midnight-blue square, drawn from
//! `docs/logos/simple/logo-3.svg`), rendered in pure Rust.
//! Shared by the app, its build.rs (icon of the .exe) and the installer, so
//! no image file or image crate is needed at build time.

/// Background color (midnight blue), as RGB.
const NAVY: [u8; 3] = [0x0A, 0x14, 0x28];
/// Spyglass color (teal), as RGB.
const TEAL: [u8; 3] = [0x0A, 0xC8, 0xB9];

/// The three tubes of the spyglass, in the 256×256 frame of the SVG before
/// rotation: `(x0, x1, top at x0, top at x1, bottom at x1, bottom at x0)`.
const TUBES: [(f32, f32, f32, f32, f32, f32); 3] = [
    (28.0, 70.0, 111.0, 108.0, 148.0, 145.0),
    (86.0, 138.0, 102.0, 98.0, 158.0, 154.0),
    (154.0, 218.0, 92.0, 86.0, 170.0, 164.0),
];

/// True if the point (256×256 frame) falls on the spyglass:
/// the SVG's `translate(-3 7) rotate(-36 128 128)`, applied in reverse.
fn on_telescope(x: f32, y: f32) -> bool {
    // Instead of rotating the shape, bring the point back into the shape's
    // own unrotated frame, where each tube is a simple trapezoid.
    let (sin, cos) = 36f32.to_radians().sin_cos();
    let (dx, dy) = (x + 3.0 - 128.0, y - 7.0 - 128.0);
    let lx = 128.0 + dx * cos - dy * sin;
    let ly = 128.0 + dx * sin + dy * cos;
    TUBES.iter().any(|&(x0, x1, t0, t1, b1, b0)| {
        if lx < x0 || lx > x1 {
            return false;
        }
        // Top and bottom edges are interpolated linearly along the tube.
        let f = (lx - x0) / (x1 - x0);
        ly >= t0 + (t1 - t0) * f && ly <= b0 + (b1 - b0) * f
    })
}

/// True if the point (256×256 frame) is inside the rounded background square
/// (radius ≈ 22 % of the side, small margin so the edge can be anti-aliased).
fn in_background(x: f32, y: f32) -> bool {
    /// Margin between the square and the edge of the image.
    const M: f32 = 3.0;
    /// Corner radius.
    const R: f32 = 54.0;
    // Distance to the nearest point of the inner square (inset by M + R):
    // within R of it means inside the rounded shape.
    let cx = x.clamp(M + R, 256.0 - M - R);
    let cy = y.clamp(M + R, 256.0 - M - R);
    (M..=256.0 - M).contains(&x) && (M..=256.0 - M).contains(&y) && (x - cx).hypot(y - cy) <= R
}

/// RGBA pixels (not premultiplied) of an `n`×`n` icon, anti-aliased (4×4 subsamples).
#[allow(dead_code)]
pub fn icon_rgba(n: usize) -> Vec<u8> {
    /// Subsamples per pixel along each axis.
    const SS: usize = 4;
    let mut out = vec![0u8; n * n * 4];
    let scale = 256.0 / n as f32;
    for y in 0..n {
        for x in 0..n {
            // cov: subsamples inside the background; fg: those on the spyglass.
            let (mut cov, mut fg) = (0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if in_background(px, py) {
                        cov += 1.0;
                        if on_telescope(px, py) {
                            fg += 1.0;
                        }
                    }
                }
            }
            // Fully outside the rounded square: leave the pixel transparent.
            if cov == 0.0 {
                continue;
            }
            // The color is mixed over the covered subsamples only and the
            // coverage goes into alpha: no dark fringe on the rounded corners.
            let w = fg / cov;
            let i = (y * n + x) * 4;
            for k in 0..3 {
                out[i + k] = (NAVY[k] as f32 * (1.0 - w) + TEAL[k] as f32 * w).round() as u8;
            }
            out[i + 3] = (cov / (SS * SS) as f32 * 255.0).round() as u8;
        }
    }
    out
}

/// .ico file (32-bit BMP entries) holding several sizes.
#[allow(dead_code)]
pub fn ico_bytes(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&n| {
            let px = icon_rgba(n);
            // Rows of the 1-bit AND mask are padded to 32 bits.
            let mask_row = (n.div_ceil(32)) * 4;
            let mut b = Vec::new();
            // BITMAPINFOHEADER (height doubled: image + mask)
            for v in [40u32, n as u32, (n * 2) as u32] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            // Planes (1), then bits per pixel (32).
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&32u16.to_le_bytes());
            // Compression, sizes, resolution, palette: all zero.
            for _ in 0..6 {
                b.extend_from_slice(&0u32.to_le_bytes());
            }
            // BMP rows are stored bottom-up, pixels as BGRA.
            for y in (0..n).rev() {
                for x in 0..n {
                    let i = (y * n + x) * 4;
                    b.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
                }
            }
            // All-zero AND mask: transparency comes from the alpha channel.
            b.resize(b.len() + mask_row * n, 0);
            b
        })
        .collect();
    let mut ico = Vec::new();
    // ICONDIR: reserved = 0, type = 1 (icon), then the image count.
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    // Image data starts after the header (6 bytes) and one 16-byte entry per image.
    let mut offset = 6 + 16 * sizes.len();
    for (&n, img) in sizes.iter().zip(&images) {
        // The size fields are one byte each: 0 stands for 256.
        let d = if n >= 256 { 0 } else { n as u8 };
        ico.extend_from_slice(&[d, d, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for img in images {
        ico.extend_from_slice(&img);
    }
    ico
}

/// Compiles a .rc holding the icon with rc.exe (Windows SDK) and has it linked
/// into the executable. Without the SDK, the .exe keeps the default icon.
/// `extra_rc` is appended to the resource script (the installer uses it for
/// its manifest).
#[allow(dead_code)]
pub fn embed_icon(out_dir: &std::path::Path, extra_rc: &str) {
    let ico = out_dir.join("app.ico");
    std::fs::write(&ico, ico_bytes(&[16, 20, 24, 32, 40, 48, 64, 128, 256])).unwrap();
    let rc = out_dir.join("app.rc");
    // Backslashes are escape characters inside .rc string literals.
    let ico_path = ico.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(&rc, format!("1 ICON \"{ico_path}\"\n{extra_rc}")).unwrap();
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found: no icon in the .exe");
        return;
    };
    let res = out_dir.join("app.res");
    let ok = std::process::Command::new(rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(&rc)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=rc.exe failed: no icon in the .exe");
    }
}

/// Finds rc.exe of the most recent installed Windows 10/11 SDK (x64), if any.
#[allow(dead_code)]
fn find_rc() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<_> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).collect();
    // Version folders sort lexically; the last one that has rc.exe wins.
    versions.sort();
    versions.into_iter().rev().map(|v| v.join("x64").join("rc.exe")).find(|p| p.exists())
}
