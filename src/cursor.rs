//! Custom in-game cursor overlay for League of Legends (100% external and
//! Vanguard-safe: no DLL injection, no game file modification).
//!
//! Renders either one of six anti-aliased built-in presets or a user-imported
//! `.png` / `.ico` / `.cur` image onto a tiny borderless Win32 layered window
//! (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`)
//! that tracks `GetCursorPos` while `League of Legends.exe` is in the
//! foreground (borderless windowed mode).
//!
//! The same [`render`] function also powers the gallery thumbnails and live
//! hotspot preview in `Assistant › Cursor`, so the preview is pixel-identical
//! to the in-game cursor.

use crate::recorder::Shared;
use crate::settings::{CursorStyle, Settings};
use image::imageops::FilterType;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Curated high-contrast color swatches offered for built-in cursors.
pub const SWATCHES: [([u8; 3], &str); 8] = [
    ([0x00, 0xE5, 0xFF], "Cyan"),
    ([0xFF, 0xFF, 0xFF], "White"),
    ([0x39, 0xFF, 0x7A], "Green"),
    ([0xFF, 0xD2, 0x3F], "Gold"),
    ([0xFF, 0x7A, 0x1A], "Orange"),
    ([0xFF, 0x3E, 0xA5], "Pink"),
    ([0xFF, 0x3B, 0x4E], "Red"),
    ([0xB3, 0x6B, 0xFF], "Purple"),
];

/// Rendered cursor bitmap (straight RGBA) with its click hotspot in pixels.
#[derive(Clone, Debug)]
pub struct CursorBitmap {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    /// Straight (non-premultiplied) RGBA bytes, length = `width * height * 4`.
    pub rgba: Vec<u8>,
}

/// Snapshot of cursor-relevant settings used to detect changes.
#[derive(Clone, PartialEq, Debug)]
pub struct CursorSpec {
    pub enabled: bool,
    pub style: CursorStyle,
    pub size: u32,
    pub color: [u8; 3],
    pub custom_path: String,
    pub hotspot: [f32; 2],
}

impl CursorSpec {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            enabled: s.cursor_enabled,
            style: s.cursor_style,
            size: s.cursor_size.clamp(20, 96),
            color: s.cursor_color,
            custom_path: s.cursor_custom_path.clone(),
            hotspot: [s.cursor_hotspot[0].clamp(0.0, 1.0), s.cursor_hotspot[1].clamp(0.0, 1.0)],
        }
    }
}

/// Deadline of a desktop preview requested from `Assistant › Cursor`.
static PREVIEW_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// Shows the cursor overlay on the desktop for 10 seconds so the user can test it.
pub fn preview() {
    if let Ok(mut p) = PREVIEW_UNTIL.lock() {
        *p = Some(Instant::now() + Duration::from_secs(10));
    }
}

/// Stops any active desktop preview immediately.
pub fn stop_preview() {
    if let Ok(mut p) = PREVIEW_UNTIL.lock() {
        *p = None;
    }
}

/// True while a desktop preview is active.
pub fn is_previewing() -> bool {
    PREVIEW_UNTIL.lock().ok().and_then(|p| *p).is_some_and(|t| Instant::now() < t)
}

/// Starts the background cursor overlay thread (no-op on non-Windows).
pub fn spawn(shared: Shared) {
    #[cfg(windows)]
    std::thread::spawn(move || win::run(shared));
    #[cfg(not(windows))]
    let _ = shared;
}

