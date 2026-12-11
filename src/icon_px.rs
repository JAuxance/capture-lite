//! App icon: the Lookout mark (a disc with a ring cut out, crossed by a wave)
//! in off-white on a night rounded tile. Rendered in pure Rust from the brand
//! SVG `lookout-app-icon-dark.svg` (512×512 frame).
//! Shared by the app, its build.rs (icon of the .exe) and the installer, so
//! no image file or image crate is needed at build time.

/// Tile (night), as RGB.
const NIGHT: [u8; 3] = [0x0E, 0x0E, 0x10];
/// Mark (off-white).
const MARK: [u8; 3] = [0xF5, 0xF5, 0xF3];

/// Corner radius of the tile (512×512 frame).
const TILE_R: f32 = 114.0;

/// The wave: two cubic Béziers, in mark coordinates (512×512 frame).
const WAVE: [[(f32, f32); 4]; 2] = [
    [(-20.0, 326.0), (85.0, 284.0), (172.0, 284.0), (256.0, 312.0)],
    [(256.0, 312.0), (340.0, 340.0), (420.0, 338.0), (532.0, 298.0)],
];

/// The wave flattened into a polyline, ordered by x (the curve is monotonic in x).
fn wave_points() -> Vec<(f32, f32)> {
    const STEPS: usize = 48;
    let mut pts = vec![WAVE[0][0]];
    for c in WAVE {
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let x = (0..4).map(|k| w[k] * c[k].0).sum();
            let y = (0..4).map(|k| w[k] * c[k].1).sum();
            pts.push((x, y));
        }
    }
    pts
}

/// Whether a point of the mark (mark coordinates) is painted. `cut` is the
/// width of the ring and wave cut-outs.
fn mark_at(x: f32, y: f32, cut: f32, wave: &[(f32, f32)]) -> bool {
    if (x - 256.0).hypot(y - 256.0) > 236.0 {
        return false;
    }
    let (mut dist, mut wave_y) = (f32::MAX, 0.0);
    for s in wave.windows(2) {
        let ((ax, ay), (bx, by)) = (s[0], s[1]);
        if x >= ax && x <= bx {
            wave_y = ay + (by - ay) * (x - ax) / (bx - ax);
        }
        // Only segments close in x can be within the cut.
        if bx < x - cut || ax > x + cut {
            continue;
        }
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        dist = dist.min((x - ax - t * dx).hypot(y - ay - t * dy));
    }
    if dist <= cut / 2.0 {
        return false;
    }
    // Below the wave the ring is not cut.
    let in_ring = ((x - 256.0).hypot(y - 242.0) - 102.0).abs() <= cut / 2.0;
    y > wave_y || !in_ring
}

/// Distance to the edge of the rounded tile, negative inside (512×512 frame).
fn tile_sd(x: f32, y: f32) -> f32 {
    let q = |v: f32| (v - 256.0).abs() - (256.0 - TILE_R);
    let (qx, qy) = (q(x), q(y));
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - TILE_R
}

/// RGBA pixels (not premultiplied) of an `n`×`n` icon, anti-aliased (4×4 subsamples).
#[allow(dead_code)]
pub fn icon_rgba(n: usize) -> Vec<u8> {
    /// Subsamples per pixel along each axis.
    const SS: usize = 4;
    let wave = wave_points();
    // Small sizes get wider cut-outs so the shape survives the taskbar.
    let cut = if n <= 20 { 48.0 } else if n <= 32 { 40.0 } else { 34.0 };
    let mut out = vec![0u8; n * n * 4];
    let scale = 512.0 / n as f32;
    for y in 0..n {
        for x in 0..n {
            // Sum of the colours of the subsamples inside the tile, and their count.
            let (mut cov, mut sum) = (0.0f32, [0.0f32; 3]);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if tile_sd(px, py) > 0.0 {
                        continue;
                    }
                    cov += 1.0;
                    // The mark sits at translate(82 82) scale(0.68) on the tile.
                    let c = if mark_at((px - 82.0) / 0.68, (py - 82.0) / 0.68, cut, &wave) { MARK } else { NIGHT };
                    for k in 0..3 {
                        sum[k] += c[k] as f32;
                    }
                }
            }
            // Fully outside the tile: leave the pixel transparent.
            if cov == 0.0 {
                continue;
            }
            // The colour is averaged over the covered subsamples only and the
            // coverage goes into alpha: no dark fringe on the edge.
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
