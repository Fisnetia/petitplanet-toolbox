// 窗口、托盘和面板绘制
use crate::engine::{fps_text, Engine, Level, St, PRESETS};
use crate::gdip::{Align, Font, Gfx};
use crate::fov;
use crate::freecam::{FSt, FreeCam, KEYS, K_BACK, K_DOWN, K_FAR, K_FWD, K_LEFT, K_NEAR, K_RIGHT, K_UP};
use crate::padmode::{self, PadMode};
use crate::uicam::{CamSt, Ev, UiCam};
use std::sync::atomic::{AtomicBool, Ordering};
use crate::uiparts::{PSt, UiParts, GO_VT_RVA, PARTS};
use crate::util::{copy_wstr, w};
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey, MOD_NOREPEAT, VK_DOWN, VK_END, VK_F10, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    EndPaint, GdiFlush, GetDC, InvalidateRect, ReleaseDC, SelectObject, BITMAPINFO, DIB_RGB_COLORS, HDC,
    PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn class_name() -> String {
    format!("PetitPlanetFpsUnlockWnd{}", crate::util::dev_suffix())
}
pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_SHOW_PANEL: u32 = WM_APP + 2;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const WM_MOUSELEAVE_: u32 = 0x02A3;
const WM_DPICHANGED_: u32 = 0x02E0;
const WM_DWMCOLORCHANGED: u32 = 0x0320;
const TIMER_ID: usize = 1;
const HOTKEY_ID: i32 = 1;
const HOTKEY_FC: i32 = 2;
const HOTKEY_PAD: i32 = 4;
/// 仅在切换手柄模式时启用
const PAD_TIMER: usize = 5;
const FAST_TIMER: usize = 3;
const LOGICAL_W: f32 = 380.0;
const LOGICAL_H: f32 = 548.0;
const TABS: [&str; 4] = ["帧率", "拍照", "镜头", "手柄"];
const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;

#[derive(Clone, Copy)]
pub struct Theme {
    dark: bool,
    bg: u32,
    card: u32,
    card_hover: u32,
    border: u32,
    text: u32,
    sub: u32,
    accent: u32,
    on_accent: u32,
    seg_bg: u32,
    hover: u32,
    btn: u32,
    btn_hover: u32,
    btn_border: u32,
    green: u32,
    amber: u32,
    red: u32,
    blue: u32,
    gray: u32,
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}
fn with_alpha(c: u32, a: u32) -> u32 {
    (c & 0x00FF_FFFF) | (a << 24)
}
fn colorref(c: u32) -> u32 {
    let (r, g, b) = ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
    r | (g << 8) | (b << 16)
}

fn reg_dword(sub: &str, name: &str) -> Option<u32> {
    unsafe {
        let (s, n) = (w(sub), w(name));
        let mut v: u32 = 0;
        let mut sz: u32 = 4;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            s.as_ptr(),
            n.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as *mut c_void,
            &mut sz,
        );
        if r == 0 {
            Some(v)
        } else {
            None
        }
    }
}

fn reg_binary(sub: &str, name: &str) -> Option<Vec<u8>> {
    unsafe {
        let (s, n) = (w(sub), w(name));
        let mut buf = [0u8; 64];
        let mut sz: u32 = buf.len() as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            s.as_ptr(),
            n.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut sz,
        );
        if r == 0 {
            Some(buf[..sz as usize].to_vec())
        } else {
            None
        }
    }
}

fn system_dark() -> bool {
    reg_dword("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", "AppsUseLightTheme")
        .map(|v| v == 0)
        .unwrap_or(false)
}

fn make_theme(dark: bool) -> Theme {
    // 与 Windows 11 一致：深色模式用浅一档，浅色模式用深一档
    let accent = reg_binary("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent", "AccentPalette")
        .filter(|b| b.len() >= 32)
        .map(|b| {
            let i = (if dark { 1 } else { 4 }) * 4;
            argb(0xFF, b[i], b[i + 1], b[i + 2])
        })
        .unwrap_or(if dark { 0xFF60CDFF } else { 0xFF005FB8 });
    if dark {
        Theme {
            dark,
            bg: 0xFF202020,
            card: 0xFF2B2B2B,
            card_hover: 0xFF323232,
            border: 0xFF383838,
            text: 0xFFFFFFFF,
            sub: 0xFFABABAB,
            accent,
            on_accent: 0xFF000000,
            seg_bg: 0xFF1F1F1F,
            hover: 0xFF3A3A3A,
            btn: 0xFF2D2D2D,
            btn_hover: 0xFF383838,
            btn_border: 0xFF434343,
            green: 0xFF6CCB5F,
            amber: 0xFFFCE100,
            red: 0xFFFF99A4,
            blue: 0xFF60CDFF,
            gray: 0xFF9D9D9D,
        }
    } else {
        Theme {
            dark,
            bg: 0xFFF3F3F3,
            card: 0xFFFFFFFF,
            card_hover: 0xFFFAFAFA,
            border: 0xFFE5E5E5,
            text: 0xFF1B1B1B,
            sub: 0xFF616161,
            accent,
            on_accent: 0xFFFFFFFF,
            seg_bg: 0xFFF3F3F3,
            hover: 0xFFEAEAEA,
            btn: 0xFFFBFBFB,
            btn_hover: 0xFFF5F5F5,
            btn_border: 0xFFD6D6D6,
            green: 0xFF0F7B0F,
            amber: 0xFF9D5D00,
            red: 0xFFC42B1C,
            blue: 0xFF005FB8,
            gray: 0xFF6E6E6E,
        }
    }
}

/// 托盘菜单跟随深色模式（uxtheme 未公开接口）
unsafe fn set_menu_theme(dark: bool) {
    let lib = LoadLibraryW(w("uxtheme.dll").as_ptr());
    if lib.is_null() {
        return;
    }
    if let Some(f) = GetProcAddress(lib, 135usize as *const u8) {
        let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        set(if dark { 2 } else { 3 });
    }
    if let Some(f) = GetProcAddress(lib, 136usize as *const u8) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(f);
        flush();
    }
}

struct Fonts {
    title: Font,
    body: Font,
    small: Font,
    foot: Font,
    num: Font,
    num_cjk: Font,
    unit: Font,
    seg: Font,
    mono: Font,
    val: Font,
    btn: Font,
    tab: Font,
}

