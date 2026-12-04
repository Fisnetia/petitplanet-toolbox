// 隐藏界面：UICamera 只渲染 UI 图层，将其 cullingMask 置 0，恢复时写回原值
// 对象表不可用时在后台线程扫描内存
use crate::mem;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{VirtualQueryEx, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

/// 已知版本（engine::DEFAULT_HASH）中 Camera 的虚表 RVA，其他版本按字段特征匹配
pub(crate) const CAMERA_VT_RVA: u64 = 0x1B07430;
// 偏移来自 Camera::Transfer 等序列化函数
const OFF_GO: u64 = 0x28; // Component::m_GameObject
const OFF_GO_NAME: u64 = 0x50; // GameObject 名称指针
const OFF_RECT: usize = 0x434; // Camera::m_NormalizedViewPortRect
pub(crate) const OFF_MASK: u64 = 0x444; // Camera::m_CullingMask
const OFF_NEAR: usize = 0x46C;
const OFF_FAR: usize = 0x470;
pub(crate) const SPAN: usize = 0x480;
const CAM_NAME: &[u8] = b"UICamera\0";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CamSt {
    NoGame,
    Idle,
    Searching,
    Ready,
    NotFound,
}

/// 游戏进程信息，由 engine 提供
#[derive(Clone, Copy)]
pub struct GameRef {
    pub h: HANDLE,
    pub pid: u32,
    pub base: u64,
    pub size: u64,
    pub known_build: bool,
}

pub enum Ev {
    Log(String),
    Flash(String),
}

struct Found {
    addr: u64,
    vt: u64,
    mask: u32,
    secs: f32,
}

pub struct UiCam {
    pub st: CamSt,
    pid: u32,
    addr: u64,
    vt: u64,
    orig: u32,
    pub hidden: bool,
    pub want_hidden: bool,
    pub resets: u32,
    /// 第二项：是否读到对象表
    rx: Option<Receiver<(Option<Found>, bool)>>,
    retry_at: Option<Instant>,
    since: Instant,
    auto_done: bool,
}

fn read_u64(h: HANDLE, a: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if mem::read_bytes(h, a, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

fn read_u32(h: HANDLE, a: u64) -> Option<u32> {
    mem::read_i32(h, a).map(|v| v as u32)
}

/// 所属 GameObject 名为 UICamera
fn is_ui_camera(h: HANDLE, cam: u64) -> bool {
    let go = match read_u64(h, cam + OFF_GO) {
        Some(g) if g > 0x10000 => g,
        _ => return false,
    };
    let np = match read_u64(h, go + OFF_GO_NAME) {
        Some(p) if p > 0x10000 => p,
        _ => return false,
    };
    let mut b = [0u8; 9];
    mem::read_bytes(h, np, &mut b) && b == CAM_NAME
}

fn f32at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// 按视口和裁剪面粗筛摄像机
pub(crate) fn looks_like_camera(b: &[u8], i: usize) -> bool {
    let r = [f32at(b, i + OFF_RECT), f32at(b, i + OFF_RECT + 4), f32at(b, i + OFF_RECT + 8), f32at(b, i + OFF_RECT + 12)];
    let (near, far) = (f32at(b, i + OFF_NEAR), f32at(b, i + OFF_FAR));
    r.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        && r[2] > 0.0
        && r[3] > 0.0
        && near.is_finite()
        && near > 0.0
        && near <= 100.0
        && far.is_finite()
        && far > near
        && far <= 1e8
}

/// UnityPlayer.dll 的 .rdata 范围
fn rdata_range(h: HANDLE, base: u64, size: u64) -> (u64, u64) {
    let mut hdr = vec![0u8; 0x1000];
    if mem::read_bytes(h, base, &mut hdr) {
        let pe = u32::from_le_bytes([hdr[0x3C], hdr[0x3D], hdr[0x3E], hdr[0x3F]]) as usize;
        if pe + 24 < hdr.len() {
            let n = u16::from_le_bytes([hdr[pe + 6], hdr[pe + 7]]) as usize;
            let opt = u16::from_le_bytes([hdr[pe + 20], hdr[pe + 21]]) as usize;
            for k in 0..n {
                let o = pe + 24 + opt + k * 40;
                if o + 40 > hdr.len() {
                    break;
                }
                if &hdr[o..o + 6] == b".rdata" {
                    let vs = u32::from_le_bytes([hdr[o + 8], hdr[o + 9], hdr[o + 10], hdr[o + 11]]) as u64;
                    let va = u32::from_le_bytes([hdr[o + 12], hdr[o + 13], hdr[o + 14], hdr[o + 15]]) as u64;
                    return (base + va, base + va + vs);
                }
            }
        }
    }
    (base, base + size)
}

/// 扫描堆内存查找 UICamera，使用只读句柄
fn scan(pid: u32, base: u64, size: u64, known: bool) -> Option<Found> {
    let t0 = Instant::now();
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        let h = OpenProcess(0x0010 | 0x0400, 0, pid); // VM_READ | QUERY_INFORMATION
        if h.is_null() {
            return None;
        }
        let (rlo, rhi) = rdata_range(h, base, size);
        let vt_known = if known { Some(base + CAMERA_VT_RVA) } else { None };
        let mut buf = vec![0u8; 8 << 20];
        let mut addr: u64 = 0;
        let mut found = None;
        'regions: while addr < 0x7FFF_FFFF_FFFF {
            let mut m: MEMORY_BASIC_INFORMATION = zeroed();
            if VirtualQueryEx(h, addr as *const c_void, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
                break;
            }
            let rb = m.BaseAddress as u64;
            let next = rb + m.RegionSize as u64;
            if next <= addr {
                break;
            }
            // Unity 对象位于已提交的私有可读写内存
            if m.State == 0x1000 && m.Type == 0x20000 && (m.Protect & 0xFF) == 0x04 {
                let mut start = rb;
                while start < next {
                    let len = ((next - start) as usize).min(buf.len());
                    if !mem::read_bytes(h, start, &mut buf[..len]) {
                        start += len as u64;
                        continue;
                    }
                    let last = start + len as u64 >= next;
                    let lim = if last { len.saturating_sub(8) } else { len.saturating_sub(SPAN) };
                    let mut i = 0;
                    while i <= lim {
                        let q = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap());
                        let hit = match vt_known {
                            Some(vt) => q == vt,
                            None => q >= rlo && q < rhi && i + SPAN <= len && looks_like_camera(&buf, i),
                        };
                        if hit {
                            let cam = start + i as u64;
                            if is_ui_camera(h, cam) {
                                if let Some(mask) = read_u32(h, cam + OFF_MASK) {
                                    if mask != 0 {
                                        found = Some(Found { addr: cam, vt: q, mask, secs: t0.elapsed().as_secs_f32() });
                                        break 'regions;
                                    }
                                }
                            }
                        }
                        i += 8;
                    }
                    if last {
                        break;
                    }
                    start += (if len > SPAN { len - SPAN } else { len }) as u64;
                }
            }
            addr = next;
        }
        CloseHandle(h);
        found
    }
}

