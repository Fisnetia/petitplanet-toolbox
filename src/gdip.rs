// 图形用 GDI+，文字用 GDI ClearType
// 文字先入队，图形画完后统一输出
use std::cell::RefCell;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontIndirectW, DeleteDC, DeleteObject, DrawTextW, GetTextExtentPoint32W,
    GetTextFaceW, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL,
    HDC, HFONT, LOGFONTW, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawLine,
    GdipDrawPath, GdipFillEllipse, GdipFillPath, GdipGraphicsClear, GdipSetPixelOffsetMode, GdipSetSmoothingMode,
    GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, PixelOffsetModeHalf, SmoothingModeAntiAlias,
    UnitPixel,
};

pub fn startup() {
    unsafe {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        GdiplusStartup(&mut token, &input, null_mut());
    }
}

fn colorref(c: u32) -> u32 {
    let (r, g, b) = ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
    r | (g << 8) | (b << 16)
}

pub struct Font {
    h: HFONT,
}

impl Font {
    /// 使用第一个系统中存在的字体，px 已含缩放
    pub fn new(families: &[&str], px: f32, bold: bool) -> Font {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut chosen: HFONT = null_mut();
            for (i, name) in families.iter().enumerate() {
                let mut lf: LOGFONTW = std::mem::zeroed();
                lf.lfHeight = -(px.round() as i32);
                lf.lfWeight = (if bold { FW_BOLD } else { FW_NORMAL }) as i32;
                lf.lfCharSet = DEFAULT_CHARSET;
                lf.lfOutPrecision = OUT_DEFAULT_PRECIS;
                lf.lfClipPrecision = CLIP_DEFAULT_PRECIS;
                lf.lfQuality = CLEARTYPE_QUALITY;
                let n: Vec<u16> = name.encode_utf16().take(31).collect();
                lf.lfFaceName[..n.len()].copy_from_slice(&n);
                let h = CreateFontIndirectW(&lf);
                if h.is_null() {
                    continue;
                }
                // GDI 找不到字体时会静默替换，需要核对
                let old = SelectObject(dc, h);
                let mut face = [0u16; 64];
                let len = GetTextFaceW(dc, face.len() as i32, face.as_mut_ptr());
                SelectObject(dc, old);
                let got = String::from_utf16_lossy(&face[..len.max(0) as usize]);
                if got.eq_ignore_ascii_case(name) || i == families.len() - 1 {
                    chosen = h;
                    break;
                }
                DeleteObject(h);
            }
            DeleteDC(dc);
            Font { h: chosen }
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        if !self.h.is_null() {
            unsafe {
                DeleteObject(self.h);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Align {
    Near,
    Center,
    Far,
}

struct TextCmd {
    s: Vec<u16>,
    font: HFONT,
    color: u32,
    rect: RECT,
    align: Align,
}

pub struct Gfx {
    hdc: HDC,
    g: *mut GpGraphics,
    mdc: HDC,
    texts: RefCell<Vec<TextCmd>>,
}

impl Gfx {
    pub fn new(hdc: HDC) -> Gfx {
        unsafe {
            let mut g = null_mut();
            GdipCreateFromHDC(hdc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
            Gfx { hdc, g, mdc: CreateCompatibleDC(hdc), texts: RefCell::new(Vec::new()) }
        }
    }

    pub fn clear(&self, c: u32) {
        unsafe {
            GdipGraphicsClear(self.g, c);
        }
    }

    fn round_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        unsafe {
            let mut p = null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            let r = r.min(w / 2.0).min(h / 2.0).max(0.5);
            let d = r * 2.0;
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
            p
        }
    }

    pub fn fill_round(&self, c: u32, x: f32, y: f32, w: f32, h: f32, r: f32) {
        unsafe {
            let p = Self::round_path(x, y, w, h, r);
            let mut b = null_mut();
            GdipCreateSolidFill(c, &mut b);
            GdipFillPath(self.g, b as *mut GpBrush, p);
            GdipDeleteBrush(b as *mut GpBrush);
            GdipDeletePath(p);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_round(&self, c: u32, width: f32, x: f32, y: f32, w: f32, h: f32, r: f32) {
        unsafe {
            let p = Self::round_path(x, y, w, h, r);
            let mut pen = null_mut();
            GdipCreatePen1(c, width, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
            GdipDeletePath(p);
        }
    }

    pub fn fill_ellipse(&self, c: u32, x: f32, y: f32, w: f32, h: f32) {
        unsafe {
            let mut b = null_mut();
            GdipCreateSolidFill(c, &mut b);
            GdipFillEllipse(self.g, b as *mut GpBrush, x, y, w, h);
            GdipDeleteBrush(b as *mut GpBrush);
        }
    }

    pub fn line(&self, c: u32, width: f32, x1: f32, y1: f32, x2: f32, y2: f32) {
        unsafe {
            let mut pen = null_mut();
            GdipCreatePen1(c, width, UnitPixel, &mut pen);
            GdipDrawLine(self.g, pen, x1, y1, x2, y2);
            GdipDeletePen(pen);
        }
    }

    /// 单行，垂直居中，超出显示省略号
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, f: &Font, c: u32, x: f32, y: f32, w: f32, h: f32, a: Align) {
        if f.h.is_null() || s.is_empty() {
            return;
        }
        let rect = RECT {
            left: x.round() as i32,
            top: y.round() as i32,
            right: (x + w).round() as i32,
            bottom: (y + h).round() as i32,
        };
        self.texts.borrow_mut().push(TextCmd { s: s.encode_utf16().collect(), font: f.h, color: c, rect, align: a });
    }

    pub fn measure(&self, s: &str, f: &Font) -> f32 {
        if f.h.is_null() || s.is_empty() {
            return 0.0;
        }
        unsafe {
            let ws: Vec<u16> = s.encode_utf16().collect();
            let old = SelectObject(self.mdc, f.h);
            let mut sz = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(self.mdc, ws.as_ptr(), ws.len() as i32, &mut sz);
            SelectObject(self.mdc, old);
            sz.cx as f32
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe {
            if !self.g.is_null() {
                GdipDeleteGraphics(self.g);
            }
            SetBkMode(self.hdc, TRANSPARENT as i32);
            for t in self.texts.borrow_mut().iter_mut() {
                let old = SelectObject(self.hdc, t.font);
                SetTextColor(self.hdc, colorref(t.color));
                let align = match t.align {
                    Align::Near => DT_LEFT,
                    Align::Center => DT_CENTER,
                    Align::Far => DT_RIGHT,
                };
                DrawTextW(
                    self.hdc,
                    t.s.as_ptr(),
                    t.s.len() as i32,
                    &mut t.rect,
                    align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                SelectObject(self.hdc, old);
            }
            DeleteDC(self.mdc);
        }
    }
}