impl Fonts {
    fn new(s: f32) -> Fonts {
        let ui = ["Microsoft YaHei UI", "Microsoft YaHei", "Segoe UI"];
        Fonts {
            // ClearType 字形偏大，正文使用 9pt
            title: Font::new(&ui, 14.0 * s, true),
            body: Font::new(&ui, 12.0 * s, false),
            small: Font::new(&ui, 11.0 * s, false),
            foot: Font::new(&ui, 11.0 * s, false),
            num: Font::new(&["Segoe UI Variable Display", "Segoe UI"], 34.0 * s, true),
            num_cjk: Font::new(&ui, 26.0 * s, true),
            unit: Font::new(&["Segoe UI Variable Text", "Segoe UI"], 12.0 * s, false),
            seg: Font::new(&ui, 12.0 * s, false),
            mono: Font::new(&["Cascadia Mono", "Consolas"], 11.0 * s, false),
            val: Font::new(&ui, 12.0 * s, false),
            btn: Font::new(&ui, 12.0 * s, false),
            tab: Font::new(&ui, 13.0 * s, false),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Tab(usize),
    Seg(usize),
    Keep,
    Rescan,
    HideUi,
    FreeCam,
    FcRescan,
    Fov,
    FovBar,
    Pad,
    Part(usize),
    CamRescan,
    Log,
    Exit,
}

pub struct App {
    hwnd: HWND,
    hinst: HINSTANCE,
    eng: Engine,
    theme: Theme,
    dpi: u32,
    fonts: Fonts,
    hits: Vec<(Hit, [f32; 4])>,
    hover: Option<Hit>,
    tracking: bool,
    /// 正在拖动视野滑块
    drag: bool,
    big_icon: HICON,
    tray_icon: HICON,
    tip: String,
    visible: bool,
    exiting: bool,
    hide_hint_shown: bool,
    wm_taskbar: u32,
    flash: Option<(String, Instant)>,
    last_view: String,
    prof: Prof,
    tab: usize,
    cam: UiCam,
    parts: UiParts,
    fc: FreeCam,
    pad: PadMode,
    pad_timer: bool,
    kb_hook: HHOOK,
    fast_on: bool,
    hotkey_on: bool,
    hotkey_warned: bool,
    hook: HWINEVENTHOOK,
}

/// 调试：重绘统计
#[derive(Default)]
struct Prof {
    ticks: u32,
    tick_us: u128,
    paints: u32,
    paint_us: u128,
}

static mut APP: *mut App = null_mut();

fn app() -> Option<&'static mut App> {
    unsafe {
        let p = APP;
        if p.is_null() {
            None
        } else {
            Some(&mut *p)
        }
    }
}

fn xy(lp: LPARAM) -> (f32, f32) {
    ((lp & 0xFFFF) as u16 as i16 as f32, ((lp >> 16) & 0xFFFF) as u16 as i16 as f32)
}

impl App {
    fn make(hwnd: HWND, hinst: HINSTANCE, eng: Engine, theme: Theme, dpi: u32) -> App {
        let want = eng.cfg.hide_parts;
        let mut fc = FreeCam::new();
        (fc.fov.set_on, fc.fov.set_val) = (eng.cfg.fov_on, eng.cfg.fov);
        App {
            hwnd,
            hinst,
            eng,
            theme,
            dpi,
            fonts: Fonts::new(dpi as f32 / 96.0),
            hits: Vec::new(),
            hover: None,
            tracking: false,
            drag: false,
            big_icon: null_mut(),
            tray_icon: null_mut(),
            tip: String::new(),
            visible: false,
            exiting: false,
            hide_hint_shown: false,
            wm_taskbar: 0,
            flash: None,
            last_view: String::new(),
            prof: Prof::default(),
            tab: 0,
            cam: UiCam::new(),
            parts: UiParts::new(want),
            fc,
            pad: PadMode::new(),
            pad_timer: false,
            kb_hook: null_mut(),
            fast_on: false,
            hotkey_on: false,
            hotkey_warned: false,
            hook: null_mut(),
        }
    }

    /// 面板内容的指纹，未变化时跳过重绘
    fn view_key(&self) -> String {
        let e = &self.eng;
        let flash = matches!(&self.flash, Some((_, at)) if at.elapsed().as_secs() < 5);
        let c = &self.cam;
        format!(
            "{:?}|{}|{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{:?}|{}|{}|{}|{:?}|{}|{}|{}|{:?}|{}|{:?}|{}|{:?}|{}",
            e.state, e.status, e.live, e.rewrites, e.hint, e.cfg.fps, e.keep, e.pid, e.adapted, e.trusted,
            e.game_value, e.cfg.offset, flash, self.tab, c.st, c.hidden, c.want_hidden,
            c.resets, self.parts.st, self.parts.want, self.parts.applied, self.parts.found, self.fc.st, self.fc.on, self.fc.live,
            self.fov_text().0, self.pad.st, self.pad.mode
        )
    }

    /// 面板收起后释放工作集
    fn trim_memory(&self) {
        unsafe {
            EmptyWorkingSet(GetCurrentProcess());
        }
    }

    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn icon_px(&self) -> i32 {
        (40.0 * self.scale()).round() as i32
    }

    unsafe fn load_icons(&mut self) {
        for ic in [self.big_icon, self.tray_icon] {
            if !ic.is_null() {
                DestroyIcon(ic);
            }
        }
        let px = self.icon_px();
        let small = GetSystemMetricsForDpi(SM_CXSMICON, self.dpi);
        self.big_icon = LoadImageW(self.hinst, 1usize as *const u16, IMAGE_ICON, px, px, 0) as HICON;
        self.tray_icon = LoadImageW(self.hinst, 1usize as *const u16, IMAGE_ICON, small, small, 0) as HICON;
    }

    unsafe fn apply_dwm(&self) {
        if self.hwnd.is_null() {
            return;
        }
        let dark: i32 = self.theme.dark as i32;
        DwmSetWindowAttribute(self.hwnd, 20, &dark as *const i32 as *const c_void, 4);
        let cap = colorref(self.theme.bg);
        DwmSetWindowAttribute(self.hwnd, 35, &cap as *const u32 as *const c_void, 4);
        let txt = colorref(self.theme.text);
        DwmSetWindowAttribute(self.hwnd, 36, &txt as *const u32 as *const c_void, 4);
    }

    fn invalidate(&self) {
        if !self.hwnd.is_null() {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }

    fn nid(&self) -> NOTIFYICONDATAW {
        let mut n: NOTIFYICONDATAW = unsafe { zeroed() };
        n.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        n.hWnd = self.hwnd;
        n.uID = 1;
        n
    }

    fn tip_text(&self) -> String {
        let hidden = if self.cam.hidden { " · 界面已隐藏" } else { "" };
        format!("星布谷地工具箱 · {}{}", self.eng.status, hidden)
    }

    unsafe fn add_tray(&mut self) {
        let mut n = self.nid();
        n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        n.uCallbackMessage = WM_TRAY;
        n.hIcon = self.tray_icon;
        self.tip = self.tip_text();
        copy_wstr(&mut n.szTip, &self.tip);
        Shell_NotifyIconW(NIM_ADD, &n);
        n.Anonymous.uVersion = 4;
        Shell_NotifyIconW(NIM_SETVERSION, &n);
    }

    unsafe fn update_tray(&mut self) {
        let mut n = self.nid();
        n.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        n.hIcon = self.tray_icon;
        copy_wstr(&mut n.szTip, &self.tip);
        Shell_NotifyIconW(NIM_MODIFY, &n);
    }

    unsafe fn balloon(&self, title: &str, msg: &str) {
        let mut n = self.nid();
        n.uFlags = NIF_INFO;
        copy_wstr(&mut n.szInfoTitle, title);
        copy_wstr(&mut n.szInfo, msg);
        n.dwInfoFlags = NIIF_INFO;
        Shell_NotifyIconW(NIM_MODIFY, &n);
    }

    unsafe fn tray_menu(&mut self) {
        let m = CreatePopupMenu();
        let add = |flags: u32, id: usize, text: &str| {
            let t = w(text);
            AppendMenuW(m, flags, id, t.as_ptr());
        };
        add(MF_STRING, 1001, "打开面板");
        add(MF_STRING | if self.eng.keep { MF_CHECKED } else { MF_UNCHECKED }, 1002, "帧率解锁");
        add(MF_STRING, 1003, "重新查找帧率地址");
        add(MF_STRING | if self.cam.hidden { MF_CHECKED } else { MF_UNCHECKED }, 1006, "隐藏全部界面\tF10");
        add(MF_STRING | if self.fc.on { MF_CHECKED } else { MF_UNCHECKED }, 1007, "自由视角\tF9");
        add(MF_STRING | if self.pad.st == padmode::St::On { MF_CHECKED } else { MF_UNCHECKED }, 1008, "手柄模式\tF8");
        add(MF_STRING, 1004, "打开日志");
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING, 1005, "退出");
        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(self.hwnd);
        TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RIGHTALIGN, pt.x, pt.y, 0, self.hwnd, null());
        PostMessageW(self.hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
    }

