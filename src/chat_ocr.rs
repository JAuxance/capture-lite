#![allow(dead_code)]

//! Reads the League of Legends chat by screen capture (GDI) and Windows'
//! built-in text recognition (`Windows.Media.Ocr`).
//!
//! This module is the low-level half of chat reading: capture a screen
//! rectangle, upscale it, run OCR in a given language, and map the game
//! client's locale to the OCR language pack Windows needs. The thread that
//! drives it and decides what the lines mean lives in `overlay/chat.rs` and
//! `overlay/timers.rs`. Non-Windows stubs exist so the crate still type-checks
//! elsewhere.

/// 8-bit BGRA image, rows top to bottom, no padding (stride = w * 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bgra {
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
    /// Pixel bytes, `w * h * 4` of them.
    pub px: Vec<u8>,
}

/// Captures an area of the screen (screen coordinates, physical pixels) via
/// GDI: GetDC(null) + CreateCompatibleDC + top-down 32 bpp CreateDIBSection +
/// BitBlt(SRCCOPY | CAPTUREBLT). `None` on failure.
///
/// GDI is enough here because the overlay requires the game to run in
/// borderless windowed mode, where the desktop compositor holds the image.
#[cfg(windows)]
pub fn capture(x: i32, y: i32, w: i32, h: i32) -> Option<Bgra> {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
        ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
        HDC, HGDIOBJ, SRCCOPY,
    };

    if w <= 0 || h <= 0 {
        return None;
    }
    // Overflow-checked size of the pixel buffer.
    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;

    // Small RAII guards so every early return below releases its GDI handles.

    /// Screen DC obtained with `GetDC(null)`.
    struct ScreenDc(HDC);
    impl Drop for ScreenDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    ReleaseDC(null_mut(), self.0);
                }
            }
        }
    }

    /// Memory DC created with `CreateCompatibleDC`.
    struct MemDc(HDC);
    impl Drop for MemDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    /// A DIB selected into `dc`: on drop, restores the previous bitmap then
    /// deletes the DIB (a bitmap cannot be deleted while still selected).
    struct SelectedDib {
        dc: HDC,
        old: HGDIOBJ,
        dib: HGDIOBJ,
    }
    impl Drop for SelectedDib {
        fn drop(&mut self) {
            unsafe {
                if !self.old.is_null() {
                    SelectObject(self.dc, self.old);
                }
                if !self.dib.is_null() {
                    DeleteObject(self.dib);
                }
            }
        }
    }

    unsafe {
        let screen = ScreenDc(GetDC(null_mut()));
        if screen.0.is_null() {
            return None;
        }
        let mem = MemDc(CreateCompatibleDC(screen.0));
        if mem.0.is_null() {
            return None;
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // negative height = top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };

        let mut bits: *mut c_void = null_mut();
        let dib = CreateDIBSection(mem.0, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            if !dib.is_null() {
                DeleteObject(dib as HGDIOBJ);
            }
            return None;
        }
        let old = SelectObject(mem.0, dib as HGDIOBJ);
        if old.is_null() {
            DeleteObject(dib as HGDIOBJ);
            return None;
        }
        // Declared after `mem` so it is dropped first: the DIB is deselected
        // and deleted before its DC goes away.
        let _selected = SelectedDib { dc: mem.0, old, dib: dib as HGDIOBJ };

        // CAPTUREBLT includes layered windows in the copy.
        let ok = BitBlt(mem.0, 0, 0, w, h, screen.0, x, y, SRCCOPY | CAPTUREBLT);
        if ok == 0 {
            return None;
        }
        let _ = GdiFlush();

        let mut px = std::slice::from_raw_parts(bits as *const u8, byte_len).to_vec();
        // GDI often leaves the alpha byte at 0 for the screen: force opaque.
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Some(Bgra { w: w as u32, h: h as u32, px })
    }
}

/// Stub for other platforms: no capture.
#[cfg(not(windows))]
pub fn capture(_x: i32, _y: i32, _w: i32, _h: i32) -> Option<Bgra> {
    None
}

