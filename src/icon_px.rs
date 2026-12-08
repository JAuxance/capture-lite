//! Icône de l'app (longue-vue turquoise sur carré bleu nuit arrondi, dessin de
//! `docs/logos/simple/logo-3.svg`), dessinée en pur Rust.
//! Partagée par l'app, son build.rs (icône du .exe) et l'installeur.

/// Fond (bleu nuit) et longue-vue (turquoise).
const NAVY: [u8; 3] = [0x0A, 0x14, 0x28];
const TEAL: [u8; 3] = [0x0A, 0xC8, 0xB9];

/// Les trois tubes de la longue-vue, dans le repère 256×256 du SVG avant
/// rotation : `(x0, x1, haut à x0, haut à x1, bas à x1, bas à x0)`.
const TUBES: [(f32, f32, f32, f32, f32, f32); 3] = [
    (28.0, 70.0, 111.0, 108.0, 148.0, 145.0),
    (86.0, 138.0, 102.0, 98.0, 158.0, 154.0),
    (154.0, 218.0, 92.0, 86.0, 170.0, 164.0),
];

/// Vrai si le point (repère 256×256) tombe sur la longue-vue :
/// `translate(-3 7) rotate(-36 128 128)` du SVG, appliqué à l'envers.
fn on_telescope(x: f32, y: f32) -> bool {
    let (sin, cos) = 36f32.to_radians().sin_cos();
    let (dx, dy) = (x + 3.0 - 128.0, y - 7.0 - 128.0);
    let lx = 128.0 + dx * cos - dy * sin;
    let ly = 128.0 + dx * sin + dy * cos;
    TUBES.iter().any(|&(x0, x1, t0, t1, b1, b0)| {
        if lx < x0 || lx > x1 {
            return false;
        }
        let f = (lx - x0) / (x1 - x0);
        ly >= t0 + (t1 - t0) * f && ly <= b0 + (b1 - b0) * f
    })
}

/// Vrai si le point (repère 256×256) est dans le carré arrondi du fond
/// (rayon ≈ 22 % du côté, petite marge pour l'anticrénelage du bord).
fn in_background(x: f32, y: f32) -> bool {
    const M: f32 = 3.0;
    const R: f32 = 54.0;
    let cx = x.clamp(M + R, 256.0 - M - R);
    let cy = y.clamp(M + R, 256.0 - M - R);
    (M..=256.0 - M).contains(&x) && (M..=256.0 - M).contains(&y) && (x - cx).hypot(y - cy) <= R
}

/// Pixels RGBA (non prémultipliés) d'une icône `n`×`n`, anticrénelée (4×4 sous-échantillons).
#[allow(dead_code)]
pub fn icon_rgba(n: usize) -> Vec<u8> {
    const SS: usize = 4;
    let mut out = vec![0u8; n * n * 4];
    let scale = 256.0 / n as f32;
    for y in 0..n {
        for x in 0..n {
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
            if cov == 0.0 {
                continue;
            }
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

/// Fichier .ico (entrées BMP 32 bits) avec plusieurs tailles.
#[allow(dead_code)]
pub fn ico_bytes(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&n| {
            let px = icon_rgba(n);
            let mask_row = (n.div_ceil(32)) * 4;
            let mut b = Vec::new();
            // BITMAPINFOHEADER (hauteur doublée : image + masque)
            for v in [40u32, n as u32, (n * 2) as u32] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&32u16.to_le_bytes());
            for _ in 0..6 {
                b.extend_from_slice(&0u32.to_le_bytes());
            }
            for y in (0..n).rev() {
                for x in 0..n {
                    let i = (y * n + x) * 4;
                    b.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
                }
            }
            b.resize(b.len() + mask_row * n, 0);
            b
        })
        .collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&n, img) in sizes.iter().zip(&images) {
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

/// Compile un .rc contenant l'icône avec rc.exe (Windows SDK) et le fait lier
/// à l'exécutable. Sans SDK, le .exe garde l'icône par défaut.
#[allow(dead_code)]
pub fn embed_icon(out_dir: &std::path::Path, extra_rc: &str) {
    let ico = out_dir.join("app.ico");
    std::fs::write(&ico, ico_bytes(&[16, 20, 24, 32, 40, 48, 64, 128, 256])).unwrap();
    let rc = out_dir.join("app.rc");
    let ico_path = ico.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(&rc, format!("1 ICON \"{ico_path}\"\n{extra_rc}")).unwrap();
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe introuvable : pas d'icône dans le .exe");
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
        println!("cargo:warning=rc.exe a échoué : pas d'icône dans le .exe");
    }
}

#[allow(dead_code)]
fn find_rc() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<_> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).collect();
    versions.sort();
    versions.into_iter().rev().map(|v| v.join("x64").join("rc.exe")).find(|p| p.exists())
}