    unsafe fn place(&self) {
        let s = self.scale();
        let mut r = RECT {
            left: 0,
            top: 0,
            right: (LOGICAL_W * s).round() as i32,
            bottom: (LOGICAL_H * s).round() as i32,
        };
        AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, self.dpi);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let mut wa: RECT = zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as *mut c_void, 0);
        let m = (12.0 * s) as i32;
        SetWindowPos(self.hwnd, null_mut(), wa.right - ww - m, wa.bottom - wh - m, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    unsafe fn show_panel(&mut self) {
        self.place();
        ShowWindow(self.hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(self.hwnd);
        self.visible = true;
        self.invalidate();
    }

    unsafe fn hide_panel(&mut self) {
        ShowWindow(self.hwnd, SW_HIDE);
        self.visible = false;
        if !self.hide_hint_shown {
            self.hide_hint_shown = true;
            self.balloon("已最小化到托盘", "单击托盘图标打开面板。");
        }
        self.trim_memory();
    }

    unsafe fn open_log(&self) {
        let args = format!("\"{}\"", self.eng.log_path());
        ShellExecuteW(
            self.hwnd,
            w("open").as_ptr(),
            w("notepad.exe").as_ptr(),
            w(&args).as_ptr(),
            null(),
            SW_SHOWNORMAL,
        );
    }

    unsafe fn exit(&mut self) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        KillTimer(self.hwnd, TIMER_ID);
        // 需在 engine 关闭句柄前恢复
        let ev = self.fc.restore(self.eng.game_ref());
        self.handle_events(ev, false);
        self.sync_fast(false);
        KillTimer(self.hwnd, PAD_TIMER);
        let ev = self.pad.restore(self.eng.game_ref());
        self.handle_events(ev, false);
        let ev = self.parts.restore_all(self.eng.game_ref());
        self.handle_events(ev, false);
        let ev = self.cam.restore(self.eng.game_ref());
        self.handle_events(ev, false);
        self.set_hotkey(false);
        if !self.hook.is_null() {
            UnhookWinEvent(self.hook);
            self.hook = null_mut();
        }
        self.eng.shutdown();
        Shell_NotifyIconW(NIM_DELETE, &self.nid());
        DestroyWindow(self.hwnd);
    }

    unsafe fn on_timer(&mut self) {
        let t0 = Instant::now();
        self.on_timer_inner();
        self.prof.ticks += 1;
        self.prof.tick_us += t0.elapsed().as_micros();
        if self.prof.ticks % 20 == 0 && !crate::util::mem_tag().is_empty() {
            crate::util::Logger::new(&crate::util::exe_dir()).write(&format!(
                "（统计：{} 次计时器共 {} 微秒，重画 {} 次共 {} 微秒）",
                self.prof.ticks, self.prof.tick_us, self.prof.paints, self.prof.paint_us
            ));
        }
    }

    unsafe fn on_timer_inner(&mut self) {
        self.eng.tick();
        for (t, m) in std::mem::take(&mut self.eng.notes) {
            if self.visible {
                self.flash = Some((format!("{} · {}", t, m), Instant::now()));
            } else {
                self.balloon(&t, &m);
            }
        }
        if self.eng.exit_requested {
            self.exit();
            return;
        }
        let g = self.eng.game_ref();
        let ev = self.cam.tick(g, self.eng.game_loaded());
        self.handle_events(ev, false);
        // 未知版本由 UICamera 推断虚表
        let go_vt = g.and_then(|g| if g.known_build { Some(g.base + GO_VT_RVA) } else { self.cam.go_vtable(g.h) });
        let ev = self.fc.tick(g, self.eng.game_loaded());
        self.handle_events(ev, false);
        let want_fast = self.fc.wants_timer();
        self.sync_fast(want_fast);
        let ev = self.parts.tick(g, go_vt, self.eng.game_loaded());
        self.handle_events(ev, false);
        let ev = self.pad.tick(g, self.eng.game_loaded());
        self.handle_events(ev, false);
        self.sync_pad_timer();
        self.update_hotkey();
        let tip = self.tip_text();
        if tip != self.tip {
            self.tip = tip;
            self.update_tray();
        }
        if self.visible {
            let key = self.view_key();
            if key != self.last_view {
                self.last_view = key;
                self.invalidate();
            }
        }
    }

    /// from_hotkey 时面板不可见，用提示音代替
    unsafe fn handle_events(&mut self, ev: Vec<Ev>, from_hotkey: bool) {
        for e in ev {
            match e {
                Ev::Log(m) => self.eng.log_line(&m),
                Ev::Flash(m) => {
                    if from_hotkey {
                        MessageBeep(MB_ICONWARNING);
                    }
                    if self.visible {
                        self.flash = Some((m, Instant::now()));
                    } else if !from_hotkey {
                        self.balloon("星布谷地工具箱", &m);
                    }
                }
            }
        }
    }

    unsafe fn toggle_ui(&mut self, from_hotkey: bool) {
        let ev = self.cam.toggle(self.eng.game_ref());
        self.handle_events(ev, from_hotkey);
        self.invalidate();
    }

    unsafe fn set_hotkey(&mut self, on: bool) {
        if on == self.hotkey_on {
            return;
        }
        let keys = [(HOTKEY_ID, VK_F10, "F10"), (HOTKEY_FC, VK_F9, "F9"), (HOTKEY_PAD, VK_F8, "F8")];
        if on {
            let taken: Vec<&str> = keys.iter().filter(|k| RegisterHotKey(self.hwnd, k.0, MOD_NOREPEAT, k.1 as u32) == 0).map(|k| k.2).collect();
            self.hotkey_on = true;
            if !taken.is_empty() && !self.hotkey_warned {
                self.hotkey_warned = true;
                self.eng.log_line(&format!("{} 被别的程序占用了，用不了这个快捷键（面板和托盘菜单里的开关还能用）。", taken.join("、")));
            }
        } else {
            for k in keys {
                UnregisterHotKey(self.hwnd, k.0);
            }
            self.hotkey_on = false;
        }
    }

    /// 仅在游戏位于前台时注册快捷键
    unsafe fn update_hotkey(&mut self) {
        let on = !self.exiting && self.eng.pid != 0 && crate::mem::is_foreground(self.eng.pid);
        GAME_FG.store(on, Ordering::Relaxed);
        if !on {
            KEYS.store(0, Ordering::Relaxed);
        }
        self.set_hotkey(on);
    }

    /// 自由视角开启时启用 60 Hz 定时器和键盘钩子
    unsafe fn sync_fast(&mut self, on: bool) {
        if on == self.fast_on {
            return;
        }
        self.fast_on = on;
        if on {
            SetTimer(self.hwnd, FAST_TIMER, 16, None);
            if self.kb_hook.is_null() {
                self.kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), self.hinst, 0);
            }
        } else {
            KillTimer(self.hwnd, FAST_TIMER);
            if !self.kb_hook.is_null() {
                UnhookWindowsHookEx(self.kb_hook);
                self.kb_hook = null_mut();
            }
            KEYS.store(0, Ordering::Relaxed);
        }
    }

    unsafe fn toggle_fc(&mut self, from_hotkey: bool) {
        let ev = self.fc.toggle(self.eng.game_ref());
        self.handle_events(ev, from_hotkey);
        let want_fast = self.fc.wants_timer();
        self.sync_fast(want_fast);
        self.invalidate();
    }

    unsafe fn toggle_pad(&mut self, from_hotkey: bool) {
        let ev = self.pad.toggle(self.eng.game_ref());
        self.handle_events(ev, from_hotkey);
        self.sync_pad_timer();
        self.invalidate();
    }

    unsafe fn sync_pad_timer(&mut self) {
        let on = self.pad.wants_timer();
        if on != self.pad_timer {
            self.pad_timer = on;
            if on {
                SetTimer(self.hwnd, PAD_TIMER, 15, None);
            } else {
                KillTimer(self.hwnd, PAD_TIMER);
            }
        }
    }

    unsafe fn set_fov(&mut self, on: bool, val: i32) {
        self.eng.cfg.fov_on = on;
        self.eng.cfg.fov = val;
        if !self.drag {
            self.eng.cfg.save();
        }
        let ev = self.fc.set_fov(on, val, self.eng.game_ref());
        self.handle_events(ev, false);
        self.invalidate();
    }

    /// 松开鼠标时才保存设置
    unsafe fn drag_fov(&mut self, x: f32) {
        let bar = match self.hits.iter().find(|(h, _)| *h == Hit::FovBar) {
            Some((_, r)) => *r,
            None => return,
        };
        let (x0, w) = fov_track(bar, self.scale());
        let v = fov_at((x - x0) / w);
        let f = &self.fc.fov;
        if !f.set_on || f.zoom.is_some() || f.set_val != v {
            self.set_fov(true, v);
        }
    }

    unsafe fn end_drag(&mut self) {
        if self.drag {
            self.drag = false;
            ReleaseCapture();
            self.eng.cfg.save();
            self.invalidate();
        }
    }

    unsafe fn click(&mut self, h: Hit) {
        match h {
            Hit::Tab(i) => {
                self.tab = i;
                self.invalidate();
            }
            Hit::Seg(i) => self.eng.set_fps(PRESETS[i]),
            Hit::Keep => {
                let k = !self.eng.keep;
                self.eng.set_keep(k);
            }
            Hit::Rescan => self.eng.rescan_manual(),
            Hit::HideUi => self.toggle_ui(false),
            Hit::FreeCam => self.toggle_fc(false),
            Hit::FcRescan => self.fc.rescan(self.eng.game_ref()),
            Hit::Fov => {
                let on = !self.fc.fov.set_on && self.fc.fov.zoom.is_none();
                self.set_fov(on, self.eng.cfg.fov);
            }
            Hit::Pad => self.toggle_pad(false),
            // 在鼠标按下和拖动时处理
            Hit::FovBar => {}
            Hit::Part(i) => {
                let on = self.eng.cfg.hide_parts & (1 << i) == 0;
                if on {
                    self.eng.cfg.hide_parts |= 1 << i;
                } else {
                    self.eng.cfg.hide_parts &= !(1 << i);
                }
                self.eng.cfg.save();
                let ev = self.parts.set(i, on, self.eng.game_ref());
                self.handle_events(ev, false);
            }
            Hit::CamRescan => {
                let ev = self.cam.rescan(self.eng.game_ref());
                self.handle_events(ev, false);
                self.parts.rescan(self.eng.game_ref());
            }
            Hit::Log => self.open_log(),
            Hit::Exit => {
                self.exit();
                return;
            }
        }
        self.on_timer();
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits
            .iter()
            .find(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
            .map(|(h, _)| *h)
    }

    unsafe fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER => {
                if wp == FAST_TIMER {
                    let in_front = GAME_FG.load(Ordering::Relaxed);
                    self.fc.move_tick(self.eng.game_ref(), in_front);
                } else if wp == PAD_TIMER {
                    let before = self.pad.st;
                    let ev = self.pad.fast_tick(self.eng.game_ref());
                    self.handle_events(ev, false);
                    self.sync_pad_timer();
                    if self.pad.st != before {
                        self.invalidate();
                    }
                } else {
                    self.on_timer();
                }
                Some(0)
            }
            WM_HOTKEY => {
                if wp as i32 == HOTKEY_ID {
                    self.toggle_ui(true);
                } else if wp as i32 == HOTKEY_FC {
                    self.toggle_fc(true);
                } else if wp as i32 == HOTKEY_PAD {
                    self.toggle_pad(true);
                }
                Some(0)
            }
            WM_PAINT => {
                self.paint();
                Some(0)
            }
            WM_ERASEBKGND => Some(1),
            WM_LBUTTONDOWN => {
                let (x, y) = xy(lp);
                if self.hit_at(x, y) == Some(Hit::FovBar) {
                    self.drag = true;
                    SetCapture(self.hwnd);
                    self.drag_fov(x);
                }
                Some(0)
            }
            WM_CAPTURECHANGED => {
                self.end_drag();
                Some(0)
            }
            WM_MOUSEMOVE => {
                if self.drag {
                    self.drag_fov(xy(lp).0);
                    return Some(0);
                }
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut t);
                    self.tracking = true;
                }
                let (x, y) = xy(lp);
                let h = self.hit_at(x, y);
                if h != self.hover {
                    self.hover = h;
                    self.invalidate();
                }
                Some(0)
            }
            WM_MOUSELEAVE_ => {
                self.tracking = false;
                if self.hover.is_some() {
                    self.hover = None;
                    self.invalidate();
                }
                Some(0)
            }
            WM_SETCURSOR => {
                if (lp & 0xFFFF) as u32 == HTCLIENT && self.hover.is_some() {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    return Some(1);
                }
                None
            }
            WM_LBUTTONUP => {
                let (x, y) = xy(lp);
                if self.drag {
                    self.end_drag();
                    return Some(0);
                }
                if let Some(h) = self.hit_at(x, y) {
                    self.click(h);
                }
                Some(0)
            }
            WM_CLOSE => {
                if self.exiting {
                    None
                } else {
                    self.hide_panel();
                    Some(0)
                }
            }
            WM_DPICHANGED_ => {
                self.dpi = (wp & 0xFFFF) as u32;
                let r = &*(lp as *const RECT);
                SetWindowPos(self.hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                self.fonts = Fonts::new(self.scale());
                self.load_icons();
                self.invalidate();
                Some(0)
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORCHANGED => {
                self.theme = make_theme(system_dark());
                set_menu_theme(self.theme.dark);
                self.apply_dwm();
                self.invalidate();
                None
            }
            WM_TRAY => {
                match (lp & 0xFFFF) as u32 {
                    NIN_SELECT | NIN_KEYSELECT => {
                        if self.visible {
                            self.hide_panel()
                        } else {
                            self.show_panel()
                        }
                    }
                    WM_CONTEXTMENU => self.tray_menu(),
                    NIN_BALLOONUSERCLICK => self.show_panel(),
                    _ => {}
                }
                Some(0)
            }
            WM_SHOW_PANEL => {
                self.show_panel();
                Some(0)
            }
            WM_COMMAND => {
                match (wp & 0xFFFF) as u32 {
                    1001 => self.show_panel(),
                    1002 => self.click(Hit::Keep),
                    1003 => self.click(Hit::Rescan),
                    1004 => self.open_log(),
                    1005 => self.exit(),
                    1006 => self.toggle_ui(false),
                    1007 => self.toggle_fc(false),
                    1008 => self.toggle_pad(false),
                    _ => {}
                }
                Some(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                Some(0)
            }
            m if m != 0 && m == self.wm_taskbar => {
                self.add_tray();
                Some(0)
            }
            _ => None,
        }
    }

    unsafe fn paint(&mut self) {
        let t0 = Instant::now();
        self.paint_inner();
        self.prof.paints += 1;
        self.prof.paint_us += t0.elapsed().as_micros();
    }

    unsafe fn paint_inner(&mut self) {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(self.hwnd, &mut ps);
        let mut rc: RECT = zeroed();
        GetClientRect(self.hwnd, &mut rc);
        let (cw, ch) = (rc.right, rc.bottom);
        if cw > 0 && ch > 0 {
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, cw, ch);
            let old = SelectObject(mem, bmp);
            self.render(mem, cw);
            BitBlt(hdc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
        }
        EndPaint(self.hwnd, &ps);
    }

    unsafe fn render(&mut self, hdc: HDC, width: i32) {
        {
            let g = Gfx::new(hdc);
            self.draw(&g, width as f32);
        }
        let s = self.scale();
        if !self.big_icon.is_null() {
            let sz = self.icon_px();
            DrawIconEx(hdc, (20.0 * s).round() as i32, (18.0 * s).round() as i32, self.big_icon, sz, sz, 0, null_mut(), DI_NORMAL);
        }
    }

    fn draw(&mut self, g: &Gfx, wpx: f32) {
        let s = self.scale();
        let px = |v: f32| v * s;
        let t = self.theme;
        let f = &self.fonts;
        let e = &self.eng;
        let hover = self.hover;
        let mut hits: Vec<(Hit, [f32; 4])> = Vec::new();

        g.clear(t.bg);
        let pad = px(20.0);
        let cw = wpx - 2.0 * pad;

        // 标题和状态
        g.text("星布谷地工具箱", &f.title, t.text, px(72.0), px(15.0), wpx - px(72.0) - pad, px(26.0), Align::Near);
        let lc = match e.level {
            Level::Ok => t.green,
            Level::Busy => t.blue,
            Level::Warn => t.amber,
            Level::Error => t.red,
            Level::Neutral => t.gray,
        };
        let tw = g.measure(&e.status, &f.small);
        let (qx, qy, qh) = (px(72.0), px(43.0), px(22.0));
        let qw = px(25.0) + tw;
        g.fill_round(with_alpha(lc, if t.dark { 0x30 } else { 0x20 }), qx, qy, qw, qh, qh / 2.0);
        g.fill_ellipse(lc, qx + px(9.0), qy + qh / 2.0 - px(3.5), px(7.0), px(7.0));
        g.text(&e.status, &f.small, lc, qx + px(19.0), qy, tw + px(4.0), qh, Align::Near);

        // 标签页
        let (ty, th) = (px(78.0), px(32.0));
        let mut tx = pad;
        for (i, name) in TABS.iter().enumerate() {
            let tbw = g.measure(name, &f.tab) + px(28.0);
            let sel = self.tab == i;
            if !sel && hover == Some(Hit::Tab(i)) {
                g.fill_round(t.hover, tx, ty, tbw, th - px(4.0), px(5.0));
            }
            g.text(name, &f.tab, if sel { t.text } else { t.sub }, tx, ty, tbw, th - px(4.0), Align::Center);
            if sel {
                let uw = px(16.0);
                g.fill_round(t.accent, tx + (tbw - uw) / 2.0, ty + th - px(4.0), uw, px(3.0), px(1.5));
            }
            hits.push((Hit::Tab(i), [tx, ty, tbw, th]));
            tx += tbw + px(4.0);
        }

        let top = px(120.0);
        if self.tab == 0 {
            self.draw_fps(g, &mut hits, pad, cw, top);
        } else if self.tab == 1 {
            self.draw_photo(g, &mut hits, pad, cw, top);
        }
        if self.tab == 2 {
            self.draw_cam(g, &mut hits, pad, cw, top);
        }
        if self.tab == 3 {
            self.draw_pad(g, &mut hits, pad, cw, top);
        }

        // 按钮
        let (yb, hb) = (px(476.0), px(32.0));
        let ctx = match self.tab {
            0 => Some((Hit::Rescan, "重新查找地址")),
            1 => Some((Hit::CamRescan, "重新查找界面")),
            2 => Some((Hit::FcRescan, "重新查找镜头")),
            _ => None,
        };
        let mut bx = pad;
        for (hit, label) in ctx.into_iter().chain([(Hit::Log, "打开日志")]) {
            let bw = g.measure(label, &f.btn) + px(22.0);
            button(g, &t, &f.btn, label, bx, yb, bw, hb, hover == Some(hit), px(5.0));
            hits.push((hit, [bx, yb, bw, hb]));
            bx += bw + px(8.0);
        }
        let ew = g.measure("退出", &f.btn) + px(28.0);
        let ex = pad + cw - ew;
        button(g, &t, &f.btn, "退出", ex, yb, ew, hb, hover == Some(Hit::Exit), px(5.0));
        hits.push((Hit::Exit, [ex, yb, ew, hb]));

        // 底部提示，临时消息显示 5 秒
        let foot = match &self.flash {
            Some((m, at)) if at.elapsed().as_secs() < 5 => m.clone(),
            _ => {
                if e.resident {
                    "关闭窗口时最小化到托盘 · 常驻模式".to_string()
                } else {
                    "关闭窗口时最小化到托盘 · 随游戏退出".to_string()
                }
            }
        };
        g.text(&foot, &f.foot, t.sub, pad, px(518.0), cw, px(20.0), Align::Center);

        self.hits = hits;
    }

    fn draw_fps(&self, g: &Gfx, hits: &mut Vec<(Hit, [f32; 4])>, pad: f32, cw: f32, top: f32) {
        let s = self.scale();
        let px = |v: f32| v * s;
        let t = self.theme;
        let f = &self.fonts;
        let e = &self.eng;
        let hover = self.hover;

        // 目标帧率
        let (ay, ah) = (top, px(140.0));
        card(g, &t, pad, ay, cw, ah, t.card, px(8.0));
        g.text("目标帧率", &f.small, t.sub, pad + px(16.0), ay + px(10.0), px(150.0), px(22.0), Align::Near);
        let live = match e.live {
            Some(-1) => "不限".to_string(),
            Some(v) => v.to_string(),
            None => "—".to_string(),
        };
        g.text(&format!("当前值 {}", live), &f.small, t.sub, pad, ay + px(10.0), cw - px(16.0), px(22.0), Align::Far);
        if e.cfg.fps < 0 {
            g.text("不限帧", &f.num_cjk, t.text, pad + px(14.0), ay + px(30.0), cw - px(28.0), px(54.0), Align::Near);
        } else {
            let ns = e.cfg.fps.to_string();
            g.text(&ns, &f.num, t.text, pad + px(12.0), ay + px(28.0), px(160.0), px(56.0), Align::Near);
            let nw = g.measure(&ns, &f.num);
            g.text("FPS", &f.unit, t.sub, pad + px(12.0) + nw + px(6.0), ay + px(48.0), px(60.0), px(30.0), Align::Near);
        }
        let (sx, sy, sw, sh) = (pad + px(16.0), ay + px(92.0), cw - px(32.0), px(34.0));
        g.fill_round(t.seg_bg, sx, sy, sw, sh, px(8.0));
        let segw = (sw - px(6.0)) / PRESETS.len() as f32;
        for (i, &p) in PRESETS.iter().enumerate() {
            let r = [sx + px(3.0) + segw * i as f32, sy + px(3.0), segw, sh - px(6.0)];
            let sel = e.cfg.fps == p;
            if sel {
                g.fill_round(t.accent, r[0], r[1], r[2], r[3], px(6.0));
            } else if hover == Some(Hit::Seg(i)) {
                g.fill_round(t.hover, r[0], r[1], r[2], r[3], px(6.0));
            }
            let label = if p < 0 { "不限".to_string() } else { p.to_string() };
            g.text(&label, &f.seg, if sel { t.on_accent } else { t.text }, r[0], r[1], r[2], r[3], Align::Center);
            hits.push((Hit::Seg(i), r));
        }

        // 开关或查找提示
        let (by, bh) = (ay + ah + px(12.0), px(68.0));
        let rescan = e.state == St::Rescan;
        let hk = !rescan && hover == Some(Hit::Keep);
        card(g, &t, pad, by, cw, bh, if hk { t.card_hover } else { t.card }, px(8.0));
        if rescan {
            g.text("正在查找帧率地址", &f.body, t.amber, pad + px(16.0), by + px(10.0), cw - px(32.0), px(24.0), Align::Near);
            g.text(&e.hint, &f.small, t.sub, pad + px(16.0), by + px(34.0), cw - px(32.0), px(22.0), Align::Near);
        } else {
            g.text("帧率解锁", &f.body, t.text, pad + px(16.0), by + px(10.0), px(200.0), px(24.0), Align::Near);
            let subt = if !e.keep {
                format!("已暂停 · 游戏设置 {} 帧", e.game_value)
            } else if e.state == St::Hold {
                format!("已生效 · 自动恢复 {} 次", e.rewrites)
            } else if e.pid == 0 {
                "等待游戏启动".to_string()
            } else if matches!(e.state, St::WaitGame | St::WaitModule) {
                "等待游戏加载".to_string()
            } else {
                "未生效".to_string()
            };
            g.text(&subt, &f.small, t.sub, pad + px(16.0), by + px(34.0), cw - px(90.0), px(22.0), Align::Near);
            toggle_switch(g, &t, pad + cw - px(56.0), by + (bh - px(20.0)) / 2.0, e.keep, s);
            hits.push((Hit::Keep, [pad, by, cw, bh]));
        }

        // 详细信息
        let file = if e.pid == 0 {
            "—"
        } else if e.adapted {
            "已适配新版本"
        } else if e.trusted {
            "已验证"
        } else if matches!(e.state, St::WaitGame | St::WaitModule) {
            "读取中"
        } else {
            "版本已变化"
        };
        let procs = if e.pid == 0 { "未运行".to_string() } else { format!("PetitPlanet · {}", e.pid) };
        let rows: [(&str, String, &Font); 3] = [
            ("帧率地址", format!("UnityPlayer.dll+0x{:X}", e.cfg.offset), &f.mono),
            ("引擎文件", file.to_string(), &f.val),
            ("游戏进程", procs, &f.val),
        ];
        info_card(g, &t, f, pad, by + bh + px(12.0), cw, s, 36.0, &rows);
    }

    fn draw_photo(&self, g: &Gfx, hits: &mut Vec<(Hit, [f32; 4])>, pad: f32, cw: f32, top: f32) {
        let s = self.scale();
        let px = |v: f32| v * s;
        let t = self.theme;
        let f = &self.fonts;
        let c = &self.cam;
        let p = &self.parts;
        let hover = self.hover;

        // 隐藏全部界面
        let (ay, ah) = (top, px(76.0));
        let hv = hover == Some(Hit::HideUi);
        card(g, &t, pad, ay, cw, ah, if hv { t.card_hover } else { t.card }, px(8.0));
        g.text("隐藏全部界面", &f.body, t.text, pad + px(16.0), ay + px(14.0), px(220.0), px(24.0), Align::Near);
        let (sub, sc) = if c.hidden {
            ("已隐藏 · 快捷键 F10", t.green)
        } else {
            match c.st {
                CamSt::Searching => ("正在查找界面摄像机", t.blue),
                CamSt::NotFound => ("未找到界面摄像机", t.amber),
                _ => ("快捷键 F10", t.sub),
            }
        };
        g.text(sub, &f.small, sc, pad + px(16.0), ay + px(40.0), cw - px(90.0), px(22.0), Align::Near);
        let on = c.hidden || (c.want_hidden && c.st == CamSt::Searching);
        toggle_switch(g, &t, pad + cw - px(56.0), ay + (ah - px(20.0)) / 2.0, on, s);
        hits.push((Hit::HideUi, [pad, ay, cw, ah]));

        // 单独隐藏
        let (by, hh, rh) = (ay + ah + px(12.0), px(36.0), px(34.0));
        let bh = hh + rh * PARTS.len() as f32;
        card(g, &t, pad, by, cw, bh, t.card, px(8.0));
        g.text("单独隐藏", &f.body, t.text, pad + px(16.0), by, px(120.0), hh, Align::Near);
        let n = p.found.count_ones();
        let found_text = format!("已找到 {}/{}", n, PARTS.len());
        let (ps, pc) = match p.st {
            PSt::NoGame => ("游戏未运行", t.sub),
            PSt::Idle if p.want != 0 => ("等待游戏加载", t.sub),
            PSt::Idle => ("未启用", t.sub),
            PSt::Searching => ("正在查找", t.blue),
            PSt::Ready => (found_text.as_str(), if n as usize == PARTS.len() { t.green } else { t.amber }),
            PSt::NotFound => ("未找到", t.amber),
        };
        g.text(ps, &f.small, pc, pad, by, cw - px(16.0), hh, Align::Far);
        for (i, (label, _)) in PARTS.iter().enumerate() {
            let bit = 1u32 << i;
            let ry = by + hh + rh * i as f32;
            if hover == Some(Hit::Part(i)) {
                g.fill_round(t.card_hover, pad + px(1.0), ry + px(1.0), cw - px(2.0), rh - px(2.0), px(4.0));
            }
            g.line(t.border, px(1.0), pad + px(16.0), ry, pad + cw - px(16.0), ry);
            let on = p.want & bit != 0;
            g.text(label, &f.val, t.text, pad + px(16.0), ry, px(150.0), rh, Align::Near);
            if on && p.st == PSt::Ready && p.found & bit == 0 {
                g.text("未找到", &f.small, t.amber, pad, ry, cw - px(68.0), rh, Align::Far);
            }
            toggle_switch(g, &t, pad + cw - px(56.0), ry + (rh - px(20.0)) / 2.0, on, s);
            hits.push((Hit::Part(i), [pad, ry, cw, rh]));
        }
    }
}