/// Enlarges by ×`factor` (bilinear, using the `image` crate that is already
/// a dependency): the chat text is small and OCR reads better at a larger
/// size. The factor is reduced if needed to stay under the OCR engine's
/// maximum image dimension; the image is returned unchanged if it cannot grow.
pub fn upscale(img: &Bgra, factor: u32) -> Bgra {
    if factor <= 1 || img.w == 0 || img.h == 0 {
        return img.clone();
    }
    let max_dim = max_image_dimension();
    let mut f = factor;
    while f > 1 && (img.w.saturating_mul(f) > max_dim || img.h.saturating_mul(f) > max_dim) {
        f -= 1;
    }
    if f <= 1 {
        return img.clone();
    }
    let (Some(nw), Some(nh)) = (img.w.checked_mul(f), img.h.checked_mul(f)) else {
        return img.clone();
    };
    resize_bgra(img, nw, nh).unwrap_or_else(|| img.clone())
}

/// Bilinear resize to `nw` × `nh`. The `image` crate thinks the buffer is
/// RGBA, which is harmless: the filter treats all four channels alike, so
/// the BGRA order is preserved.
fn resize_bgra(img: &Bgra, nw: u32, nh: u32) -> Option<Bgra> {
    let src = image::RgbaImage::from_raw(img.w, img.h, img.px.clone())?;
    let dst = image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle);
    Some(Bgra { w: nw, h: nh, px: dst.into_raw() })
}

/// WinRT side of the OCR (`Windows.Media.Ocr`), kept apart from the GDI code.
#[cfg(windows)]
mod winrt {
    use super::Bgra;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    // Per-thread state: WinRT initialisation is per thread, and OCR is only
    // ever called from the chat thread, so no locking is needed.
    // `INIT`: whether `RoInitialize` was called on this thread.
    // `ENGINES`: one OCR engine per language tag, created on first use.
    thread_local! {
        static INIT: Cell<bool> = const { Cell::new(false) };
        static ENGINES: RefCell<HashMap<String, OcrEngine>> = RefCell::new(HashMap::new());
    }

    /// Initialises the Windows Runtime on the current thread, once.
    fn ensure_init() {
        INIT.with(|done| {
            if !done.get() {
                // Ignore "already initialised" (S_FALSE or RPC_E_CHANGED_MODE).
                let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                done.set(true);
            }
        });
    }

    /// Largest image side the OCR engine accepts (2600 px if the query fails).
    pub fn max_image_dimension() -> u32 {
        ensure_init();
        OcrEngine::MaxImageDimension().unwrap_or(2600)
    }

    /// OCR engine for the language `tag`, cached after the first creation.
    fn engine_for(tag: &str) -> Result<OcrEngine, String> {
        if let Some(eng) = ENGINES.with(|cache| cache.borrow().get(tag).cloned()) {
            return Ok(eng);
        }
        let lang = Language::CreateLanguage(&HSTRING::from(tag))
            .map_err(|e| format!("invalid OCR language '{tag}': {e}"))?;
        let eng = OcrEngine::TryCreateFromLanguage(&lang)
            .map_err(|e| format!("OCR engine unavailable for '{tag}': {e}"))?;
        ENGINES.with(|cache| {
            cache.borrow_mut().insert(tag.to_string(), eng.clone());
        });
        Ok(eng)
    }

