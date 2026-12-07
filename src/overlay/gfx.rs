//! Dessin lissé avec transparence par pixel (GDI+) pour les fenêtres de
//! l'overlay : on dessine dans une image ARGB prémultipliée, puis
//! `UpdateLayeredWindow` l'affiche telle quelle par-dessus le jeu.

#![cfg(windows)]

use std::sync::Once;
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

const PARGB: i32 = 0x000E_200B; // PixelFormat32bppPARGB

/// Couleur ARGB.
pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// Même couleur, autre opacité.
pub const fn alpha(c: u32, a: u8) -> u32 {
    (c & 0x00FF_FFFF) | (a as u32) << 24
}

fn startup() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
        GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Image décodée, prête à dessiner (BGRA prémultiplié).
pub struct Image {
    w: i32,
    h: i32,
    px: Vec<u8>,
}

impl Image {
    pub fn load(path: &std::path::Path) -> Option<Self> {
        let img = image::open(path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let mut px = img.into_raw();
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

#[derive(Clone, Copy)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Toile de dessin d'une fenêtre.
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bmp: *mut GpBitmap,
    g: *mut GpGraphics,
}

impl Canvas {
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
            bi.bmiHeader.biHeight = -h; // de haut en bas
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if dib.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, dib as _);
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
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
            GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
            GdipGraphicsClear(g, 0);
            Some(Self { w, h, dc, dib, old, bmp, g })
        }
    }

    /// Affiche la toile dans la fenêtre « layered » `hwnd`, coin en (x, y).
    pub fn present(&self, hwnd: HWND, x: i32, y: i32) {
        unsafe {
            GdipFlush(self.g, FlushIntentionSync);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let pos = POINT { x, y };
            let size = SIZE { cx: self.w, cy: self.h };
            let src = POINT { x: 0, y: 0 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &pos, &size, self.dc, &src, 0, &blend, ULW_ALPHA);
        }
    }

    fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        unsafe {
            let mut p = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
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

    /// Rectangle arrondi en dégradé vertical.
    pub fn fill_round_v(&self, x: f32, y: f32, w: f32, h: f32, r: f32, top: u32, bottom: u32) {
        unsafe {
            let p = Self::rounded_path(x, y, w, h, r);
            let rect = RectF { X: x, Y: y - 1.0, Width: w, Height: h + 2.0 };
            let mut b = std::ptr::null_mut();
            GdipCreateLineBrushFromRect(&rect, top, bottom, LinearGradientModeVertical, WrapModeTileFlipXY, &mut b);
            GdipFillPath(self.g, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }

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

    /// Ligne horizontale en dégradé : opaque au centre, transparente aux bouts.
    pub fn hline_fade(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe {
            let half = w / 2.0;
            for (x0, c0, c1) in [(x, alpha(color, 0), color), (x + half, color, alpha(color, 0))] {
                let rect = RectF { X: x0 - 0.5, Y: y, Width: half + 1.0, Height: h };
                let mut b = std::ptr::null_mut();
                GdipCreateLineBrushFromRect(&rect, c0, c1, LinearGradientModeHorizontal, WrapModeTileFlipXY, &mut b);
                GdipFillRectangle(self.g, b as *mut GpBrush, x0, y, half, h);
                GdipDeleteBrush(b as *mut GpBrush);
            }
        }
    }

    pub fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        unsafe {
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillRectangle(self.g, b as *mut GpBrush, x, y, w, h);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: u32) {
        unsafe {
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillEllipse(self.g, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        unsafe {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipDrawEllipse(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeletePen(pen);
        }
    }

    /// Arc de cercle depuis midi, dans le sens horaire (`fraction` de 0 à 1).
    pub fn arc(&self, cx: f32, cy: f32, r: f32, width: f32, fraction: f32, color: u32) {
        if fraction <= 0.0 {
            return;
        }
        unsafe {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(color, width, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound);
            GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawArc(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0, -90.0, 360.0 * fraction.min(1.0));
            GdipDeletePen(pen);
        }
    }

    /// Losange plein (motif de l'interface de LoL).
    pub fn diamond(&self, cx: f32, cy: f32, r: f32, color: u32) {
        unsafe {
            let mut p = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            GdipAddPathLine(p, cx, cy - r, cx + r, cy);
            GdipAddPathLine(p, cx + r, cy, cx, cy + r);
            GdipAddPathLine(p, cx, cy + r, cx - r, cy);
            GdipClosePathFigure(p);
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillPath(self.g, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }

    /// Image découpée en cercle.
    pub fn image_circle(&self, img: &Image, cx: f32, cy: f32, r: f32) {
        unsafe {
            let mut bmp = std::ptr::null_mut();
            GdipCreateBitmapFromScan0(img.w, img.h, img.w * 4, PARGB, img.px.as_ptr(), &mut bmp);
            if bmp.is_null() {
                return;
            }
            let mut p = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            GdipAddPathEllipse(p, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipSetClipPath(self.g, p, CombineModeReplace);
            // Les portraits Data Dragon ont un liseré : on zoome un peu.
            let z = r * 1.16;
            GdipDrawImageRect(self.g, bmp as *mut GpImage, cx - z, cy - z, z * 2.0, z * 2.0);
            GdipResetClip(self.g);
            GdipDeletePath(p);
            GdipDisposeImage(bmp as *mut GpImage);
        }
    }

    /// Image dans un carré aux coins arrondis.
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

    /// Part de disque depuis midi, sens horaire (voile du temps de recharge).
    pub fn pie(&self, cx: f32, cy: f32, r: f32, fraction: f32, color: u32) {
        if fraction <= 0.0 {
            return;
        }
        unsafe {
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(color, &mut b);
            GdipFillPie(self.g, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0, -90.0, 360.0 * fraction.min(1.0));
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    fn font(family: &str, px: f32, bold: bool) -> (*mut GpFontFamily, *mut GpFont) {
        unsafe {
            let mut fam = std::ptr::null_mut();
            for name in [family, "Segoe UI Semibold", "Segoe UI"] {
                let n = wide(name);
                if GdipCreateFontFamilyFromName(n.as_ptr(), std::ptr::null_mut(), &mut fam) == 0 && !fam.is_null() {
                    break;
                }
                fam = std::ptr::null_mut();
            }
            let mut font = std::ptr::null_mut();
            if !fam.is_null() {
                GdipCreateFont(fam, px.max(1.0), if bold { FontStyleBold } else { 0 }, UnitPixel, &mut font);
            }
            (fam, font)
        }
    }

    fn format(align: Align) -> *mut GpStringFormat {
        unsafe {
            let mut generic = std::ptr::null_mut();
            GdipStringFormatGetGenericTypographic(&mut generic);
            let mut f = std::ptr::null_mut();
            GdipCloneStringFormat(generic, &mut f);
            let a = match align {
                Align::Left => StringAlignmentNear,
                Align::Center => StringAlignmentCenter,
                Align::Right => StringAlignmentFar,
            };
            GdipSetStringFormatAlign(f, a);
            GdipSetStringFormatLineAlign(f, StringAlignmentCenter);
            GdipSetStringFormatFlags(f, StringFormatFlagsNoWrap | StringFormatFlagsMeasureTrailingSpaces);
            f
        }
    }

    /// Texte centré verticalement dans la boîte (x, y, w, h).
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, family: &str, px: f32, bold: bool, align: Align, color: u32) {
        if s.is_empty() {
            return;
        }
        unsafe {
            let (fam, font) = Self::font(family, px, bold);
            if font.is_null() {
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

    /// Largeur du texte en pixels.
    pub fn measure(&self, s: &str, family: &str, px: f32, bold: bool) -> f32 {
        unsafe {
            let (fam, font) = Self::font(family, px, bold);
            if font.is_null() {
                return 0.0;
            }
            let f = Self::format(Align::Left);
            let ws: Vec<u16> = s.encode_utf16().collect();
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