impl App {
    fn draw_cam(&self, g: &Gfx, hits: &mut Vec<(Hit, [f32; 4])>, pad: f32, cw: f32, top: f32) {
        let s = self.scale();
        let px = |v: f32| v * s;
        let t = self.theme;
        let f = &self.fonts;
        let c = &self.fc;
        let hover = self.hover;

        let (ay, ah) = (top, px(76.0));
        let hv = hover == Some(Hit::FreeCam);
        card(g, &t, pad, ay, cw, ah, if hv { t.card_hover } else { t.card }, px(8.0));
        g.text("自由视角", &f.body, t.text, pad + px(16.0), ay + px(14.0), px(220.0), px(24.0), Align::Near);
        let (sub, sc) = if c.on {
            ("已开启 · 快捷键 F9", t.green)
        } else {
            match c.st {
                FSt::Searching => ("正在查找镜头", t.blue),
                FSt::NotFound => ("未找到镜头 · 自动重试中", t.amber),
                _ => ("快捷键 F9", t.sub),
            }
        };
        g.text(sub, &f.small, sc, pad + px(16.0), ay + px(40.0), cw - px(90.0), px(22.0), Align::Near);
        toggle_switch(g, &t, pad + cw - px(56.0), ay + (ah - px(20.0)) / 2.0, c.on, s);
        hits.push((Hit::FreeCam, [pad, ay, cw, ah]));

        // 视野
        let (by, bh) = (ay + ah + px(12.0), px(80.0));
        let v = &c.fov;
        card(g, &t, pad, by, cw, bh, if hover == Some(Hit::Fov) { t.card_hover } else { t.card }, px(8.0));
        g.text("视野（FOV）", &f.body, t.text, pad + px(16.0), by + px(10.0), px(140.0), px(24.0), Align::Near);
        let (txt, tc) = self.fov_text();
        g.text(&txt, &f.small, tc, pad, by + px(10.0), cw - px(68.0), px(24.0), Align::Far);
        toggle_switch(g, &t, pad + cw - px(56.0), by + px(12.0), v.want().is_some(), s);
        let bar = [pad, by + px(38.0), cw, px(40.0)];
        let on = v.want().is_some();
        let val = v.want().unwrap_or(v.set_val as f32);
        slider(g, &t, fov_track(bar, s), bar[1] + px(16.0), (val - fov::MIN) / (fov::MAX - fov::MIN), on, hover == Some(Hit::FovBar) || self.drag, s);
        hits.push((Hit::FovBar, bar));
        hits.push((Hit::Fov, [pad, by, cw, px(38.0)]));

        let rows: [(&str, String, &Font); 5] = [
            ("转动", "鼠标".to_string(), &f.val),
            ("移动", "方向键".to_string(), &f.val),
            ("升降", "PageUp / PageDown".to_string(), &f.val),
            ("加速", "按住 Shift".to_string(), &f.val),
            ("变焦", "Home / End".to_string(), &f.val),
        ];
        let iy = by + bh + px(12.0);
        info_card(g, &t, f, pad, iy, cw, s, 32.0, &rows);
    }

