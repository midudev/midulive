//! Native child windows and dark studio controls. Forward commands to the
//! message loop, keeping Rust state out of reentrant Win32 callbacks.
use anyhow::{Result, ensure};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                DRAWITEMSTRUCT, EM_SETCUEBANNER, EM_SETMARGINS, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED,
                SetWindowTheme,
            },
            HiDpi::*,
            Input::KeyboardAndMouse::EnableWindow,
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, w},
};
pub const ACTION: u32 = WM_APP + 1;
pub const EXIT: u32 = WM_APP + 2;
pub const RESIZE: u32 = WM_APP + 3;
pub const LIVE: i32 = 10;
pub const REC: i32 = 11;
pub const PREVIEW: i32 = 12;
pub const EMPTY: i32 = 13;
pub const BADGE: i32 = 14;
pub const MIC_METER: i32 = 15;
pub const SYSTEM_METER: i32 = 16;
pub const STATUS: i32 = 17;
pub const UPDATE: i32 = 18;
const BG: u32 = 0x101117;
const FIELD: u32 = 0x20232e;
const INK: u32 = 0xf5f5ff;
const MUTED: u32 = 0xa7adc2;
const ACCENT: u32 = 0x6952dd;
const ACTIVE: u32 = 0xbf354b;
const CLASS: PCWSTR = w!("MiduliveBeta");
const SURFACE: PCWSTR = w!("MidulivePreview");