impl UiCam {
    pub fn new() -> UiCam {
        UiCam {
            st: CamSt::NoGame,
            pid: 0,
            addr: 0,
            vt: 0,
            orig: 0,
            hidden: false,
            want_hidden: false,
            resets: 0,
            rx: None,
            since: Instant::now(),
            auto_done: false,
            retry_at: None,
        }
    }

    /// 截图用
    pub fn demo(st: CamSt, hidden: bool) -> UiCam {
        let mut c = UiCam::new();
        c.st = st;
        c.hidden = hidden;
        c
    }

    fn reset(&mut self, pid: u32) {
        *self = UiCam::new();
        self.pid = pid;
        self.st = if pid == 0 { CamSt::NoGame } else { CamSt::Idle };
    }

    /// 由 UICamera 所在对象得到 GameObject 虚表，用于未知版本
    pub fn go_vtable(&self, h: HANDLE) -> Option<u64> {
        if self.st != CamSt::Ready || !self.valid(h) {
            return None;
        }
        let go = read_u64(h, self.addr + OFF_GO)?;
        read_u64(h, go)
    }

    /// 场景切换后对象可能已销毁
    fn valid(&self, h: HANDLE) -> bool {
        self.addr != 0 && read_u64(h, self.addr) == Some(self.vt) && is_ui_camera(h, self.addr)
    }