    fn draw_pad(&self, g: &Gfx, hits: &mut Vec<(Hit, [f32; 4])>, pad: f32, cw: f32, top: f32) {
        use padmode::St as P;
        let s = self.scale();
        let px = |v: f32| v * s;
        let t = self.theme;
        let f = &self.fonts;
        let c = &self.pad;

        let (ay, ah) = (top, px(76.0));
        card(g, &t, pad, ay, cw, ah, if self.hover == Some(Hit::Pad) { t.card_hover } else { t.card }, px(8.0));
        g.text("手柄模式", &f.body, t.text, pad + px(16.0), ay + px(14.0), px(220.0), px(24.0), Align::Near);
        let (sub, sc) = match c.st {
            P::On => ("已开启 · 快捷键 F8", t.green),
            P::Arming => ("在游戏中按手柄任意键", t.blue),
            P::Returning => ("回到游戏移动鼠标，切回键鼠", t.blue),
            P::Unsupported => ("不可用，原因见日志", t.amber),
            P::Off | P::NoGame => ("快捷键 F8", t.sub),
        };
        g.text(sub, &f.small, sc, pad + px(16.0), ay + px(40.0), cw - px(90.0), px(22.0), Align::Near);
        toggle_switch(g, &t, pad + cw - px(56.0), ay + (ah - px(20.0)) / 2.0, matches!(c.st, P::On | P::Arming), s);
        hits.push((Hit::Pad, [pad, ay, cw, ah]));

        let rows: [(&str, String, &Font); 2] = [
            ("当前模式", if matches!(c.st, P::NoGame | P::Unsupported) { "—".to_string() } else { padmode::mode_name(c.mode).to_string() }, &f.val),
            ("说明", "实验功能，使用游戏未开放的手柄界面".to_string(), &f.val),
        ];
        info_card(g, &t, f, pad, ay + ah + px(12.0), cw, s, 36.0, &rows);
    }

