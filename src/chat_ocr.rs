#![allow(dead_code)]

//! Lecture du chat de League of Legends par capture d'écran (GDI) et
//! reconnaissance de texte intégrée à Windows (`Windows.Media.Ocr`).

/// Image BGRA 8 bits, lignes de haut en bas, sans marge (stride = w * 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bgra {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// Capture une zone de l'écran (coordonnées écran, pixels physiques) via GDI :
/// GetDC(null) + CreateCompatibleDC + CreateDIBSection 32 bpp descendante +
/// BitBlt(SRCCOPY | CAPTUREBLT). `None` si échec.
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
    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;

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
            biHeight: -h, // descendante (top-down)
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
        let _selected = SelectedDib { dc: mem.0, old, dib: dib as HGDIOBJ };

        let ok = BitBlt(mem.0, 0, 0, w, h, screen.0, x, y, SRCCOPY | CAPTUREBLT);
        if ok == 0 {
            return None;
        }
        let _ = GdiFlush();

        let mut px = std::slice::from_raw_parts(bits as *const u8, byte_len).to_vec();
        // GDI laisse souvent l'octet alpha à 0 pour l'écran : on force opaque.
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Some(Bgra { w: w as u32, h: h as u32, px })
    }
}

#[cfg(not(windows))]
pub fn capture(_x: i32, _y: i32, _w: i32, _h: i32) -> Option<Bgra> {
    None
}

/// Agrandit ×`factor` (bilinéaire, crate `image` déjà en dépendance) :
/// le texte du chat est petit, l'OCR lit mieux en grand.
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

fn resize_bgra(img: &Bgra, nw: u32, nh: u32) -> Option<Bgra> {
    let src = image::RgbaImage::from_raw(img.w, img.h, img.px.clone())?;
    let dst = image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle);
    Some(Bgra { w: nw, h: nh, px: dst.into_raw() })
}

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

    thread_local! {
        static INIT: Cell<bool> = const { Cell::new(false) };
        static ENGINES: RefCell<HashMap<String, OcrEngine>> = RefCell::new(HashMap::new());
    }

    fn ensure_init() {
        INIT.with(|done| {
            if !done.get() {
                // Ignore « déjà initialisé » (S_FALSE ou RPC_E_CHANGED_MODE).
                let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                done.set(true);
            }
        });
    }

    pub fn max_image_dimension() -> u32 {
        ensure_init();
        OcrEngine::MaxImageDimension().unwrap_or(2600)
    }

    fn engine_for(tag: &str) -> Result<OcrEngine, String> {
        if let Some(eng) = ENGINES.with(|cache| cache.borrow().get(tag).cloned()) {
            return Ok(eng);
        }
        let lang = Language::CreateLanguage(&HSTRING::from(tag))
            .map_err(|e| format!("langue OCR invalide '{tag}': {e}"))?;
        let eng = OcrEngine::TryCreateFromLanguage(&lang)
            .map_err(|e| format!("moteur OCR indisponible pour '{tag}': {e}"))?;
        ENGINES.with(|cache| {
            cache.borrow_mut().insert(tag.to_string(), eng.clone());
        });
        Ok(eng)
    }

    pub fn recognize(img: &Bgra, tag: &str) -> Result<Vec<String>, String> {
        if img.w == 0 || img.h == 0 {
            return Err("image vide".into());
        }
        let expected = (img.w as usize)
            .checked_mul(img.h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "dimensions d'image trop grandes".to_string())?;
        if img.px.len() != expected {
            return Err(format!(
                "taille du tampon invalide : {} octets au lieu de {expected}",
                img.px.len()
            ));
        }

        ensure_init();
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
        let w = i32::try_from(cur.w).map_err(|_| "largeur d'image invalide".to_string())?;
        let h = i32::try_from(cur.h).map_err(|_| "hauteur d'image invalide".to_string())?;

        let engine = engine_for(tag)?;
        let buffer = CryptographicBuffer::CreateFromByteArray(&cur.px)
            .map_err(|e| format!("création du tampon OCR: {e}"))?;
        let bitmap =
            SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w, h)
                .map_err(|e| format!("création du bitmap OCR: {e}"))?;
        let async_op = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| format!("démarrage OCR: {e}"))?;
        let result = async_op.join().map_err(|e| format!("exécution OCR: {e}"))?;
        let _ = bitmap.Close();

        let lines = result.Lines().map_err(|e| format!("lecture des lignes OCR: {e}"))?;
        let count = lines.Size().map_err(|e| format!("nombre de lignes OCR: {e}"))?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let line = lines.GetAt(i).map_err(|e| format!("ligne OCR {i}: {e}"))?;
            let text = line.Text().map_err(|e| format!("texte OCR {i}: {e}"))?;
            out.push(text.to_string());
        }
        Ok(out)
    }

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