    fn search(&mut self, g: &GameRef) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (pid, base, size, known) = (g.pid, g.base, g.size, g.known_build);
        std::thread::spawn(move || {
            // 优先读对象表，失败再扫描内存
            let res = match crate::scene::snapshot(pid, base, size, known) {
                Some(s) => (s.ui_camera.map(|(addr, vt, mask)| Found { addr, vt, mask, secs: s.secs }), true),
                None => (scan(pid, base, size, known), false),
            };
            let _ = tx.send(res);
        });
        self.rx = Some(rx);
        self.st = CamSt::Searching;
        self.addr = 0;
    }

    fn hide(&mut self, h: HANDLE, ev: &mut Vec<Ev>) {
        if let Some(m) = read_u32(h, self.addr + OFF_MASK) {
            if m != 0 {
                self.orig = m;
            }
        }
        if self.orig != 0 && mem::write_i32(h, self.addr + OFF_MASK, 0) {
            self.hidden = true;
            self.want_hidden = false;
            ev.push(Ev::Log(format!("隐藏游戏界面（UICamera 的图层 0x{:X} → 0）。", self.orig)));
        }
    }

    fn show(&mut self, h: HANDLE, ev: &mut Vec<Ev>) {
        if self.valid(h) {
            mem::write_i32(h, self.addr + OFF_MASK, self.orig as i32);
        }
        self.hidden = false;
        self.want_hidden = false;
        ev.push(Ev::Log("恢复游戏界面。".to_string()));
    }

    /// 每 0.5 秒调用，auto_ok 表示游戏已加载
    pub fn tick(&mut self, g: Option<GameRef>, auto_ok: bool) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                if self.st != CamSt::NoGame {
                    self.reset(0);
                }
                return ev;
            }
        };
        if g.pid != self.pid {
            self.reset(g.pid);
        }
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((res, fast)) => {
                    self.rx = None;
                    self.retry_at = if res.is_none() && fast { Some(Instant::now() + Duration::from_secs(15)) } else { None };
                    match res {
                        Some(f) => {
                            self.addr = f.addr;
                            self.vt = f.vt;
                            self.orig = f.mask;
                            self.st = CamSt::Ready;
                            ev.push(Ev::Log(format!("找到界面摄像机 UICamera（用时 {:.1} 秒）。", f.secs)));
                            if self.want_hidden {
                                self.hide(g.h, &mut ev);
                            }
                        }
                        None => {
                            self.st = CamSt::NotFound;
                            ev.push(Ev::Log("没找到界面摄像机 UICamera。".to_string()));
                            if self.want_hidden {
                                self.want_hidden = false;
                                ev.push(Ev::Flash("没找到界面摄像机 · 进入游戏后再试".to_string()));
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.st = CamSt::NotFound;
                }
            }
        }
        // 游戏加载 8 秒后自动查找，未找到时每 15 秒重试
        if self.st == CamSt::Idle && !self.auto_done && auto_ok && self.since.elapsed() > Duration::from_secs(8) {
            self.auto_done = true;
            self.search(&g);
        }
        if self.st == CamSt::NotFound && self.retry_at.map(|t| Instant::now() >= t).unwrap_or(false) {
            self.retry_at = None;
            self.search(&g);
        }
        // 隐藏期间保持为 0，摄像机重建后重新查找
        if self.hidden {
            if !self.valid(g.h) {
                self.hidden = false;
                self.want_hidden = true;
                ev.push(Ev::Log("界面摄像机变了（可能切换了场景），重新查找。".to_string()));
                self.search(&g);
            } else if let Some(v) = read_u32(g.h, self.addr + OFF_MASK) {
                if v != 0 {
                    self.orig = v;
                    mem::write_i32(g.h, self.addr + OFF_MASK, 0);
                    self.resets += 1;
                    ev.push(Ev::Log(format!("游戏把界面改回来了（图层 0x{:X}），已重新隐藏。", v)));
                }
            }
        }
        ev
    }

    pub fn toggle(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                ev.push(Ev::Flash("游戏没在运行".to_string()));
                return ev;
            }
        };
        if g.pid != self.pid {
            self.reset(g.pid);
        }
        if self.hidden {
            self.show(g.h, &mut ev);
            return ev;
        }
        match self.st {
            CamSt::Ready if self.valid(g.h) => self.hide(g.h, &mut ev),
            CamSt::Searching => {
                self.want_hidden = !self.want_hidden;
                if self.want_hidden {
                    ev.push(Ev::Flash("正在查找界面摄像机，找到后自动隐藏".to_string()));
                }
            }
            _ => {
                self.want_hidden = true;
                self.search(&g);
                ev.push(Ev::Flash("正在查找界面摄像机（十几秒），找到后自动隐藏".to_string()));
            }
        }
        ev
    }

    pub fn rescan(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        match g {
            None => ev.push(Ev::Flash("游戏没在运行".to_string())),
            Some(g) => {
                if g.pid != self.pid {
                    self.reset(g.pid);
                }
                if self.hidden {
                    self.show(g.h, &mut ev);
                }
                if self.st != CamSt::Searching {
                    ev.push(Ev::Log("手动重新查找界面摄像机。".to_string()));
                    self.search(&g);
                }
            }
        }
        ev
    }

    /// 退出前恢复
    pub fn restore(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        if let Some(g) = g {
            if self.hidden && g.pid == self.pid {
                self.show(g.h, &mut ev);
            }
        }
        ev
    }
}