fn rgb(c: u32) -> COLORREF {
    COLORREF(c.swap_bytes() >> 8)
}
fn brush(dc: HDC, color: u32) -> HBRUSH {
    unsafe {
        SetDCBrushColor(dc, rgb(color));
        HBRUSH(GetStockObject(DC_BRUSH).0)
    }
}
pub fn msg(hwnd: HWND, id: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(hwnd, id, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}
pub fn text(hwnd: HWND) -> String {
    unsafe {
        let mut buf = zeroize::Zeroizing::new(vec![0; GetWindowTextLengthW(hwnd) as usize + 1]);
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}
pub fn set_key(hwnd: HWND, value: &str) {
    let data = zeroize::Zeroizing::new(value.encode_utf16().chain([0]).collect::<Vec<_>>());
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(data.as_ptr()));
    }
    msg(hwnd, windows::Win32::UI::Controls::EM_EMPTYUNDOBUFFER, 0, 0);
}
pub fn set(hwnd: HWND, value: &str) {
    if text(hwnd) != value {
        unsafe {
            let _ = SetWindowTextW(hwnd, &HSTRING::from(value));
        }
    }
}
pub fn enable(hwnd: HWND, value: bool) {
    unsafe {
        let _ = EnableWindow(hwnd, value);
    }
}
pub fn visible(hwnd: HWND, value: bool) {
    unsafe {
        if (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0) != value {
            let _ = ShowWindow(hwnd, if value { SW_SHOWNA } else { SW_HIDE });
        }
    }
}
pub fn index(hwnd: HWND) -> usize {
    msg(hwnd, CB_GETCURSEL, 0, 0).max(0) as usize
}
pub fn select(hwnd: HWND, i: usize) {
    msg(hwnd, CB_SETCURSEL, i, 0);
}
pub fn add(hwnd: HWND, label: &str) {
    msg(hwnd, CB_ADDSTRING, 0, HSTRING::from(label).as_ptr() as isize);
}
pub fn checked(hwnd: HWND) -> bool {
    msg(hwnd, BM_GETCHECK, 0, 0) == 1
}
pub fn active(hwnd: HWND, on: bool) {
    unsafe {
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != on as isize {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, on as isize);
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}
pub fn meter(hwnd: HWND, level: f32) {
    let value = ((1.0 + level.max(0.001).log10() / 3.0).clamp(0., 1.) * 100.) as isize;
    unsafe {
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != value {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, value);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}
fn draw(item: &DRAWITEMSTRUCT) {
    let dc = item.hDC;
    let mut r = item.rcItem;
    let id = item.CtlID as i32;
    unsafe {
        let value = GetWindowLongPtrW(item.hwndItem, GWLP_USERDATA);
        if matches!(id, MIC_METER | SYSTEM_METER) {
            FillRect(dc, &r, brush(dc, 0x303441));
            r.right = r.left + ((r.right - r.left) * value as i32 / 100);
            FillRect(dc, &r, brush(dc, if value > 97 { 0xfc6875 } else { 0x4ad9a5 }));
            return;
        }
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let color = if disabled {
            0x1c1e27
        } else if item.itemState.0 & ODS_SELECTED.0 != 0 {
            0x4535a3
        } else if value != 0 && matches!(id, REC | LIVE) {
            ACTIVE
        } else if matches!(id, LIVE | UPDATE) || (id == PREVIEW && value == 0) {
            ACCENT
        } else if id == PREVIEW && value != 0 {
            0x3e356c
        } else {
            0x2a2d3b
        };
        if id == EMPTY {
            FillRect(
                dc,
                &r,
                brush(
                    dc,
                    if item.itemState.0 & ODS_SELECTED.0 != 0 {
                        FIELD
                    } else {
                        0x08090e
                    },
                ),
            );
            if let Ok(parent) = GetParent(item.hwndItem) {
                let icon = HICON(GetClassLongPtrW(parent, GCLP_HICON) as _);
                let size = (GetWindowLongPtrW(parent, GWLP_USERDATA) * 84 / 1000) as i32;
                let y = (r.bottom - size) / 2 - size / 4;
                if DrawIconEx(dc, (r.right - size) / 2, y, icon, size, size, 0, None, DI_NORMAL).is_ok() {
                    r.top += size;
                }
            }
        } else {
            FillRect(dc, &r, brush(dc, BG));
            let pen = SelectObject(dc, GetStockObject(NULL_PEN));
            let old = SelectObject(dc, HGDIOBJ(brush(dc, color).0));
            let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, 10, 10);
            SelectObject(dc, old);
            SelectObject(dc, pen);
        }
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(if disabled { 0x787f95 } else { INK }));
        let mut buf: Vec<_> = text(item.hwndItem).encode_utf16().collect();
        DrawTextW(
            dc,
            &mut buf,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let _ = DrawFocusRect(dc, &item.rcItem);
        }
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match message {
            // Windows runs its own message loop while an edge is dragged, and the
            // sizes posted meanwhile are lost. Lay out again when it ends.
            WM_COMMAND | WM_CLOSE | WM_SIZE | WM_EXITSIZEMOVE => {
                let code = match message {
                    WM_COMMAND => ACTION,
                    WM_SIZE | WM_EXITSIZEMOVE => RESIZE,
                    _ => EXIT,
                };
                let _ = PostMessageW(Some(hwnd), code, w, l);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                if l.0 != 0 {
                    let p = &mut *(l.0 as *mut MINMAXINFO);
                    let scale = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as i32;
                    if scale > 0 {
                        let mut r = RECT {
                            right: 960 * scale / 1000,
                            bottom: 562 * scale / 1000,
                            ..Default::default()
                        };
                        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, false, Default::default());
                        p.ptMinTrackSize = POINT {
                            x: r.right - r.left,
                            y: r.bottom - r.top,
                        };
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
                let dc = HDC(w.0 as _);
                let id = GetDlgCtrlID(HWND(l.0 as _));
                let bg = if matches!(message, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX) {
                    FIELD
                } else {
                    BG
                };
                let fg = match id {
                    BADGE => 0xb7a7ff,
                    STATUS => 0x65e3b8,
                    201..=299 => MUTED,
                    _ => INK,
                };
                SetTextColor(dc, rgb(fg));
                SetBkColor(dc, rgb(bg));
                LRESULT(brush(dc, bg).0 as isize)
            }
            WM_DRAWITEM => {
                if l.0 != 0 {
                    draw(&*(l.0 as *const DRAWITEMSTRUCT));
                }
                LRESULT(1)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, w, l),
        }
    }
}

pub struct Window {
    pub hwnd: HWND,
    pub surface: HWND,
    fonts: [HFONT; 3],
    scale: f32,
}
impl Window {
    pub fn new() -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let icon = CreateIconFromResourceEx(
                include_bytes!("../../docs/icon.png"),
                true,
                0x30000,
                64,
                64,
                LR_DEFAULTCOLOR,
            )
            .unwrap_or_default();
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: CLASS,
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: CreateSolidBrush(rgb(BG)),
                hIcon: icon,
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0, "Register studio window");
            let surface = WNDCLASSW {
                hInstance: instance,
                lpszClassName: SURFACE,
                lpfnWndProc: Some(surface_proc),
                hCursor: class.hCursor,
                ..Default::default()
            };
            ensure!(RegisterClassW(&surface) != 0, "Register preview window");
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let scale = (GetDpiForSystem() as f32 / 96.)
                .min((sw - 30) as f32 / 1120.)
                .min((sh - 95) as f32 / 680.)
                .max(0.78);
            let width = (1120. * scale) as i32;
            let height = (680. * scale) as i32;
            let hwnd = CreateWindowExW(
                Default::default(),
                CLASS,
                w!("Midulive   ·   Windows BETA"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                (sw - width) / 2,
                (sh - height) / 2 - 12,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )?;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (scale * 1000.).ceil() as isize);
            let dark = 1i32;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let surface = CreateWindowExW(
                Default::default(),
                SURFACE,
                None,
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(hwnd),
                None,
                Some(instance),
                None,
            )?;
            let font = |size: f32, weight: i32| {
                CreateFontW(
                    -(size * scale).round() as i32,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                )
            };
            Ok(Self {
                hwnd,
                surface,
                scale,
                fonts: [font(15., 400), font(14., 600), font(21., 700)],
            })
        }
    }
    pub fn get(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.hwnd), id).unwrap_or_default() }
    }
    pub fn px(&self, n: i32) -> i32 {
        (n as f32 * self.scale).round() as i32
    }
    pub fn size(&self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        (
            (r.right as f32 / self.scale) as i32,
            (r.bottom as f32 / self.scale) as i32,
        )
    }
    pub fn place(&self, id: i32, x: i32, y: i32, w: i32, h: i32) {
        let ctrl = if id == 0 { self.surface } else { self.get(id) };
        unsafe {
            let _ = MoveWindow(ctrl, self.px(x), self.px(y), self.px(w), self.px(h), true);
        }
    }
    fn create(&self, id: i32, class: PCWSTR, value: &str, style: WINDOW_STYLE, font: usize) -> Result<HWND> {
        unsafe {
            let child = CreateWindowExW(
                Default::default(),
                class,
                &HSTRING::from(value),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                1,
                1,
                Some(self.hwnd),
                Some(HMENU(id as usize as _)),
                None,
                None,
            )?;
            msg(child, WM_SETFONT, self.fonts[font].0 as usize, 0);
            Ok(child)
        }
    }
    pub fn label(&self, id: i32, value: &str, font: usize) -> Result<()> {
        // SS_CENTERIMAGE | SS_NOPREFIX | SS_ENDELLIPSIS
        self.create(id, w!("STATIC"), value, WINDOW_STYLE(0x4280), font)?;
        Ok(())
    }
    pub fn button(&self, id: i32, value: &str) -> Result<()> {
        let flags = if matches!(id, MIC_METER | SYSTEM_METER) {
            WS_DISABLED
        } else {
            WS_TABSTOP
        };
        self.create(
            id,
            w!("BUTTON"),
            value,
            WINDOW_STYLE(BS_OWNERDRAW as _) | flags,
            1,
        )?;
        Ok(())
    }
    pub fn toggle(&self, id: i32, value: &str, on: bool) -> Result<()> {
        let h = self.create(
            id,
            w!("BUTTON"),
            value,
            WINDOW_STYLE(BS_AUTOCHECKBOX as _) | WS_TABSTOP,
            0,
        )?;
        msg(h, BM_SETCHECK, on as usize, 0);
        Ok(())
    }
    pub fn combo(&self, id: i32, options: &[&str], selected: usize) -> Result<()> {
        let h = self.create(
            id,
            w!("COMBOBOX"),
            "",
            WINDOW_STYLE(CBS_DROPDOWNLIST as _) | WS_TABSTOP | WS_VSCROLL,
            0,
        )?;
        unsafe {
            let _ = SetWindowTheme(h, w!("DarkMode_CFD"), None);
        }
        for label in options {
            add(h, label);
        }
        select(h, selected);
        msg(h, CB_SETITEMHEIGHT, usize::MAX, self.px(23) as isize);
        Ok(())
    }
    pub fn input(&self, id: i32, hint: &str, secret: bool) -> Result<()> {
        let bits = ES_AUTOHSCROLL | if secret { ES_PASSWORD } else { 0 };
        let h = self.create(id, w!("EDIT"), "", WINDOW_STYLE(bits as _) | WS_TABSTOP, 0)?;
        let limit = if secret {
            crate::endpoint::MAX_KEY
        } else {
            crate::endpoint::MAX_SERVER
        };
        // Leave one extra character so oversize pasted values fail validation.
        msg(h, windows::Win32::UI::Controls::EM_SETLIMITTEXT, limit + 1, 0);
        msg(h, EM_SETMARGINS, 3, (self.px(6) * 0x10001) as isize);
        msg(h, EM_SETCUEBANNER, 1, HSTRING::from(hint).as_ptr() as isize);
        Ok(())
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            for f in self.fonts {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}
unsafe extern "system" fn surface_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}