#[cfg(windows)]
fn max_image_dimension() -> u32 {
    winrt::max_image_dimension()
}

#[cfg(not(windows))]
fn max_image_dimension() -> u32 {
    2600
}

/// Lance l'OCR Windows dans la langue `tag` (ex. "zh-Hans-CN", "en-US") et
/// renvoie le texte de chaque ligne reconnue (`OcrLine.Text`), dans l'ordre.
#[cfg(windows)]
pub fn recognize(img: &Bgra, tag: &str) -> Result<Vec<String>, String> {
    winrt::recognize(img, tag)
}

#[cfg(not(windows))]
pub fn recognize(_img: &Bgra, _tag: &str) -> Result<Vec<String>, String> {
    Err("OCR Windows indisponible sur cette plateforme".into())
}

/// Langues OCR installées (`OcrEngine::AvailableRecognizerLanguages`, LanguageTag).
#[cfg(windows)]
pub fn available_languages() -> Vec<String> {
    winrt::available_languages()
}

#[cfg(not(windows))]
pub fn available_languages() -> Vec<String> {
    Vec::new()
}

/// Langue OCR à utiliser pour une locale du jeu (« zh_MY », « zh_CN », « zh_TW »,
/// « fr_FR », « en_GB »…) : (tag OCR, nom de la capacité Windows à installer).
/// zh_CN/zh_MY/zh_SG → ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0") ;
/// zh_TW/zh_HK → ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0") ;
/// fr_* → ("fr-FR", "Language.OCR~~~fr-FR~0.0.1.0") ; autre → ("en-US", "Language.OCR~~~en-US~0.0.1.0").
pub fn ocr_language_for(locale: &str) -> (&'static str, &'static str) {
    let norm = locale.trim().to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "zh_cn" | "zh_my" | "zh_sg" => ("zh-Hans-CN", "Language.OCR~~~zh-CN~0.0.1.0"),
        "zh_tw" | "zh_hk" => ("zh-Hant-TW", "Language.OCR~~~zh-TW~0.0.1.0"),
        s if s == "fr" || s.starts_with("fr_") => ("fr-FR", "Language.OCR~~~fr-FR~0.0.1.0"),
        _ => ("en-US", "Language.OCR~~~en-US~0.0.1.0"),
    }
}

/// Ouvre une invite administrateur (UAC, l'utilisateur valide lui-même) qui
/// installe la capacité OCR : `powershell -NoProfile -Command Start-Process powershell
/// -Verb RunAs -ArgumentList '-NoProfile -Command Add-WindowsCapability -Online -Name <cap>'`.
/// Ne bloque pas.
pub fn install_language(capability: &str) {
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
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW pour le lanceur intermédiaire
        let _ = cmd.spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Facteur 1 ou 0 : image inchangée.
        assert_eq!(upscale(&img, 1), img);
        assert_eq!(upscale(&img, 0), img);
    }

    #[test]
    #[ignore]
    fn ocr_reads_english() {
        let img = capture(0, 0, 800, 200).expect("capture écran (0, 0, 800, 200) échouée");
        let res = recognize(&img, "en-US");
        assert!(res.is_ok(), "OCR en-US en erreur: {res:?}");
    }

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

        let y = (0.55 * screen_h as f64).round() as i32;
        let w = (0.40 * screen_h as f64).round() as i32;
        let h = (0.31 * screen_h as f64).round() as i32;

        let cap = capture(0, y, w, h).expect("capture de la zone du chat échouée");
        let up = upscale(&cap, 2);

        let mut rgba = up.px.clone();
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2); // BGRA -> RGBA pour PNG
        }
        let png_path = std::env::temp_dir().join("lookout-chat.png");
        image::RgbaImage::from_raw(up.w, up.h, rgba)
            .expect("conversion RGBA")
            .save(&png_path)
            .expect("enregistrement PNG");

        let langs = available_languages();
        let tag = if langs.iter().any(|l| l.eq_ignore_ascii_case("zh-Hans-CN")) {
            "zh-Hans-CN"
        } else {
            "en-US"
        };
        println!("h={screen_h} zone=(0, {y}, {w}, {h}) upscale={}x{} png={}", up.w, up.h, png_path.display());
        println!("langues={langs:?} choisie={tag}");

        let lines = recognize(&up, tag).expect("recognize a échoué");
        println!("--- {} ligne(s) ---", lines.len());
        for line in &lines {
            println!("{line}");
        }
    }
}
