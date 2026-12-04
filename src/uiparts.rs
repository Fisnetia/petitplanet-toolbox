// 单独隐藏界面元素：将根节点缩放置 0，对象保持激活，按钮快捷键仍可用
// 缩放位于 TransformHierarchy 的 TRS 表，每项 48 字节
// 外部写入不会触发重绘，需要小幅修改主画布的 planeDistance 再还原
use crate::mem;
use crate::uicam::{Ev, GameRef};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{VirtualQueryEx, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

/// 已知版本中 GameObject 的虚表 RVA，其他版本由 UICamera 推断
pub const GO_VT_RVA: u64 = 0x1B04E50;
// GameObject
const OFF_COMPS: u64 = 0x30; // {类型, 组件指针}，每项 16 字节，第一个是 Transform
const OFF_LAYER: usize = 0x40;
const OFF_CACHED: usize = 0x47; // activeInHierarchy
const OFF_NAME: u64 = 0x50;
// Transform
const OFF_TR_HIER: u64 = 0x30; // TransformHierarchy*
const OFF_TR_INDEX: u64 = 0x38; // hierarchy 中的序号
const OFF_PARENT: u64 = 0x88; // 父 Transform
// TransformHierarchy
const OFF_HIER_TRS: u64 = 0x18;
const TRS_STRIDE: u64 = 48;
const TRS_SCALE: u64 = 32;
/// 隐藏时写入的缩放
const HIDDEN: f32 = 0.0;
/// 低于该值视为已隐藏
const HIDDEN_BELOW: f32 = 0.001;
// Canvas
const OFF_CANVAS_MODE: u64 = 0x38; // 1 = Screen Space - Camera
const OFF_CANVAS_PLANE: u64 = 0x1E8; // planeDistance
const NUDGE: f32 = 0.05;
const UI_LAYER: i32 = 5;

/// (名称, 界面路径后缀)，一项可对应多个对象
pub const PARTS: [(&str, &[&str]); 5] = [
    ("UID", &["TopLayer/UIDpage(Clone)"]),
    ("延迟", &["EntrancePanel(Clone)/Top/TopLine1LeftBtn/MobileBtn/ping"]),
    ("导航栏", &["EntrancePanel(Clone)/Top/TopLine1Btn"]),
    ("任务导览", &["TrackingMainPanel(Clone)/Content/trans_content/TrackingPermanentPanel"]),
    ("左下按钮", &["EntrancePanel(Clone)/bottom_ui/Left", "KeyMouseInput(Clone)/ShowMouse"]),
];

/// 展开为 (所属项, 路径)
pub fn slots() -> Vec<(usize, &'static str)> {
    let mut v = Vec::new();
    for (i, (_, paths)) in PARTS.iter().enumerate() {
        for p in paths.iter() {
            v.push((i, *p));
        }
    }
    v
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PSt {
    NoGame,
    Idle,
    Searching,
    Ready,
    NotFound,
}

/// orig 为隐藏前的缩放
struct Target {
    root: u64,
    name: String,
    orig: Option<[u8; 12]>,
}

fn read_u64(h: HANDLE, a: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if mem::read_bytes(h, a, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

fn read_f32(h: HANDLE, a: u64) -> Option<f32> {
    mem::read_i32(h, a).map(|v| f32::from_bits(v as u32))
}

fn f32at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn read_name(h: HANDLE, go: u64) -> Option<String> {
    let p = read_u64(h, go + OFF_NAME)?;
    if p < 0x10000 {
        return None;
    }
    let mut b = [0u8; 96];
    if !mem::read_bytes(h, p, &mut b) {
        return None;
    }
    let n = b.iter().position(|&c| c == 0)?;
    String::from_utf8(b[..n].to_vec()).ok()
}

/// 缩放的地址
fn scale_addr(h: HANDLE, go: u64) -> Option<u64> {
    trs_entry(h, go).map(|e| e + TRS_SCALE)
}

/// TRS 表中的地址。序号会变化，每次重新读取并校验
pub fn trs_entry(h: HANDLE, go: u64) -> Option<u64> {
    let arr = read_u64(h, go + OFF_COMPS)?;
    let tr = read_u64(h, arr + 8)?;
    let hier = read_u64(h, tr + OFF_TR_HIER)?;
    let idx = mem::read_i32(h, tr + OFF_TR_INDEX)?;
    if tr < 0x10000 || hier < 0x10000 || !(0..1_000_000).contains(&idx) {
        return None;
    }
    let trs = read_u64(h, hier + OFF_HIER_TRS)?;
    if trs < 0x10000 {
        return None;
    }
    let e = trs + idx as u64 * TRS_STRIDE;
    let mut b = [0u8; 48];
    if !mem::read_bytes(h, e, &mut b) {
        return None;
    }
    let n: f32 = (0..4).map(|k| f32at(&b, 16 + k * 4)).map(|v| v * v).sum();
    let s = f32at(&b, 32);
    if (n - 1.0).abs() < 0.01 && s.is_finite() && s.abs() < 1000.0 {
        Some(e)
    } else {
        None
    }
}

struct Node {
    parent_go: u64,
    name: String,
    cached: u8,
}

struct Scan {
    targets: Vec<Option<Target>>,
    canvas: u64,
    canvas_vt: u64,
    go_vt: u64,
    /// 来自对象表
    fast: bool,
}

/// 扫描堆内存查找界面元素，对象表不可用时使用
fn scan(pid: u32, go_vt: u64) -> Option<Scan> {
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut gos: Vec<u64> = Vec::new();
        let mut buf = vec![0u8; 8 << 20];
        let mut addr: u64 = 0;
        while addr < 0x7FFF_FFFF_FFFF {
            let mut m: MEMORY_BASIC_INFORMATION = zeroed();
            if VirtualQueryEx(h, addr as *const c_void, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
                break;
            }
            let rb = m.BaseAddress as u64;
            let next = rb + m.RegionSize as u64;
            if next <= addr {
                break;
            }
            if m.State == 0x1000 && m.Type == 0x20000 && (m.Protect & 0xFF) == 0x04 {
                let mut start = rb;
                while start < next {
                    let len = ((next - start) as usize).min(buf.len());
                    if mem::read_bytes(h, start, &mut buf[..len]) {
                        let mut i = 0;
                        while i + 8 <= len {
                            if u64::from_le_bytes(buf[i..i + 8].try_into().unwrap()) == go_vt {
                                gos.push(start + i as u64);
                            }
                            i += 8;
                        }
                    }
                    start += len as u64;
                }
            }
            addr = next;
        }
        drop(buf);

        let mut nodes: HashMap<u64, Node> = HashMap::new();
        let mut go_tr: HashMap<u64, u64> = HashMap::new();
        let mut tr_go: HashMap<u64, u64> = HashMap::new();
        let mut gb = [0u8; 0x58];
        for &g in &gos {
            if !mem::read_bytes(h, g, &mut gb) {
                continue;
            }
            if i32::from_le_bytes(gb[OFF_LAYER..OFF_LAYER + 4].try_into().unwrap()) != UI_LAYER {
                continue;
            }
            let c = OFF_COMPS as usize;
            let arr = u64::from_le_bytes(gb[c..c + 8].try_into().unwrap());
            let tr = match read_u64(h, arr + 8) {
                Some(t) if t > 0x10000 => t,
                _ => continue,
            };
            let name = read_name(h, g).unwrap_or_default();
            nodes.insert(g, Node { parent_go: 0, name, cached: gb[OFF_CACHED] });
            go_tr.insert(g, tr);
            tr_go.insert(tr, g);
        }
        for (&g, &tr) in &go_tr {
            if let Some(p) = read_u64(h, tr + OFF_PARENT) {
                if let Some(&pg) = tr_go.get(&p) {
                    nodes.get_mut(&g).unwrap().parent_go = pg;
                }
            }
        }

        let ends_with = |g: u64, suffix: &str| -> bool {
            let mut cur = g;
            for seg in suffix.rsplit('/') {
                match nodes.get(&cur) {
                    Some(n) if n.name == seg => cur = n.parent_go,
                    _ => return false,
                }
            }
            true
        };

        let mut out = Vec::new();
        for (_, suffix) in slots() {
            let last = suffix.rsplit('/').next().unwrap();
            let mut best: Option<u64> = None;
            for (&g, n) in &nodes {
                if n.name == last && ends_with(g, suffix) {
                    // 多个时取正在显示的
                    if best.is_none() || (n.cached == 1 && nodes[&best.unwrap()].cached != 1) {
                        best = Some(g);
                    }
                }
            }
            out.push(best.map(|root| Target { root, name: nodes[&root].name.clone(), orig: None }));
        }
        // 主画布
        let (mut canvas, mut canvas_vt) = (0u64, 0u64);
        for (&g, n) in &nodes {
            if n.name != "Canvas" || nodes.get(&n.parent_go).map(|p| p.name.as_str()) != Some("UIRoot") {
                continue;
            }
            let mut gb = [0u8; 0x40];
            if !mem::read_bytes(h, g, &mut gb) {
                continue;
            }
            let c = OFF_COMPS as usize;
            let arr = u64::from_le_bytes(gb[c..c + 8].try_into().unwrap());
            let cnt = u16::from_le_bytes([gb[0x3C], gb[0x3D]]) as u64;
            for k in 0..cnt.min(16) {
                let comp = match read_u64(h, arr + k * 16 + 8) {
                    Some(x) if x > 0x10000 => x,
                    _ => continue,
                };
                let mode = mem::read_i32(h, comp + OFF_CANVAS_MODE);
                let plane = read_f32(h, comp + OFF_CANVAS_PLANE).unwrap_or(0.0);
                if mode == Some(1) && plane.is_finite() && plane > 0.01 && plane < 10000.0 {
                    canvas = comp;
                    canvas_vt = read_u64(h, comp).unwrap_or(0);
                    break;
                }
            }
        }
        CloseHandle(h);
        Some(Scan { targets: out, canvas, canvas_vt, go_vt, fast: false })
    }
}

pub struct UiParts {
    pub st: PSt,
    pid: u32,
    go_vt: u64,
    /// 位掩码，顺序同 PARTS
    pub want: u32,
    /// 已隐藏的项，由 slot_applied 计算
    pub applied: u32,
    /// 已找到的项
    pub found: u32,
    slot_part: Vec<usize>,
    targets: Vec<Option<Target>>,
    slot_applied: u32,
    rx: Option<Receiver<Option<Scan>>>,
    canvas: u64,
    canvas_vt: u64,
    /// 待还原的 planeDistance
    nudged: Option<f32>,
    reshown: Vec<u32>,
    retry_at: Option<Instant>,
}

impl UiParts {
    pub fn new(want: u32) -> UiParts {
        let slot_part: Vec<usize> = slots().into_iter().map(|(i, _)| i).collect();
        let n = slot_part.len();
        UiParts {
            st: PSt::NoGame,
            pid: 0,
            go_vt: 0,
            want,
            applied: 0,
            found: 0,
            slot_part,
            targets: (0..n).map(|_| None).collect(),
            slot_applied: 0,
            rx: None,
            canvas: 0,
            canvas_vt: 0,
            nudged: None,
            reshown: vec![0; n],
            retry_at: None,
        }
    }

    pub fn demo(st: PSt, want: u32) -> UiParts {
        let mut p = UiParts::new(want);
        p.st = st;
        p.applied = if st == PSt::Ready { want } else { 0 };
        p.found = if st == PSt::Ready { 0b11111 } else { 0 };
        p
    }

    fn reset(&mut self, pid: u32) {
        let want = self.want;
        *self = UiParts::new(want);
        self.pid = pid;
        self.st = if pid == 0 { PSt::NoGame } else { PSt::Idle };
    }

    /// 由槽状态更新 found / applied
    fn sync_bits(&mut self) {
        self.found = 0;
        self.applied = 0;
        for (j, &p) in self.slot_part.iter().enumerate() {
            if self.targets[j].is_some() {
                self.found |= 1 << p;
            }
            if self.slot_applied & (1 << j) != 0 {
                self.applied |= 1 << p;
            }
        }
    }

    fn search(&mut self, g: &GameRef) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (pid, vt, base, size, known) = (g.pid, self.go_vt, g.base, g.size, g.known_build);
        std::thread::spawn(move || {
            // 优先读对象表，失败再扫描内存
            let fast = crate::scene::snapshot(pid, base, size, known).map(|s| Scan {
                targets: s.parts.into_iter().map(|p| p.map(|(root, name)| Target { root, name, orig: None })).collect(),
                canvas: s.canvas.map(|c| c.0).unwrap_or(0),
                canvas_vt: s.canvas.map(|c| c.1).unwrap_or(0),
                go_vt: s.go_vt,
                fast: true,
            });
            let res = match fast {
                Some(s) => Some(s),
                None if vt != 0 => scan(pid, vt),
                None => None,
            };
            let _ = tx.send(res);
        });
        self.rx = Some(rx);
        self.st = PSt::Searching;
    }

    fn canvas_ok(&self, h: HANDLE) -> bool {
        self.canvas != 0 && read_u64(h, self.canvas) == Some(self.canvas_vt)
    }

    /// 修改 planeDistance 触发重绘，下次 tick 还原
    fn nudge(&mut self, h: HANDLE) {
        if self.nudged.is_some() || !self.canvas_ok(h) {
            return;
        }
        if let Some(v) = read_f32(h, self.canvas + OFF_CANVAS_PLANE) {
            if v.is_finite() && v > 0.01 && v < 10000.0 && mem::write_bytes(h, self.canvas + OFF_CANVAS_PLANE, &(v + NUDGE).to_le_bytes()) {
                self.nudged = Some(v);
            }
        }
    }

    fn unnudge(&mut self, h: HANDLE) {
        if let Some(v) = self.nudged.take() {
            if self.canvas_ok(h) {
                mem::write_bytes(h, self.canvas + OFF_CANVAS_PLANE, &v.to_le_bytes());
            }
        }
    }

    /// 切换场景后界面可能被重建
    fn valid(&self, h: HANDLE, t: &Target) -> bool {
        read_u64(h, t.root) == Some(self.go_vt) && read_name(h, t.root).as_deref() == Some(t.name.as_str())
    }

    /// 每 0.5 秒调用，go_vt 未知时为 None
    pub fn tick(&mut self, g: Option<GameRef>, go_vt: Option<u64>, auto_ok: bool) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                if self.st != PSt::NoGame {
                    self.reset(0);
                }
                return ev;
            }
        };
        if g.pid != self.pid {
            self.reset(g.pid);
        }
        if let Some(v) = go_vt {
            self.go_vt = v;
        }
        self.unnudge(g.h);
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.rx = None;
                    let (mut t, cv, cvt, fast) = match res {
                        Some(s) => {
                            if s.go_vt != 0 {
                                self.go_vt = s.go_vt;
                            }
                            (s.targets, s.canvas, s.canvas_vt, s.fast)
                        }
                        None => (Vec::new(), 0, 0, false),
                    };
                    // 同一对象保留之前记录的缩放
                    for (j, x) in t.iter_mut().enumerate() {
                        if let (Some(new), Some(Some(old))) = (x.as_mut(), self.targets.get(j)) {
                            if new.root == old.root {
                                new.orig = old.orig;
                            }
                        }
                    }
                    self.canvas = cv;
                    self.canvas_vt = cvt;
                    self.nudged = None;
                    let n = self.slot_part.len();
                    self.targets = (0..n).map(|_| None).collect();
                    let mut found_slots = 0u32;
                    for (j, x) in t.into_iter().enumerate().take(n) {
                        if x.is_some() {
                            found_slots |= 1 << j;
                        }
                        self.targets[j] = x;
                    }
                    self.slot_applied &= found_slots;
                    self.sync_bits();
                    let names: Vec<&str> = (0..PARTS.len()).filter(|i| self.found & (1 << i) != 0).map(|i| PARTS[i].0).collect();
                    self.st = if self.found != 0 { PSt::Ready } else { PSt::NotFound };
                    // 未找全时 5 秒后重试
                    let missing = (0..n).any(|j| self.targets[j].is_none() && self.want & (1 << self.slot_part[j]) != 0);
                    self.retry_at = if fast && missing { Some(Instant::now() + Duration::from_secs(5)) } else { None };
                    ev.push(Ev::Log(if self.found != 0 {
                        format!(
                            "分开隐藏：找到 {}{}。",
                            names.join("、"),
                            if cv != 0 { "（主画布也找到了，改完立即生效）" } else { "（没找到主画布，要动一下才生效）" }
                        )
                    } else {
                        "分开隐藏：没找到这几块界面（可能不在主界面）。".to_string()
                    }));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.st = PSt::NotFound;
                }
            }
        }
        // 游戏加载后开始查找
        if self.want != 0 && self.st == PSt::Idle && auto_ok {
            self.search(&g);
        }
        if self.want != 0 && self.rx.is_none() && self.retry_at.map(|t| Instant::now() >= t).unwrap_or(false) {
            self.retry_at = None;
            self.search(&g);
        }
        if self.st != PSt::Ready {
            return ev;
        }
        let mut lost = false;
        let mut changed = false;
        let (mut logged_hide, mut logged_show, mut logged_back) = (0u32, 0u32, 0u32);
        for j in 0..self.slot_part.len() {
            let part = self.slot_part[j];
            let (bit, sbit) = (1u32 << part, 1u32 << j);
            let ok = match &self.targets[j] {
                Some(t) => self.valid(g.h, t),
                None => continue,
            };
            if !ok {
                // 对象已重建，重新查找
                self.targets[j] = None;
                self.slot_applied &= !sbit;
                lost = true;
                continue;
            }
            let t = self.targets[j].as_mut().unwrap();
            let sa = match scale_addr(g.h, t.root) {
                Some(a) => a,
                None => continue,
            };
            if self.want & bit != 0 {
                let mut cur = [0u8; 12];
                if !mem::read_bytes(g.h, sa, &mut cur) {
                    continue;
                }
                if t.orig.is_none() && f32at(&cur, 0).abs() <= HIDDEN_BELOW {
                    // 上次未正常退出，原始缩放按 1 处理
                    let mut one = [0u8; 12];
                    for k in 0..3 {
                        one[k * 4..k * 4 + 4].copy_from_slice(&1.0f32.to_le_bytes());
                    }
                    t.orig = Some(one);
                }
                if f32at(&cur, 0).abs() > HIDDEN_BELOW {
                    // 记录当前缩放后隐藏
                    if self.slot_applied & sbit != 0 {
                        self.reshown[j] += 1;
                        if self.reshown[j] <= 3 && logged_back & bit == 0 {
                            logged_back |= bit;
                            ev.push(Ev::Log(format!("游戏把「{}」改回来了，已再次隐藏。", PARTS[part].0)));
                        }
                    } else if logged_hide & bit == 0 {
                        logged_hide |= bit;
                        ev.push(Ev::Log(format!("隐藏「{}」。", PARTS[part].0)));
                    }
                    t.orig = Some(cur);
                    let mut tiny = [0u8; 12];
                    for k in 0..3 {
                        tiny[k * 4..k * 4 + 4].copy_from_slice(&HIDDEN.to_le_bytes());
                    }
                    mem::write_bytes(g.h, sa, &tiny);
                    changed = true;
                }
                self.slot_applied |= sbit;
            } else if self.slot_applied & sbit != 0 {
                if let Some(o) = t.orig {
                    mem::write_bytes(g.h, sa, &o);
                }
                self.slot_applied &= !sbit;
                changed = true;
                if logged_show & bit == 0 {
                    logged_show |= bit;
                    ev.push(Ev::Log(format!("恢复「{}」。", PARTS[part].0)));
                }
            }
        }
        self.sync_bits();
        if changed {
            self.nudge(g.h);
        }
        if lost {
            ev.push(Ev::Log("有几块界面被游戏重建了，重新查找。".to_string()));
            self.st = PSt::Idle;
            if self.want != 0 {
                self.search(&g);
            }
        }
        ev
    }

    pub fn set(&mut self, i: usize, on: bool, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        if on {
            self.want |= 1 << i;
        } else {
            self.want &= !(1 << i);
        }
        if let Some(g) = g {
            if on && matches!(self.st, PSt::Idle | PSt::NotFound) {
                self.search(&g);
                ev.push(Ev::Flash("正在查找这几块界面，找到后自动隐藏".to_string()));
            }
        }
        ev
    }

    pub fn rescan(&mut self, g: Option<GameRef>) {
        if let Some(g) = g {
            if g.pid == self.pid && self.rx.is_none() {
                self.restore_all(Some(g));
                self.search(&g);
            }
        }
    }

    /// 退出前恢复
    pub fn restore_all(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        if let Some(g) = g {
            if g.pid == self.pid {
                let mut logged = 0u32;
                for j in 0..self.slot_part.len() {
                    if self.slot_applied & (1 << j) == 0 {
                        continue;
                    }
                    let part = self.slot_part[j];
                    if let Some(t) = &self.targets[j] {
                        if self.valid(g.h, t) {
                            if let (Some(sa), Some(o)) = (scale_addr(g.h, t.root), t.orig) {
                                mem::write_bytes(g.h, sa, &o);
                                if logged & (1 << part) == 0 {
                                    logged |= 1 << part;
                                    ev.push(Ev::Log(format!("恢复「{}」。", PARTS[part].0)));
                                }
                            }
                        }
                    }
                }
                self.slot_applied = 0;
                self.sync_bits();
                // 退出前没有下一次 tick，在这里还原
                self.unnudge(g.h);
                if !ev.is_empty() {
                    self.nudge(g.h);
                    std::thread::sleep(Duration::from_millis(150));
                    self.unnudge(g.h);
                }
            }
        }
        ev
    }
}