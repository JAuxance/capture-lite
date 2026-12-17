//! Anti-aliased drawing with per-pixel transparency (GDI+) for the overlay
//! windows.
//!
//! The overlay is a set of layered, click-through windows shown on top of the
//! game. Each window is painted into a premultiplied ARGB bitmap through a
//! [`Canvas`], and `UpdateLayeredWindow` then displays that bitmap as-is, so
//! rounded corners, soft edges and text blend correctly over the game image.
//! GDI+ is used through its flat C API (`windows-sys`), hence the manual
//! create/delete pairs everywhere: every object created in a method is
//! released before the method returns.

#![cfg(windows)]

use std::sync::{Once, OnceLock};
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

/// GDI+ pixel format `PixelFormat32bppPARGB`: 32-bit BGRA with premultiplied
/// alpha, which is what `UpdateLayeredWindow` expects with `AC_SRC_ALPHA`.
const PARGB: i32 = 0x000E_200B;

/// Builds an ARGB colour (non-premultiplied, as GDI+ brushes and pens take it).
pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// Starts GDI+ once for the whole process. It is never shut down: the overlay
/// lives as long as the app does.
fn startup() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
        GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    });
}

/// The app's embedded fonts (Inter Tight), loaded once into a GDI+ private
/// collection so the overlay uses the same type as the app. Null if loading
/// failed: text then falls back to the Windows fonts.
fn app_fonts() -> *mut GpFontCollection {
    static FONTS: OnceLock<usize> = OnceLock::new();
    *FONTS.get_or_init(|| unsafe {
        startup();
        let mut c = std::ptr::null_mut();
        if GdipNewPrivateFontCollection(&mut c) != 0 || c.is_null() {
            return 0;
        }
        // The font data is 'static: it outlives the collection.
        for data in [crate::theme::FONT_REGULAR, crate::theme::FONT_SEMIBOLD] {
            GdipPrivateAddMemoryFont(c, data.as_ptr() as *const _, data.len() as i32);
        }
        c as usize
    }) as *mut GpFontCollection
}

/// NUL-terminated UTF-16 copy of `s` for Win32 APIs.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A decoded image, ready to draw (premultiplied BGRA).
pub struct Image {
    /// Width in pixels.
    w: i32,
    /// Height in pixels.
    h: i32,
    /// Pixel data, 4 bytes per pixel, rows top to bottom.
    px: Vec<u8>,
}

impl Image {
    /// Decodes an image file (the cached Data Dragon PNGs). `None` if it
    /// cannot be read.
    pub fn load(path: &std::path::Path) -> Option<Self> {
        Self::from_dynamic(image::open(path).ok()?)
    }

    /// Decodes an image from embedded bytes (PNG/JPEG).
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Self::from_dynamic(image::load_from_memory(bytes).ok()?)
    }

    fn from_dynamic(img: image::DynamicImage) -> Option<Self> {
        let img = img.to_rgba8();
        let (w, h) = img.dimensions();
        let mut px = img.into_raw();
        // The `image` crate yields straight RGBA; GDI+ PARGB wants BGRA with
        // colour channels already multiplied by alpha. Convert in place.
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            let (r, g, b) = (p[0] as u32 * a / 255, p[1] as u32 * a / 255, p[2] as u32 * a / 255);
            p[0] = b as u8;
            p[1] = g as u8;
            p[2] = r as u8;
        }
        Some(Self { w: w as i32, h: h as i32, px })
    }
}

/// Horizontal text alignment inside its box.
#[derive(Clone, Copy)]
pub enum Align {
    /// Text starts at the left edge of the box.
    Left,
    /// Text is centred in the box.
    Center,
}

/// Drawing surface of one overlay window: a memory DC holding a 32-bit DIB,
/// with a GDI+ graphics context drawing straight into the DIB's pixels.
pub struct Canvas {
    /// Width in pixels (at least 1).
    pub w: i32,
    /// Height in pixels (at least 1).
    pub h: i32,
    /// Memory DC the DIB is selected into; the source for `UpdateLayeredWindow`.
    dc: HDC,
    /// The DIB section that owns the pixels.
    dib: HBITMAP,
    /// Bitmap that was selected in `dc` before ours, restored on drop.
    old: HGDIOBJ,
    /// GDI+ bitmap wrapping the DIB's pixels (no copy).
    bmp: *mut GpBitmap,
    /// GDI+ graphics context drawing into `bmp`.
    g: *mut GpGraphics,
    /// Raw pointer to the DIB's pixels; only read back by tests.
    #[cfg_attr(not(test), allow(dead_code))]
    bits: *const u8,
}

