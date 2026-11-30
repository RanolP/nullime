//! Own candidate popup for the focused segment (D8 up/down). It is created on
//! the app's UI thread in Activate and never activates, so the app keeps focus.
//! Styled after a Windows 11 menu: rounded, themed, DPI-scaled, paged by 9.

use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint,
    FillRect, GetDC, GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, InvalidateRect, MonitorFromRect, ReleaseDC, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TextOutW, CLEARTYPE_QUALITY, DEFAULT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FW_NORMAL, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_PEN, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, RegisterClassExW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, UnregisterClassW, CS_DROPSHADOW, GWLP_USERDATA, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use nullime_engine::{Lang, Segment};
use serde_json::json;

use crate::trace;

const CLASS: PCWSTR = w!("NullIMECandidateWindow");
const PAGE_SIZE: usize = 9;

struct Row {
    num: Vec<u16>,
    text: Vec<u16>,
    lang: Lang,
}

struct Theme {
    bg: u32,
    text: u32,
    muted: u32,
    border: u32,
    accent: u32,
    /// Selected-row fill: the accent mixed into the background.
    selected_bg: u32,
    tag: [u32; 3],
}

struct Model {
    rows: Vec<Row>,
    /// Index of the selected row within the visible page.
    selected: usize,
    footer: Option<Vec<u16>>,
    theme: Theme,
    dpi: u32,
    font: HFONT,
    small_font: HFONT,
    row_h: i32,
    footer_h: i32,
    num_w: i32,
    tag_w: i32,
    tag_h: i32,
}

pub struct CandidateWindow {
    hwnd: HWND,
    // Boxed so the pointer stored in GWLP_USERDATA stays valid for the HWND's life.
    model: Box<RefCell<Model>>,
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

fn sc(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

/// Rows [start, end) of the page of `PAGE_SIZE` candidates that holds `selected`.
fn page_range(selected: usize, total: usize) -> (usize, usize) {
    let start = selected / PAGE_SIZE * PAGE_SIZE;
    (start.min(total), (start + PAGE_SIZE).min(total))
}

fn footer_text(selected: usize, total: usize) -> Option<String> {
    (total > PAGE_SIZE).then(|| format!("{} / {}", selected + 1, total))
}

/// Top-left of the popup: below the anchor, else above it, kept inside `work`.
fn place(anchor: RECT, w: i32, h: i32, work: RECT) -> (i32, i32) {
    let mut y = anchor.bottom;
    if y + h > work.bottom {
        let above = anchor.top - h;
        y = if above >= work.top { above } else { (work.bottom - h).max(work.top) };
    }
    let x = anchor.left.min(work.right - w).max(work.left);
    (x, y)
}

fn mix(a: u32, b: u32, pct: u32) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = ((a >> shift) & 0xff, (b >> shift) & 0xff);
        (x * (100 - pct) + y * pct) / 100
    };
    rgb(ch(0), ch(8), ch(16))
}

fn reg_dword(subkey: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut data, mut size) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, subkey, name, RRF_RT_REG_DWORD, None, Some(&mut data as *mut u32 as *mut c_void), Some(&mut size))
    };
    (r == ERROR_SUCCESS).then_some(data)
}

fn load_theme() -> Theme {
    let light = reg_dword(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), w!("AppsUseLightTheme")) != Some(0);
    // AccentColor is 0xAABBGGRR, so the low 24 bits are already a COLORREF.
    let accent = reg_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor")).map(|v| v & 0x00ff_ffff);
    if light {
        let accent = accent.unwrap_or(rgb(0x00, 0x67, 0xC0));
        let bg = rgb(0xF9, 0xF9, 0xF9);
        Theme {
            bg,
            text: rgb(0x1A, 0x1A, 0x1A),
            muted: rgb(0x6B, 0x6B, 0x6B),
            border: rgb(0xE0, 0xE0, 0xE0),
            accent,
            selected_bg: mix(bg, accent, 12),
            tag: [rgb(0xcf, 0xe3, 0xff), rgb(0xff, 0xe0, 0xcc), rgb(0xd6, 0xf5, 0xd6)],
        }
    } else {
        let accent = accent.unwrap_or(rgb(0x4C, 0xC2, 0xFF));
        let bg = rgb(0x2C, 0x2C, 0x2C);
        Theme {
            bg,
            text: rgb(0xFF, 0xFF, 0xFF),
            muted: rgb(0xA0, 0xA0, 0xA0),
            border: rgb(0x48, 0x48, 0x48),
            accent,
            selected_bg: mix(bg, accent, 22),
            tag: [rgb(0x1f, 0x3a, 0x63), rgb(0x5a, 0x33, 0x20), rgb(0x1f, 0x4a, 0x2a)],
        }
    }
}

fn lang_index(lang: Lang) -> usize {
    match lang {
        Lang::En => 0,
        Lang::Ko => 1,
        Lang::Ja => 2,
    }
}

