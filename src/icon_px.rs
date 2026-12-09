//! App icon ("Night": the O of the Lookout wordmark, a white lens ring with a
//! violet pupil, on a rounded violet-night square), rendered in pure Rust.
//! Shared by the app, its build.rs (icon of the .exe) and the installer, so
//! no image file or image crate is needed at build time.

/// Background (violet night), as RGB.
const NIGHT: [u8; 3] = [0x11, 0x0E, 0x18];
/// Hairline around the square, so the icon holds on a dark taskbar.
const EDGE: [u8; 3] = [0x3A, 0x33, 0x47];
/// Lens ring (off-white).
const RING: [u8; 3] = [0xF4, 0xF1, 0xFA];
/// Pupil (violet accent).
const PUPIL: [u8; 3] = [0xA7, 0x8B, 0xFF];

/// Margin between the square and the edge of the image (256×256 frame).
const M: f32 = 3.0;
/// Corner radius of the square (≈ 22 % of the side).
const R: f32 = 54.0;

/// Distance from the point to the outline of the rounded square, negative
/// inside (256×256 frame).
fn square_sd(x: f32, y: f32) -> f32 {
    let h = 128.0 - M - R;
    let (dx, dy) = ((x - 128.0).abs() - h, (y - 128.0).abs() - h);
    let outside = dx.max(0.0).hypot(dy.max(0.0));
    outside + dx.max(dy).min(0.0) - R
}

/// Colour of one subsample inside the square. Small sizes get a thicker ring
/// and a larger pupil so the shape survives the taskbar.
fn color_at(x: f32, y: f32, n: usize) -> [u8; 3] {
    let small = n <= 20;
    // Hairline only where it is at least about a pixel wide.
    let edge_w = 256.0 / n as f32;
    if n >= 32 && square_sd(x, y) > -edge_w {
        return EDGE;
    }
    let d = (x - 128.0).hypot(y - 128.0);
    let (ring_r, ring_w, pupil_r) = if small { (68.0, 36.0, 30.0) } else { (68.0, 28.0, 26.0) };
    if d <= pupil_r {
        PUPIL
    } else if (d - ring_r).abs() <= ring_w / 2.0 {
        RING
    } else {
        NIGHT
    }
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
            // Sum of the colours of the subsamples inside the square, and their count.
            let (mut cov, mut sum) = (0.0f32, [0.0f32; 3]);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if square_sd(px, py) <= 0.0 {
                        cov += 1.0;
                        let c = color_at(px, py, n);
                        for k in 0..3 {
                            sum[k] += c[k] as f32;
                        }
                    }
                }
            }
            // Fully outside the rounded square: leave the pixel transparent.
            if cov == 0.0 {
                continue;
            }
            // The colour is averaged over the covered subsamples only and the
            // coverage goes into alpha: no dark fringe on the rounded corners.
            let i = (y * n + x) * 4;
            for k in 0..3 {
                out[i + k] = (sum[k] / cov).round() as u8;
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