    /// 状态文字和颜色
    fn fov_text(&self) -> (String, u32) {
        let (v, t) = (&self.fc.fov, &self.theme);
        match v.want() {
            None => ("游戏默认".to_string(), t.sub),
            Some(_) if v.unsupported => ("当前镜头不支持".to_string(), t.amber),
            Some(_) if v.failed => ("未生效".to_string(), t.amber),
            Some(x) if v.zoom.is_some() => (format!("变焦 {:.0}°", x), t.green),
            Some(x) => (format!("{:.0}°", x), t.green),
        }
    }
}

// 记录并拦截自由视角的按键
static GAME_FG: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && GAME_FG.load(Ordering::Relaxed) {
        let kb = &*(lp as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode;
        let bit = if vk == VK_UP as u32 {
            K_FWD
        } else if vk == VK_DOWN as u32 {
            K_BACK
        } else if vk == VK_LEFT as u32 {
            K_LEFT
        } else if vk == VK_RIGHT as u32 {
            K_RIGHT
        } else if vk == VK_PRIOR as u32 {
            K_UP
        } else if vk == VK_NEXT as u32 {
            K_DOWN
        } else if vk == VK_HOME as u32 {
            K_NEAR
        } else if vk == VK_END as u32 {
            K_FAR
        } else {
            0
        };
        if bit != 0 {
            let msg = wp as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                KEYS.fetch_or(bit, Ordering::Relaxed);
            } else {
                KEYS.fetch_and(!bit, Ordering::Relaxed);
            }
            return 1;
        }
    }
    CallNextHookEx(null_mut(), code, wp, lp)
}