    /// See [`super::recognize`]. Error strings end up in `overlay.log`.
    pub fn recognize(img: &Bgra, tag: &str) -> Result<Vec<String>, String> {
        if img.w == 0 || img.h == 0 {
            return Err("empty image".into());
        }
        let expected = (img.w as usize)
            .checked_mul(img.h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "image dimensions too large".to_string())?;
        if img.px.len() != expected {
            return Err(format!(
                "invalid buffer size: {} bytes instead of {expected}",
                img.px.len()
            ));
        }

        ensure_init();
        // The engine refuses images beyond its maximum side: shrink to fit,
        // keeping the aspect ratio.
        let max_dim = max_image_dimension();
        let scaled: Option<Bgra> = if img.w > max_dim || img.h > max_dim {
            let ratio = (max_dim as f64 / img.w as f64).min(max_dim as f64 / img.h as f64);
            let nw = ((img.w as f64 * ratio).floor() as u32).clamp(1, max_dim);
            let nh = ((img.h as f64 * ratio).floor() as u32).clamp(1, max_dim);
            super::resize_bgra(img, nw, nh)
        } else {
            None
        };
        let cur = scaled.as_ref().unwrap_or(img);
        let w = i32::try_from(cur.w).map_err(|_| "invalid image width".to_string())?;
        let h = i32::try_from(cur.h).map_err(|_| "invalid image height".to_string())?;

        let engine = engine_for(tag)?;
        // Bytes → IBuffer → SoftwareBitmap: the only route from a plain
        // byte slice to a WinRT bitmap without touching COM interfaces by hand.
        let buffer = CryptographicBuffer::CreateFromByteArray(&cur.px)
            .map_err(|e| format!("creating the OCR buffer: {e}"))?;
        let bitmap =
            SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w, h)
                .map_err(|e| format!("creating the OCR bitmap: {e}"))?;
        let async_op = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| format!("starting OCR: {e}"))?;
        // Blocking wait is fine: this runs on the dedicated chat thread.
        let result = async_op.join().map_err(|e| format!("running OCR: {e}"))?;
        let _ = bitmap.Close();

        let lines = result.Lines().map_err(|e| format!("reading OCR lines: {e}"))?;
        let count = lines.Size().map_err(|e| format!("OCR line count: {e}"))?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let line = lines.GetAt(i).map_err(|e| format!("OCR line {i}: {e}"))?;
            let text = line.Text().map_err(|e| format!("OCR text {i}: {e}"))?;
            out.push(text.to_string());
        }
        Ok(out)
    }

    /// See [`super::available_languages`]. Empty on any WinRT error.
    pub fn available_languages() -> Vec<String> {
        ensure_init();
        let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() else {
            return Vec::new();
        };
        let Ok(count) = langs.Size() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(tag) = lang.LanguageTag() {
                    out.push(tag.to_string());
                }
            }
        }
        out
    }
}

/// Largest image side the OCR engine accepts.
#[cfg(windows)]
fn max_image_dimension() -> u32 {
    winrt::max_image_dimension()
}

/// Stub for other platforms: the usual Windows limit.
#[cfg(not(windows))]
fn max_image_dimension() -> u32 {
    2600
}

/// Runs Windows OCR in the language `tag` (e.g. "zh-Hans-CN", "en-US") and
/// returns the text of each recognised line (`OcrLine.Text`), in order.
#[cfg(windows)]
pub fn recognize(img: &Bgra, tag: &str) -> Result<Vec<String>, String> {
    winrt::recognize(img, tag)
}

/// Stub for other platforms: always an error.
#[cfg(not(windows))]
pub fn recognize(_img: &Bgra, _tag: &str) -> Result<Vec<String>, String> {
    Err("Windows OCR is not available on this platform".into())
}

/// Installed OCR languages (`OcrEngine::AvailableRecognizerLanguages`, LanguageTag).
#[cfg(windows)]
pub fn available_languages() -> Vec<String> {
    winrt::available_languages()
}

/// Stub for other platforms: no language.
#[cfg(not(windows))]
pub fn available_languages() -> Vec<String> {
    Vec::new()
}

/// OCR language to use for a game locale ("zh_MY", "zh_CN", "zh_TW", "fr_FR",
/// "en_GB"…): (OCR tag, name of the Windows capability to install).
/// zh_CN/zh_MY/zh_SG → ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0");
/// zh_TW/zh_HK → ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0");
/// fr_* → ("fr-FR", "Language.OCR~~~fr-FR~0.0.1.0"); anything else → ("en-US", "Language.OCR~~~en-US~0.0.1.0").
///
/// All strings here are data (locale codes, BCP-47 tags, Windows capability
/// names). Latin-script languages other than French fall back to the English
/// engine, which reads their chat well enough for spell names and times.
pub fn ocr_language_for(locale: &str) -> (&'static str, &'static str) {
    let norm = locale.trim().to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "zh_cn" | "zh_my" | "zh_sg" => ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0"),
        "zh_tw" | "zh_hk" => ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0"),
        s if s == "fr" || s.starts_with("fr_") => ("fr-FR", "Language.OCR~~~fr-FR~0.0.1.0"),
        _ => ("en-US", "Language.OCR~~~en-US~0.0.1.0"),
    }
}