impl Canvas {
    /// Creates a transparent canvas of `w` × `h` pixels. `None` if GDI or
    /// GDI+ cannot allocate it.
    pub fn new(w: i32, h: i32) -> Option<Self> {
        startup();
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(std::ptr::null_mut(), screen);
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h; // negative height = top-down rows
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if dib.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, dib as _);
            // GDI+ draws directly into the DIB memory: nothing to copy when presenting.
            let mut bmp = std::ptr::null_mut();
            GdipCreateBitmapFromScan0(w, h, w * 4, PARGB, bits as *const u8, &mut bmp);
            let mut g = std::ptr::null_mut();
            if !bmp.is_null() {
                GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g);
            }
            if g.is_null() {
                SelectObject(dc, old);
                DeleteObject(dib as _);
                DeleteDC(dc);
                return None;
            }
            // Quality settings: everything is small and static, so favour
            // crisp edges and text over speed. Half-pixel offset keeps 1 px
            // strokes from straddling two rows.
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
            GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
            // Start fully transparent.
            GdipGraphicsClear(g, 0);
            Some(Self { w, h, dc, dib, old, bmp, g, bits: bits as *const u8 })
        }
    }

    /// Premultiplied BGRA pixels (visual tests).
    #[cfg(test)]
    pub fn pixels(&self) -> Vec<u8> {
        unsafe {
            GdipFlush(self.g, FlushIntentionSync);
            std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize).to_vec()
        }
    }

    /// Shows the canvas in the layered window `hwnd`, top-left corner at (x, y).
    pub fn present(&self, hwnd: HWND, x: i32, y: i32) {
        unsafe {
            // GDI+ batches its drawing: flush before GDI reads the DIB.
            GdipFlush(self.g, FlushIntentionSync);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let pos = POINT { x, y };
            let size = SIZE { cx: self.w, cy: self.h };
            let src = POINT { x: 0, y: 0 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &pos, &size, self.dc, &src, 0, &blend, ULW_ALPHA);
        }
    }

    /// Builds a rounded-rectangle path. The caller must delete it.
    fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        unsafe {
            let mut p = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            // Keep the radius within the box, and never zero: GDI+ rejects
            // arcs with an empty bounding box.
            let r = r.min(w / 2.0).min(h / 2.0).max(0.01);
            let d = r * 2.0;
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
            p
        }
    }

    /// Filled rounded rectangle.
    pub fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        unsafe {
            let p = Self::rounded_path(x, y, w, h, r);
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillPath(self.g, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }

    /// Outline of a rounded rectangle.
    pub fn stroke_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: u32) {
        unsafe {
            let p = Self::rounded_path(x, y, w, h, r);
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
            GdipDeletePath(p);
        }
    }


    /// Image in a square with rounded corners.
    pub fn image_round(&self, img: &Image, x: f32, y: f32, size: f32, r: f32) {
        unsafe {
            let mut bmp = std::ptr::null_mut();
            GdipCreateBitmapFromScan0(img.w, img.h, img.w * 4, PARGB, img.px.as_ptr(), &mut bmp);
            if bmp.is_null() {
                return;
            }
            let p = Self::rounded_path(x, y, size, size, r);
            GdipSetClipPath(self.g, p, CombineModeReplace);
            GdipDrawImageRect(self.g, bmp as *mut GpImage, x, y, size, size);
            GdipResetClip(self.g);
            GdipDeletePath(p);
            GdipDisposeImage(bmp as *mut GpImage);
        }
    }

    /// Pie slice starting at 12 o'clock, clockwise (the cooldown sweep veil).
    pub fn pie(&self, cx: f32, cy: f32, r: f32, fraction: f32, color: u32) {
        if fraction <= 0.0 {
            return;
        }
        unsafe {
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            // GDI+ angles start at 3 o'clock, hence -90°.
            GdipFillPie(self.g, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0, -90.0, 360.0 * fraction.min(1.0));
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    /// Creates a font of `px` pixels. Falls back to Segoe UI when `family` is
    /// not installed. Both returned handles must be deleted by the caller; the
    /// font is null if nothing could be created.
    fn font(family: &str, px: f32, bold: bool) -> (*mut GpFontFamily, *mut GpFont) {
        unsafe {
            let mut fam = std::ptr::null_mut();
            // Font family names are data (font names): the app's own fonts
            // first, then the Windows ones.
            'search: for name in [family, "Segoe UI Semibold", "Segoe UI"] {
                let n = wide(name);
                for collection in [app_fonts(), std::ptr::null_mut()] {
                    if GdipCreateFontFamilyFromName(n.as_ptr(), collection, &mut fam) == 0 && !fam.is_null() {
                        break 'search;
                    }
                    fam = std::ptr::null_mut();
                }
            }
            let mut font = std::ptr::null_mut();
            if !fam.is_null() {
                GdipCreateFont(fam, px.max(1.0), if bold { FontStyleBold } else { 0 }, UnitPixel, &mut font);
            }
            (fam, font)
        }
    }

    /// String format shared by drawing and measuring: typographic metrics (no
    /// GDI+ side padding), vertically centred, single line.
    fn format(align: Align) -> *mut GpStringFormat {
        unsafe {
            let mut generic = std::ptr::null_mut();
            GdipStringFormatGetGenericTypographic(&mut generic);
            let mut f = std::ptr::null_mut();
            GdipCloneStringFormat(generic, &mut f);
            let a = match align {
                Align::Left => StringAlignmentNear,
                Align::Center => StringAlignmentCenter,
            };
            GdipSetStringFormatAlign(f, a);
            GdipSetStringFormatLineAlign(f, StringAlignmentCenter);
            GdipSetStringFormatFlags(f, StringFormatFlagsNoWrap | StringFormatFlagsMeasureTrailingSpaces);
            f
        }
    }

    /// Text vertically centred in the box (x, y, w, h).
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, family: &str, px: f32, bold: bool, align: Align, color: u32) {
        if s.is_empty() {
            return;
        }
        unsafe {
            let (fam, font) = Self::font(family, px, bold);
            if font.is_null() {
                if !fam.is_null() {
                    GdipDeleteFontFamily(fam);
                }
                return;
            }
            let f = Self::format(align);
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            let ws: Vec<u16> = s.encode_utf16().collect();
            let rect = RectF { X: x, Y: y, Width: w, Height: h };
            GdipDrawString(self.g, ws.as_ptr(), ws.len() as i32, font, &rect, f, b as *const GpBrush);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeleteStringFormat(f);
            GdipDeleteFont(font);
            GdipDeleteFontFamily(fam);
        }
    }

    /// Width of the text in pixels.
    pub fn measure(&self, s: &str, family: &str, px: f32, bold: bool) -> f32 {
        unsafe {
            let (fam, font) = Self::font(family, px, bold);
            if font.is_null() {
                if !fam.is_null() {
                    GdipDeleteFontFamily(fam);
                }
                return 0.0;
            }
            let f = Self::format(Align::Left);
            let ws: Vec<u16> = s.encode_utf16().collect();
            // Layout box large enough never to constrain the measurement.
            let layout = RectF { X: 0.0, Y: 0.0, Width: 10000.0, Height: 1000.0 };
            let mut out = RectF { X: 0.0, Y: 0.0, Width: 0.0, Height: 0.0 };
            GdipMeasureString(self.g, ws.as_ptr(), ws.len() as i32, font, &layout, f, &mut out, std::ptr::null_mut(), std::ptr::null_mut());
            GdipDeleteStringFormat(f);
            GdipDeleteFont(font);
            GdipDeleteFontFamily(fam);
            out.Width
        }
    }
}

/// Releases the GDI+ and GDI objects, in reverse order of creation.
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.g);
            GdipDisposeImage(self.bmp as *mut GpImage);
            SelectObject(self.dc, self.old);
            DeleteObject(self.dib as _);
            DeleteDC(self.dc);
        }
    }
}