/// Extracts the normalized `(x, y)` hotspot from a Windows `.cur` file if valid.
pub fn parse_cur_hotspot(bytes: &[u8]) -> Option<[f32; 2]> {
    // ICONDIR: reserved(2)=0, type(2)=2 (CUR), count(2)>=1
    if bytes.len() < 22 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let kind = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]);
    if reserved != 0 || kind != 2 || count == 0 {
        return None;
    }
    // First ICONDIRENTRY starts at offset 6: w(1), h(1), colors(1), res(1), hx(2), hy(2).
    let w = if bytes[6] == 0 { 256.0 } else { bytes[6] as f32 };
    let h = if bytes[7] == 0 { 256.0 } else { bytes[7] as f32 };
    let hx = u16::from_le_bytes([bytes[10], bytes[11]]) as f32;
    let hy = u16::from_le_bytes([bytes[12], bytes[13]]) as f32;
    Some([(hx / w).clamp(0.0, 1.0), (hy / h).clamp(0.0, 1.0)])
}

/// Loads a user-imported `.png`, `.ico`, or `.cur` file and scales it to `size`.
pub fn load_custom_image(path: &Path, size: u32, hotspot: [f32; 2]) -> Option<CursorBitmap> {
    let mut bytes = std::fs::read(path).ok()?;
    let size = size.clamp(20, 96);
    // `.cur` shares the exact `.ico` binary structure with header type 2 instead of 1.
    let is_cur = bytes.len() >= 6
        && u16::from_le_bytes([bytes[0], bytes[1]]) == 0
        && u16::from_le_bytes([bytes[2], bytes[3]]) == 2;
    let img = if is_cur {
        bytes[2] = 1;
        bytes[3] = 0;
        image::load_from_memory_with_format(&bytes, image::ImageFormat::Ico).ok()?
    } else {
        image::load_from_memory(&bytes).ok()?
    };
    // Fit inside `size x size` preserving aspect ratio.
    let (iw, ih) = (img.width().max(1), img.height().max(1));
    let scale = (size as f32 / iw.max(ih) as f32).min(4.0);
    let tw = ((iw as f32 * scale).round() as u32).clamp(1, size);
    let th = ((ih as f32 * scale).round() as u32).clamp(1, size);
    let resized = img.resize_exact(tw, th, FilterType::Lanczos3).to_rgba8();
    let hx = ((hotspot[0].clamp(0.0, 1.0)) * (tw.saturating_sub(1)) as f32).round() as i32;
    let hy = ((hotspot[1].clamp(0.0, 1.0)) * (th.saturating_sub(1)) as f32).round() as i32;
    Some(CursorBitmap {
        width: tw,
        height: th,
        hotspot_x: hx,
        hotspot_y: hy,
        rgba: resized.into_raw(),
    })
}

/// Renders the requested cursor (built-in preset or custom file) into an RGBA bitmap.
pub fn render(spec: &CursorSpec) -> CursorBitmap {
    if spec.style == CursorStyle::Custom && !spec.custom_path.is_empty() {
        if let Some(bmp) = load_custom_image(Path::new(&spec.custom_path), spec.size, spec.hotspot) {
            return bmp;
        }
    }
    let style = if spec.style == CursorStyle::Custom { CursorStyle::Arrow } else { spec.style };
    render_preset(style, spec.size, spec.color)
}