/// Windows 11 风格的开关，x, y 为左上角
fn toggle_switch(g: &Gfx, t: &Theme, x: f32, y: f32, on: bool, s: f32) {
    let (kw, kh) = (40.0 * s, 20.0 * s);
    if on {
        g.fill_round(t.accent, x, y, kw, kh, kh / 2.0);
        let d = kh - 8.0 * s;
        g.fill_ellipse(t.on_accent, x + kw - 4.0 * s - d, y + 4.0 * s, d, d);
    } else {
        g.stroke_round(t.sub, s, x + 0.5, y + 0.5, kw - 1.0, kh - 1.0, kh / 2.0);
        let d = kh - 10.0 * s;
        g.fill_ellipse(t.sub, x + 5.0 * s, y + 5.0 * s, d, d);
    }
}

/// 滑块轨道的 (左端, 长度)
fn fov_track(bar: [f32; 4], s: f32) -> (f32, f32) {
    (bar[0] + 25.0 * s, bar[2] - 50.0 * s)
}

/// 滑块位置换算为整数角度
fn fov_at(p: f32) -> i32 {
    (fov::MIN + p.clamp(0.0, 1.0) * (fov::MAX - fov::MIN)).round() as i32
}

/// cy 为中线，p 取 0..1
#[allow(clippy::too_many_arguments)]
fn slider(g: &Gfx, t: &Theme, (x, w): (f32, f32), cy: f32, p: f32, on: bool, hot: bool, s: f32) {
    let (c, h, r) = (if on { t.accent } else { t.sub }, 4.0 * s, 9.0 * s);
    let k = x + w * p.clamp(0.0, 1.0);
    g.fill_round(t.seg_bg, x - r, cy - h / 2.0, w + 2.0 * r, h, h / 2.0);
    g.fill_round(c, x - r, cy - h / 2.0, k - x + r, h, h / 2.0);
    g.fill_ellipse(t.btn, k - r, cy - r, 2.0 * r, 2.0 * r);
    g.stroke_round(t.btn_border, 1.0, k - r, cy - r, 2.0 * r, 2.0 * r, r);
    let d = if hot { 6.0 } else { 5.0 } * s;
    g.fill_ellipse(c, k - d, cy - d, 2.0 * d, 2.0 * d);
}