fn lang_label(lang: Lang) -> &'static str {
    ["EN", "KO", "JA"][lang_index(lang)]
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn make_font(pt: i32, dpi: u32) -> HFONT {
    // Segoe UI font-links to Malgun Gothic / Yu Gothic for Hangul and kanji.
    unsafe {
        CreateFontW(
            -(pt * dpi as i32 / 72),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

fn extent(dc: HDC, font: HFONT, text: &[u16]) -> SIZE {
    let mut size = SIZE::default();
    unsafe {
        let old = SelectObject(dc, font.into());
        let _ = GetTextExtentPoint32W(dc, text, &mut size);
        SelectObject(dc, old);
    }
    size
}

impl CandidateWindow {
    pub fn new() -> windows::core::Result<CandidateWindow> {
        let instance = HINSTANCE(crate::module().0);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        // Zero means "already registered" by another thread's instance; fine.
        unsafe { RegisterClassExW(&class) };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                CLASS,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        // Both calls fail harmlessly before Windows 11.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &DWMWCP_ROUND as *const _ as *const c_void,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
        }
        let model = Box::new(RefCell::new(Model {
            rows: Vec::new(),
            selected: 0,
            footer: None,
            theme: load_theme(),
            dpi: 0,
            font: HFONT::default(),
            small_font: HFONT::default(),
            row_h: 0,
            footer_h: 0,
            num_w: 0,
            tag_w: 0,
            tag_h: 0,
        }));
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*model as *const _ as isize) };
        Ok(CandidateWindow { hwnd, model })
    }

    /// `anchor` is the focused segment's screen rect; the list opens below it,
    /// or above when it would not fit on the monitor.
    pub fn show(&self, segment: &Segment, anchor: RECT) {
        let total = segment.candidates.len();
        let (start, end) = page_range(segment.selected, total);
        let (width, height) = {
            let mut m = self.model.borrow_mut();
            // Move first so GetDpiForWindow reports the target monitor's DPI.
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, anchor.left, anchor.bottom, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
            }
            let dpi = match unsafe { GetDpiForWindow(self.hwnd) } {
                0 => 96,
                d => d,
            };
            if dpi != m.dpi || m.font.is_invalid() {
                unsafe {
                    let _ = DeleteObject(m.font.into());
                    let _ = DeleteObject(m.small_font.into());
                }
                m.font = make_font(11, dpi);
                m.small_font = make_font(8, dpi);
                m.dpi = dpi;
            }
            m.theme = load_theme();
            unsafe {
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_BORDER_COLOR,
                    &m.theme.border as *const u32 as *const c_void,
                    size_of::<u32>() as u32,
                );
            }
            m.rows = segment.candidates[start..end]
                .iter()
                .enumerate()
                .map(|(i, c)| Row { num: utf16(&(i + 1).to_string()), text: utf16(&c.text), lang: c.lang })
                .collect();
            m.selected = segment.selected - start;
            m.footer = footer_text(segment.selected, total).map(|s| utf16(&s));

            let (font, small) = (m.font, m.small_font);
            let dc = unsafe { GetDC(Some(self.hwnd)) };
            let text_h = extent(dc, font, &[b'M' as u16]).cy;
            let small_h = extent(dc, small, &[b'M' as u16]).cy;
            let text_w = m.rows.iter().map(|r| extent(dc, font, &r.text).cx).max().unwrap_or(0);
            let label_w = ["EN", "KO", "JA"].iter().map(|l| extent(dc, small, &utf16(l)).cx).max().unwrap_or(0);
            let footer_w = m.footer.as_ref().map_or(0, |f| extent(dc, small, f).cx);
            let num_w = extent(dc, font, &[b'9' as u16]).cx;
            unsafe { ReleaseDC(Some(self.hwnd), dc) };

            m.row_h = text_h + 2 * sc(7, dpi);
            m.footer_h = if m.footer.is_some() { small_h + 2 * sc(5, dpi) } else { 0 };
            m.num_w = num_w;
            m.tag_w = label_w + 2 * sc(6, dpi);
            m.tag_h = small_h + 2 * sc(2, dpi);
            let margin = sc(4, dpi);
            let list_w = sc(14, dpi) + num_w + sc(8, dpi) + text_w + sc(16, dpi) + m.tag_w + sc(10, dpi);
            let footer_min = sc(14, dpi) + footer_w + sc(10, dpi);
            (list_w.max(footer_min) + 2 * margin, m.row_h * m.rows.len() as i32 + m.footer_h + 2 * margin)
        };
        unsafe {
            let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let work = if GetMonitorInfoW(monitor, &mut info).as_bool() {
                info.rcWork
            } else {
                RECT { left: i32::MIN / 2, top: i32::MIN / 2, right: i32::MAX / 2, bottom: i32::MAX / 2 }
            };
            let (x, y) = place(anchor, width, height, work);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            trace::emit("candidates_show", || {
                json!({
                    "anchor": [anchor.left, anchor.top, anchor.right, anchor.bottom],
                    "work": [work.left, work.top, work.right, work.bottom],
                    "pos": [x, y, width, height],
                    "dpi": GetDpiForWindow(self.hwnd),
                    "selected": segment.selected,
                    "total": total,
                    "page": [start, end],
                    "segment": segment.text,
                })
            });
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        trace::emit("candidates_hide", || json!({}));
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let m = self.model.borrow();
            let _ = DeleteObject(m.font.into());
            let _ = DeleteObject(m.small_font.into());
            // The class points at this DLL's wndproc; unregister so a later reload
            // of the DLL at another address does not reuse a stale class. Fails
            // harmlessly while another thread still has a window of this class.
            let _ = UnregisterClassW(CLASS, Some(HINSTANCE(crate::module().0)));
        }
    }
}