/// Renders one of the 6 built-in presets with 4x supersampled anti-aliasing.
pub fn render_preset(style: CursorStyle, size: u32, color: [u8; 3]) -> CursorBitmap {
    let s = size.clamp(20, 96);
    let mut rgba = vec![0u8; (s * s * 4) as usize];
    let dark = [0x0A_u8, 0x0A, 0x0D];
    let hi = [
        color[0].saturating_add((255 - color[0]) / 2),
        color[1].saturating_add((255 - color[1]) / 2),
        color[2].saturating_add((255 - color[2]) / 2),
    ];
    // 4x4 supersampling offsets inside each pixel.
    const SUB: [f32; 4] = [0.125, 0.375, 0.625, 0.875];
    let inv = 1.0 / s as f32;
    for y in 0..s {
        for x in 0..s {
            let (mut r_acc, mut g_acc, mut b_acc, mut a_acc) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
            for &sy in &SUB {
                let ny = (y as f32 + sy) * inv;
                for &sx in &SUB {
                    let nx = (x as f32 + sx) * inv;
                    if let Some((col, a)) = sample_preset(style, nx, ny, color, hi, dark) {
                        r_acc += col[0] as f32 * a;
                        g_acc += col[1] as f32 * a;
                        b_acc += col[2] as f32 * a;
                        a_acc += a;
                    }
                }
            }
            let alpha = (a_acc / 16.0).clamp(0.0, 1.0);
            if alpha > 0.001 {
                let idx = ((y * s + x) * 4) as usize;
                rgba[idx] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    let (hx, hy) = match style {
        CursorStyle::Crosshair | CursorStyle::Dot | CursorStyle::Halo => ((s / 2) as i32, (s / 2) as i32),
        CursorStyle::Arrow | CursorStyle::Legacy | CursorStyle::Neon | CursorStyle::Custom => {
            ((0.06 * s as f32).round() as i32, (0.04 * s as f32).round() as i32)
        }
    };
    CursorBitmap { width: s, height: s, hotspot_x: hx, hotspot_y: hy, rgba }
}

/// Evaluates a built-in cursor preset at normalized coordinate `(x, y) in [0, 1]^2`.
fn sample_preset(style: CursorStyle, x: f32, y: f32, col: [u8; 3], hi: [u8; 3], dark: [u8; 3]) -> Option<([u8; 3], f32)> {
    match style {
        CursorStyle::Arrow => {
            // Sharp classic pointer polygon (tip at (0.06, 0.04)).
            const POLY: [(f32, f32); 7] = [
                (0.06, 0.04),
                (0.06, 0.86),
                (0.28, 0.66),
                (0.45, 0.94),
                (0.58, 0.88),
                (0.41, 0.60),
                (0.72, 0.58),
            ];
            let d = sd_polygon(x, y, &POLY);
            if d <= -0.028 {
                Some((col, 1.0))
            } else if d <= 0.022 {
                Some((dark, 1.0))
            } else {
                None
            }
        }
        CursorStyle::Legacy => {
            // Classic League-inspired wide angled gauntlet/blade pointer with inner highlight.
            const OUTER: [(f32, f32); 6] = [
                (0.06, 0.04),
                (0.18, 0.78),
                (0.38, 0.64),
                (0.62, 0.90),
                (0.78, 0.74),
                (0.54, 0.48),
            ];
            const WING: [(f32, f32); 3] = [(0.06, 0.04), (0.54, 0.48), (0.80, 0.34)];
            let d = sd_polygon(x, y, &OUTER).min(sd_polygon(x, y, &WING));
            if d <= -0.075 {
                Some((hi, 1.0))
            } else if d <= -0.025 {
                Some((col, 1.0))
            } else if d <= 0.024 {
                Some((dark, 1.0))
            } else {
                None
            }
        }
        CursorStyle::Neon => {
            // Sleek hollow chevron/delta pointer.
            const POLY: [(f32, f32); 4] = [(0.06, 0.04), (0.28, 0.88), (0.44, 0.50), (0.86, 0.34)];
            let d = sd_polygon(x, y, &POLY);
            if d <= -0.095 {
                // Hollow translucent interior so terrain stays visible.
                Some((col, 0.22))
            } else if d <= -0.022 {
                Some((col, 1.0))
            } else if d <= 0.022 {
                Some((dark, 1.0))
            } else {
                None
            }
        }
        CursorStyle::Crosshair => {
            let dx = (x - 0.5).abs();
            let dy = (y - 0.5).abs();
            let dist_c = (dx * dx + dy * dy).sqrt();
            // Center pinpoint dot.
            if dist_c <= 0.062 {
                return Some((col, 1.0));
            }
            if dist_c <= 0.095 {
                return Some((dark, 1.0));
            }
            // Four arms with center gap.
            let arm_h = (dx >= 0.16 && dx <= 0.44 && dy <= 0.042) || (dy >= 0.16 && dy <= 0.44 && dx <= 0.042);
            if arm_h {
                return Some((col, 1.0));
            }
            let arm_out = (dx >= 0.135 && dx <= 0.468 && dy <= 0.072) || (dy >= 0.135 && dy <= 0.468 && dx <= 0.072);
            if arm_out {
                return Some((dark, 1.0));
            }
            None
        }
        CursorStyle::Dot => {
            let r = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
            if r <= 0.22 {
                Some((col, 1.0))
            } else if r <= 0.30 {
                Some((dark, 1.0))
            } else {
                None
            }
        }
        CursorStyle::Halo => {
            let r = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
            // Center dot
            if r <= 0.075 {
                return Some((col, 1.0));
            }
            if r <= 0.11 {
                return Some((dark, 1.0));
            }
            // Outer ring
            let ring = (r - 0.36).abs();
            if ring <= 0.042 {
                Some((col, 1.0))
            } else if ring <= 0.072 {
                Some((dark, 1.0))
            } else {
                None
            }
        }
        CursorStyle::Custom => None,
    }
}

/// Signed distance to a closed 2D polygon (negative inside, positive outside).
fn sd_polygon(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    let n = pts.len();
    let mut d = f32::MAX;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (ax, ay) = pts[i];
        let (bx, by) = pts[j];
        // Distance to segment AB
        let (ex, ey) = (bx - ax, by - ay);
        let (wx, wy) = (px - ax, py - ay);
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-8 { ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0) } else { 0.0 };
        let (cx, cy) = (wx - ex * t, wy - ey * t);
        d = d.min(cx * cx + cy * cy);
        // Ray-cast parity test
        if ((ay > py) != (by > py)) && (px < (bx - ax) * (py - ay) / (by - ay) + ax) {
            inside = !inside;
        }
        j = i;
    }
    let dist = d.sqrt();
    if inside { -dist } else { dist }
}

#[cfg(windows)]
mod win {
    use super::{is_previewing, render, CursorBitmap, CursorSpec};
    use crate::recorder::Shared;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn create_window() -> Option<HWND> {
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class: Vec<u16> = "LookoutCursorOverlay\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            RegisterClassW(&wc);
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(
                ex,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                48,
                48,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() { None } else { Some(hwnd) }
        }
    }

    /// Uploads a straight-RGBA [`CursorBitmap`] to the layered window (premultiplied BGRA).
    fn upload_bitmap(hwnd: HWND, bmp: &CursorBitmap, pos: POINT) {
        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.width as i32,
                    biHeight: -(bmp.height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if !dib.is_null() && !bits.is_null() {
                let dst = std::slice::from_raw_parts_mut(bits as *mut u8, bmp.rgba.len());
                for (s, d) in bmp.rgba.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    let a = s[3] as u32;
                    d[0] = ((s[2] as u32 * a + 127) / 255) as u8; // B
                    d[1] = ((s[1] as u32 * a + 127) / 255) as u8; // G
                    d[2] = ((s[0] as u32 * a + 127) / 255) as u8; // R
                    d[3] = s[3]; // A
                }
                let old = SelectObject(mem_dc, dib as HGDIOBJ);
                let dst_pt = POINT { x: pos.x - bmp.hotspot_x, y: pos.y - bmp.hotspot_y };
                let src_pt = POINT { x: 0, y: 0 };
                let sz = SIZE { cx: bmp.width as i32, cy: bmp.height as i32 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                UpdateLayeredWindow(hwnd, screen_dc, &dst_pt, &sz, mem_dc, &src_pt, 0, &blend, ULW_ALPHA);
                SelectObject(mem_dc, old);
                DeleteObject(dib as HGDIOBJ);
            }
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
        }
    }

    /// True when `League of Legends.exe` owns the current foreground window.
    fn league_in_foreground(cached_pid: &mut Option<(Instant, Option<u32>)>) -> bool {
        let pid = match cached_pid {
            Some((at, p)) if at.elapsed() < Duration::from_secs(2) => *p,
            _ => {
                let p = crate::games::pid_of("league of legends.exe");
                *cached_pid = Some((Instant::now(), p));
                p
            }
        };
        let Some(pid) = pid else { return false };
        let mut fg = 0u32;
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return false;
            }
            GetWindowThreadProcessId(hwnd, &mut fg);
        }
        fg == pid
    }

    pub fn run(shared: Shared) {
        let Some(hwnd) = create_window() else { return };
        let mut last_spec: Option<CursorSpec> = None;
        let mut bmp: Option<CursorBitmap> = None;
        let mut visible = false;
        let mut last_pt = POINT { x: i32::MIN, y: i32::MIN };
        let mut last_topmost = Instant::now();
        let mut last_fg_check = Instant::now() - Duration::from_secs(1);
        let mut in_game_fg = false;
        let mut cached_pid: Option<(Instant, Option<u32>)> = None;
        let mut last_cfg_poll = Instant::now() - Duration::from_secs(1);
        let mut spec = {
            let r = shared.lock().unwrap();
            CursorSpec::from_settings(&r.settings)
        };

        loop {
            // Drain any pending messages so Windows never marks the window unresponsive.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
            }
            if last_cfg_poll.elapsed() >= Duration::from_millis(200) {
                last_cfg_poll = Instant::now();
                if let Ok(r) = shared.lock() {
                    spec = CursorSpec::from_settings(&r.settings);
                }
            }
            let preview = is_previewing();
            if !spec.enabled && !preview {
                if visible {
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                    visible = false;
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            if last_fg_check.elapsed() >= Duration::from_millis(120) {
                last_fg_check = Instant::now();
                in_game_fg = league_in_foreground(&mut cached_pid);
            }
            let should_show = preview || (spec.enabled && in_game_fg);
            if !should_show {
                if visible {
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                    visible = false;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let mut pt = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut pt) };
            let spec_changed = last_spec.as_ref() != Some(&spec);
            if spec_changed || bmp.is_none() {
                let rendered = render(&spec);
                upload_bitmap(hwnd, &rendered, pt);
                bmp = Some(rendered);
                last_spec = Some(spec.clone());
                last_pt = pt;
            }
            if !visible {
                unsafe {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
                }
                visible = true;
                last_topmost = Instant::now();
            }
            if let Some(b) = &bmp {
                let moved = pt.x != last_pt.x || pt.y != last_pt.y;
                let reassert = last_topmost.elapsed() >= Duration::from_millis(500);
                if moved || reassert {
                    unsafe {
                        SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            pt.x - b.hotspot_x,
                            pt.y - b.hotspot_y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        );
                    }
                    last_pt = pt;
                    if reassert {
                        last_topmost = Instant::now();
                    }
                }
                std::thread::sleep(Duration::from_millis(if moved { 4 } else { 12 }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_preset_renders_non_empty() {
        for style in CursorStyle::PRESETS {
            let bmp = render_preset(style, 48, [0x00, 0xE5, 0xFF]);
            assert_eq!(bmp.width, 48);
            assert_eq!(bmp.height, 48);
            assert_eq!(bmp.rgba.len(), 48 * 48 * 4);
            let opaque = bmp.rgba.chunks_exact(4).filter(|p| p[3] > 200).count();
            assert!(opaque > 50, "preset {style:?} rendered too few pixels ({opaque})");
        }
    }

    #[test]
    fn cur_hotspot_parser_reads_header() {
        let mut buf = vec![0u8; 22];
        // type = 2 (CUR), count = 1
        buf[2] = 2;
        buf[4] = 1;
        // 32x32 icon, hotspot at (16, 8)
        buf[6] = 32;
        buf[7] = 32;
        buf[10] = 16;
        buf[12] = 8;
        let hs = parse_cur_hotspot(&buf).unwrap();
        assert!((hs[0] - 0.5).abs() < 0.01);
        assert!((hs[1] - 0.25).abs() < 0.01);
        // ICO (type = 1) returns None
        buf[2] = 1;
        assert!(parse_cur_hotspot(&buf).is_none());
    }
}