/// 左侧名称，右侧值
#[allow(clippy::too_many_arguments)]
fn info_card(g: &Gfx, t: &Theme, f: &Fonts, x: f32, y: f32, w: f32, s: f32, row_h: f32, rows: &[(&str, String, &Font)]) {
    let rh = row_h * s;
    card(g, t, x, y, w, rh * rows.len() as f32, t.card, 8.0 * s);
    for (i, (label, val, font)) in rows.iter().enumerate() {
        let ry = y + rh * i as f32;
        if i > 0 {
            g.line(t.border, s, x + 16.0 * s, ry, x + w - 16.0 * s, ry);
        }
        g.text(label, &f.small, t.sub, x + 16.0 * s, ry, 100.0 * s, rh, Align::Near);
        g.text(val, font, t.text, x + 100.0 * s, ry, w - 116.0 * s, rh, Align::Far);
    }
}

#[allow(clippy::too_many_arguments)]
fn card(g: &Gfx, t: &Theme, x: f32, y: f32, w: f32, h: f32, fill: u32, r: f32) {
    g.fill_round(fill, x, y, w, h, r);
    g.stroke_round(t.border, 1.0, x + 0.5, y + 0.5, w - 1.0, h - 1.0, r);
}

#[allow(clippy::too_many_arguments)]
fn button(g: &Gfx, t: &Theme, f: &Font, label: &str, x: f32, y: f32, w: f32, h: f32, hover: bool, r: f32) {
    g.fill_round(if hover { t.btn_hover } else { t.btn }, x, y, w, h, r);
    g.stroke_round(t.btn_border, 1.0, x + 0.5, y + 0.5, w - 1.0, h - 1.0, r);
    g.text(label, f, t.text, x, y, w, h, Align::Center);
}

/// 前台窗口变化时更新快捷键
unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(a) = app() {
        a.update_hotkey();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(a) = app() {
        if a.hwnd == hwnd {
            if let Some(r) = a.handle(msg, wp, lp) {
                return r;
            }
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

pub fn run(resident: bool) -> Option<padmode::Linger> {
    unsafe {
        // 不加载输入法，减少内存占用
        windows_sys::Win32::UI::Input::Ime::ImmDisableTextFrameService(u32::MAX);
        windows_sys::Win32::UI::Input::Ime::ImmDisableIME(u32::MAX);
        crate::gdip::startup();
        let hinst = GetModuleHandleW(null());
        let cls = w(&class_name());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadIconW(hinst, 1usize as *const u16),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let title = w("星布谷地工具箱");
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            400,
            540,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        let dpi = GetDpiForWindow(hwnd).max(96);
        let theme = make_theme(system_dark());
        set_menu_theme(theme.dark);
        APP = Box::into_raw(Box::new(App::make(hwnd, hinst, Engine::new(resident), theme, dpi)));
        let a = &mut *APP;
        a.load_icons();
        a.apply_dwm();
        a.add_tray();
        a.wm_taskbar = RegisterWindowMessageW(w("TaskbarCreated").as_ptr());
        a.eng.log_start();
        a.hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        SetTimer(hwnd, TIMER_ID, 500, None);
        a.show_panel();

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let p = APP;
        APP = null_mut();
        let mut a = Box::from_raw(p);
        a.pad.linger()
    }
}

// 调试：将面板渲染为 BMP

pub fn snapshot(args: &[String]) {
    let out = args.first().cloned().unwrap_or_else(|| "snapshot.bmp".to_string());
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("dark");
    let kind = args.get(2).map(|s| s.as_str()).unwrap_or("hold");
    let scale: f32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1.25);
    unsafe {
        crate::gdip::startup();
        let hinst = GetModuleHandleW(null());
        let dpi = (96.0 * scale).round() as u32;
        let mut a = App::make(null_mut(), hinst, Engine::demo(kind), make_theme(mode == "dark"), dpi);
        a.load_icons();
        if kind.starts_with("cam") {
            a.tab = 2;
            a.fc = FreeCam::demo(FSt::Ready, kind != "cam");
            if kind == "cam-zoom" {
                a.fc.fov.zoom = Some(22.6);
            }
        }
        if kind.starts_with("pad") {
            a.tab = 3;
            a.pad = PadMode::demo(match kind {
                "pad-on" => padmode::St::On,
                "pad-arm" => padmode::St::Arming,
                "pad-none" => padmode::St::Unsupported,
                _ => padmode::St::Off,
            });
        }
        if kind.starts_with("photo") {
            a.tab = 1;
            a.cam = match kind {
                "photo-hidden" => UiCam::demo(CamSt::Ready, true),
                "photo-search" => {
                    let mut c = UiCam::demo(CamSt::Searching, false);
                    c.want_hidden = true;
                    c
                }
                "photo-none" => UiCam::demo(CamSt::NotFound, false),
                _ => UiCam::demo(CamSt::Ready, false),
            };
            a.parts = match kind {
                "photo-search" => UiParts::demo(PSt::Searching, 0b11111),
                "photo-hidden" => UiParts::demo(PSt::Ready, 0),
                "photo-none" => UiParts::demo(PSt::NotFound, 0b00010),
                _ => UiParts::demo(PSt::Ready, 0b10101),
            };
        }
        if let Some(h) = args.get(4) {
            a.hover = match h.as_str() {
                "seg" => Some(Hit::Seg(1)),
                "keep" => Some(Hit::Keep),
                "btn" => Some(Hit::Log),
                _ => None,
            };
        }
        let (wd, ht) = ((LOGICAL_W * scale).round() as i32, (LOGICAL_H * scale).round() as i32);
        let screen = GetDC(null_mut());
        let mem = CreateCompatibleDC(screen);
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = 40;
        bmi.bmiHeader.biWidth = wd;
        bmi.bmiHeader.biHeight = -ht;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut c_void = null_mut();
        let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(mem, dib);
        a.render(mem, wd);
        GdiFlush();
        let data = std::slice::from_raw_parts(bits as *const u8, (wd * ht * 4) as usize);
        let mut f = Vec::with_capacity(54 + data.len());
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&((54 + data.len()) as u32).to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&wd.to_le_bytes());
        f.extend_from_slice(&(-ht).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.extend_from_slice(&[0u8; 16]);
        f.extend_from_slice(data);
        let _ = std::fs::write(&out, f);
        SelectObject(mem, old);
        DeleteObject(dib);
        DeleteDC(mem);
        ReleaseDC(null_mut(), screen);
        let _ = fps_text(0);
        // 调试：PPF_HOLD 秒后退出，便于测量内存
        if let Some(secs) = std::env::var("PPF_HOLD").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(std::time::Duration::from_secs(secs));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_covers_the_whole_range() {
        assert_eq!(fov_at(-1.0), fov::MIN as i32);
        assert_eq!(fov_at(2.0), fov::MAX as i32);
        // 每个整数角度都可达
        let w = 290.0;
        let hit: std::collections::HashSet<i32> = (0..=290).map(|x| fov_at(x as f32 / w)).collect();
        assert!((fov::MIN as i32..=fov::MAX as i32).all(|d| hit.contains(&d)));
    }
}