/// Opens an administrator prompt (UAC, validated by the user themselves) that
/// installs the OCR capability: `powershell -NoProfile -Command Start-Process powershell
/// -Verb RunAs -ArgumentList '-NoProfile -Command Add-WindowsCapability -Online -Name <cap>'`.
/// Does not block.
pub fn install_language(capability: &str) {
    // The capability name is interpolated into a PowerShell command line that
    // will run elevated: accept only the characters such names can contain.
    if capability.is_empty()
        || !capability
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~'))
    {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::path::PathBuf;
        use std::process::Command;

        // Full path to PowerShell rather than a PATH lookup, since the child
        // it starts will be elevated.
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let ps = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let exe = if ps.exists() { ps } else { PathBuf::from("powershell") };

        let script = format!(
            "Start-Process powershell -Verb RunAs -WindowStyle Hidden -ArgumentList '-NoProfile -Command Add-WindowsCapability -Online -Name {capability}'"
        );
        let mut cmd = Command::new(exe);
        cmd.args(["-NoProfile", "-Command", &script]);
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW for the intermediate launcher
        let _ = cmd.spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Game locale → (OCR tag, Windows capability). All values are data.
    #[test]
    fn ocr_language_for_locales() {
        assert_eq!(
            ocr_language_for("zh_MY"),
            ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("zh_CN"),
            ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("zh_SG"),
            ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("zh_TW"),
            ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("zh_HK"),
            ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("fr_FR"),
            ("fr-FR", "Language.OCR~~~fr-FR~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("en_US"),
            ("en-US", "Language.OCR~~~en-US~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for("en_GB"),
            ("en-US", "Language.OCR~~~en-US~0.0.1.0")
        );
        assert_eq!(
            ocr_language_for(""),
            ("en-US", "Language.OCR~~~en-US~0.0.1.0")
        );
    }

    /// A uniform image stays uniform after bilinear upscaling, at twice the size.
    #[test]
    fn upscale_doubles_size_and_preserves_pixel() {
        let px_val = [12u8, 120, 234, 255];
        let mut px = Vec::with_capacity(4 * 3 * 4);
        for _ in 0..(4 * 3) {
            px.extend_from_slice(&px_val);
        }
        let img = Bgra { w: 4, h: 3, px };
        let up = upscale(&img, 2);
        assert_eq!((up.w, up.h), (8, 6));
        assert_eq!(up.px.len(), 8 * 6 * 4);
        for p in up.px.chunks_exact(4) {
            assert_eq!(p, px_val);
        }
        // Factor 1 or 0: image unchanged.
        assert_eq!(upscale(&img, 1), img);
        assert_eq!(upscale(&img, 0), img);
    }

    /// Manual test: OCR on the top-left corner of the real screen.
    #[test]
    #[ignore]
    fn ocr_reads_english() {
        let img = capture(0, 0, 800, 200).expect("screen capture (0, 0, 800, 200) failed");
        let res = recognize(&img, "en-US");
        assert!(res.is_ok(), "en-US OCR failed: {res:?}");
    }

    /// Manual test, to run with a game on screen: captures roughly where the
    /// chat is, saves the image to the temp folder and prints what OCR reads.
    #[test]
    #[ignore]
    fn reads_chat_now() {
        #[cfg(windows)]
        let screen_h = unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SetProcessDPIAware, SM_CYSCREEN,
            };
            SetProcessDPIAware();
            GetSystemMetrics(SM_CYSCREEN)
        };
        #[cfg(not(windows))]
        let screen_h = 1440;

        // Approximate chat area, as fractions of the screen height.
        let y = (0.55 * screen_h as f64).round() as i32;
        let w = (0.40 * screen_h as f64).round() as i32;
        let h = (0.31 * screen_h as f64).round() as i32;

        let cap = capture(0, y, w, h).expect("capturing the chat area failed");
        let up = upscale(&cap, 2);

        let mut rgba = up.px.clone();
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2); // BGRA -> RGBA for PNG
        }
        let png_path = std::env::temp_dir().join("lookout-chat.png");
        image::RgbaImage::from_raw(up.w, up.h, rgba)
            .expect("RGBA conversion")
            .save(&png_path)
            .expect("saving the PNG");

        let langs = available_languages();
        let tag = if langs.iter().any(|l| l.eq_ignore_ascii_case("zh-Hans-CN")) {
            "zh-Hans-CN"
        } else {
            "en-US"
        };
        println!("h={screen_h} area=(0, {y}, {w}, {h}) upscale={}x{} png={}", up.w, up.h, png_path.display());
        println!("languages={langs:?} chosen={tag}");

        let lines = recognize(&up, tag).expect("recognize failed");
        println!("--- {} line(s) ---", lines.len());
        for line in &lines {
            println!("{line}");
        }
    }
}