fn rounded(dc: HDC, r: RECT, radius: i32, fill: u32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(fill));
        let (old_brush, old_pen) = (SelectObject(dc, brush.into()), SelectObject(dc, GetStockObject(NULL_PEN)));
        // The null pen leaves right/bottom exclusive, so grow by one pixel.
        let _ = RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, radius * 2, radius * 2);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(brush.into());
    }
}

fn draw_text(dc: HDC, font: HFONT, color: u32, x: i32, top: i32, height: i32, text: &[u16]) {
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, COLORREF(color));
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, text, &mut size);
        let _ = TextOutW(dc, x, top + (height - size.cy) / 2, text);
        SelectObject(dc, old);
    }
}

fn draw(dc: HDC, client: RECT, m: &Model) {
    let dpi = m.dpi.max(96);
    let t = &m.theme;
    unsafe {
        let bg = CreateSolidBrush(COLORREF(t.bg));
        FillRect(dc, &client, bg);
        let _ = DeleteObject(bg.into());
        SetBkMode(dc, TRANSPARENT);
    }
    let margin = sc(4, dpi);
    let num_x = margin + sc(14, dpi);
    let text_x = num_x + m.num_w + sc(8, dpi);
    let tag_right = client.right - margin - sc(10, dpi);
    for (i, row) in m.rows.iter().enumerate() {
        let top = margin + i as i32 * m.row_h;
        if i == m.selected {
            let r = RECT { left: margin, top, right: client.right - margin, bottom: top + m.row_h };
            rounded(dc, r, sc(4, dpi), t.selected_bg);
            let bar = RECT {
                left: margin + sc(3, dpi),
                top: top + m.row_h / 4,
                right: margin + sc(3, dpi) + sc(3, dpi) - 1,
                bottom: top + m.row_h - m.row_h / 4 - 1,
            };
            rounded(dc, bar, sc(2, dpi), t.accent);
        }
        draw_text(dc, m.font, t.muted, num_x, top, m.row_h, &row.num);
        draw_text(dc, m.font, t.text, text_x, top, m.row_h, &row.text);
        let tag_top = top + (m.row_h - m.tag_h) / 2;
        let tag = RECT { left: tag_right - m.tag_w, top: tag_top, right: tag_right - 1, bottom: tag_top + m.tag_h - 1 };
        rounded(dc, tag, sc(4, dpi), t.tag[lang_index(row.lang)]);
        let label = utf16(lang_label(row.lang));
        let label_w = extent(dc, m.small_font, &label).cx;
        draw_text(dc, m.small_font, t.text, tag.left + (m.tag_w - label_w) / 2, tag_top, m.tag_h, &label);
    }
    if let Some(footer) = &m.footer {
        let top = margin + m.rows.len() as i32 * m.row_h;
        draw_text(dc, m.small_font, t.muted, num_x, top, m.footer_h, footer);
    }
}

/// Paints into a memory DC and blits once so the popup never flickers.
fn paint(dc: HDC, client: RECT, m: &Model) {
    let (w, h) = (client.right - client.left, client.bottom - client.top);
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let bitmap = CreateCompatibleBitmap(dc, w, h);
        let old = SelectObject(mem, bitmap.into());
        draw(mem, client, m);
        let _ = BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Clicking the list must not steal focus from the app's edit control.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            let model = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Model>;
            if let Some(model) = unsafe { model.as_ref() } {
                if let Ok(m) = model.try_borrow() {
                    let mut client = RECT::default();
                    let _ = unsafe { GetClientRect(hwnd, &mut client) };
                    paint(dc, client, &m);
                }
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn pages_by_nine_and_footer_counts_from_one() {
        assert_eq!(page_range(20, 27), (18, 27));
        assert_eq!(footer_text(20, 27).as_deref(), Some("21 / 27"));
        assert_eq!(footer_text(2, 9), None);
    }

    #[test]
    fn flips_above_and_clamps_right_edge() {
        let work = rect(0, 0, 1000, 800);
        // Does not fit below (790 + 100 > 800): opens above the anchor.
        assert_eq!(place(rect(100, 770, 200, 790), 200, 100, work), (100, 670));
        // Fits below; right edge pulled back inside the work area.
        assert_eq!(place(rect(950, 10, 990, 30), 200, 100, work), (800, 30));
    }
}
