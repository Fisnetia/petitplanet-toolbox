// 单独隐藏界面元素：关闭根节点的 activeSelf，并将子树的 activeInHierarchy 缓存置 0
// 外部写入不会触发重绘，需要小幅修改主画布的 planeDistance 再还原
// 恢复时按父子关系重新计算缓存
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
const OFF_SELF: u64 = 0x46; // activeSelf
const OFF_CACHED: u64 = 0x47; // activeInHierarchy
const OFF_NAME: usize = 0x50;
// Transform
const OFF_PARENT: u64 = 0x88;
// Canvas
const OFF_CANVAS_MODE: u64 = 0x38; // 1 = Screen Space - Camera
const OFF_CANVAS_PLANE: u64 = 0x1E8; // planeDistance
const NUDGE: f32 = 0.05;
const UI_LAYER: i32 = 5;

/// (名称, 界面路径后缀)
pub const PARTS: [(&str, &str); 5] = [
    ("UID", "TopLayer/UIDpage(Clone)"),
    ("延迟", "EntrancePanel(Clone)/Top/TopLine1LeftBtn/MobileBtn/ping"),
    ("导航栏", "EntrancePanel(Clone)/Top/TopLine1Btn"),
    ("任务导览", "TrackingMainPanel(Clone)/Content/trans_content/TrackingPermanentPanel"),
    ("左下按钮", "EntrancePanel(Clone)/bottom_ui/Left"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PSt {
    NoGame,
    Idle,
    Searching,
    Ready,
    NotFound,
}

/// 根节点及其子树，自上而下排列
struct Target {
    root: u64,
    root_parent: u64,
    name: String,
    sub: Vec<(u64, u64)>,
}

fn read_u64(h: HANDLE, a: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if mem::read_bytes(h, a, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

fn read_byte(h: HANDLE, a: u64) -> Option<u8> {
    let mut b = [0u8; 1];
    if mem::read_bytes(h, a, &mut b) {
        Some(b[0])
    } else {
        None
    }
}

fn write_byte(h: HANDLE, a: u64, v: u8) -> bool {
    mem::write_bytes(h, a, &[v])
}

fn read_name(h: HANDLE, go: u64) -> Option<String> {
    let p = read_u64(h, go + OFF_NAME as u64)?;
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

struct Node {
    tr: u64,
    parent_go: u64,
    name: String,
    cached: u8,
}

struct Scan {
    targets: Vec<Option<Target>>,
    canvas: u64,
    canvas_vt: u64,
}

fn read_f32(h: HANDLE, a: u64) -> Option<f32> {
    mem::read_i32(h, a).map(|v| f32::from_bits(v as u32))
}

/// 扫描堆内存查找界面元素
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
            nodes.insert(g, Node { tr, parent_go: 0, name, cached: gb[OFF_CACHED as usize] });
            tr_go.insert(tr, g);
        }
        let mut kids: HashMap<u64, Vec<u64>> = HashMap::new();
        let keys: Vec<u64> = nodes.keys().copied().collect();
        for g in keys {
            let tr = nodes[&g].tr;
            if let Some(p) = read_u64(h, tr + OFF_PARENT) {
                if let Some(&pg) = tr_go.get(&p) {
                    nodes.get_mut(&g).unwrap().parent_go = pg;
                    kids.entry(pg).or_default().push(g);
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
        for (_, suffix) in PARTS.iter() {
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
            out.push(best.map(|root| {
                let mut sub = vec![(root, nodes[&root].parent_go)];
                let mut i = 0;
                while i < sub.len() && sub.len() < 2000 {
                    if let Some(c) = kids.get(&sub[i].0) {
                        for &k in c {
                            sub.push((k, sub[i].0));
                        }
                    }
                    i += 1;
                }
                Target { root, root_parent: nodes[&root].parent_go, name: nodes[&root].name.clone(), sub }
            }));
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
        Some(Scan { targets: out, canvas, canvas_vt })
    }
}

pub struct UiParts {
    pub st: PSt,
    pid: u32,
    go_vt: u64,
    /// 位掩码，顺序同 PARTS
    pub want: u32,
    /// 当前已隐藏的项
    pub applied: u32,
    targets: Vec<Option<Target>>,
    rx: Option<Receiver<Option<Scan>>>,
    canvas: u64,
    canvas_vt: u64,
    /// 待还原的 planeDistance
    nudged: Option<f32>,
    reshown: [u32; 5],
    since: Instant,
    pub found: u32,
}

impl UiParts {
    pub fn new(want: u32) -> UiParts {
        UiParts {
            st: PSt::NoGame,
            pid: 0,
            go_vt: 0,
            want,
            applied: 0,
            targets: (0..PARTS.len()).map(|_| None).collect(),
            rx: None,
            canvas: 0,
            canvas_vt: 0,
            nudged: None,
            reshown: [0; 5],
            since: Instant::now(),
            found: 0,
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

    fn search(&mut self, g: &GameRef) {
        if self.rx.is_some() || self.go_vt == 0 {
            return;
        }
        let (tx, rx) = channel();
        let (pid, vt) = (g.pid, self.go_vt);
        std::thread::spawn(move || {
            let _ = tx.send(scan(pid, vt));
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

    fn hide(h: HANDLE, t: &Target) {
        write_byte(h, t.root + OFF_SELF, 0);
        for &(g, _) in &t.sub {
            write_byte(h, g + OFF_CACHED, 0);
        }
    }

    /// 还原 activeSelf，自上而下重新计算 activeInHierarchy
    fn show(h: HANDLE, t: &Target) {
        write_byte(h, t.root + OFF_SELF, 1);
        let parent_on = if t.root_parent == 0 { 1 } else { read_byte(h, t.root_parent + OFF_CACHED).unwrap_or(1) };
        let mut on: HashMap<u64, u8> = HashMap::new();
        on.insert(t.root, (parent_on != 0) as u8);
        write_byte(h, t.root + OFF_CACHED, on[&t.root]);
        for &(g, p) in t.sub.iter().skip(1) {
            let me = read_byte(h, g + OFF_SELF).unwrap_or(1);
            let v = (me != 0 && on.get(&p).copied().unwrap_or(1) != 0) as u8;
            on.insert(g, v);
            write_byte(h, g + OFF_CACHED, v);
        }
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
                    let (t, cv, cvt) = match res {
                        Some(s) => (s.targets, s.canvas, s.canvas_vt),
                        None => (Vec::new(), 0, 0),
                    };
                    self.canvas = cv;
                    self.canvas_vt = cvt;
                    self.nudged = None;
                    self.found = 0;
                    self.targets = (0..PARTS.len()).map(|_| None).collect();
                    let mut names = Vec::new();
                    for (i, x) in t.into_iter().enumerate().take(PARTS.len()) {
                        if x.is_some() {
                            self.found |= 1 << i;
                            names.push(PARTS[i].0);
                        }
                        self.targets[i] = x;
                    }
                    self.applied = 0;
                    self.st = if self.found != 0 { PSt::Ready } else { PSt::NotFound };
                    ev.push(Ev::Log(if self.found != 0 {
                        format!("分开隐藏：找到 {}{}。", names.join("、"), if cv != 0 { "（主画布也找到了，改完立即生效）" } else { "（没找到主画布，要动一下才生效）" })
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
        // 游戏加载 25 秒后自动查找
        if self.want != 0 && self.st == PSt::Idle && auto_ok && self.since.elapsed() > Duration::from_secs(25) {
            self.search(&g);
        }
        if self.st != PSt::Ready {
            return ev;
        }
        let mut lost = false;
        let mut changed = false;
        for i in 0..PARTS.len() {
            let bit = 1u32 << i;
            let ok = match &self.targets[i] {
                Some(t) => self.valid(g.h, t),
                None => continue,
            };
            if !ok {
                // 对象已重建，重新查找
                self.targets[i] = None;
                self.applied &= !bit;
                self.found &= !bit;
                lost = true;
                continue;
            }
            let t = self.targets[i].as_ref().unwrap();
            if self.want & bit != 0 {
                let me = read_byte(g.h, t.root + OFF_SELF).unwrap_or(0);
                let cached = read_byte(g.h, t.root + OFF_CACHED).unwrap_or(0);
                if me != 0 || cached != 0 {
                    if self.applied & bit != 0 {
                        self.reshown[i] += 1;
                        if self.reshown[i] <= 3 {
                            ev.push(Ev::Log(format!("游戏把「{}」重新显示了，已再次隐藏。", PARTS[i].0)));
                        }
                    } else {
                        ev.push(Ev::Log(format!("隐藏「{}」。", PARTS[i].0)));
                    }
                    UiParts::hide(g.h, t);
                    changed = true;
                }
                self.applied |= bit;
            } else if self.applied & bit != 0 {
                UiParts::show(g.h, t);
                self.applied &= !bit;
                changed = true;
                ev.push(Ev::Log(format!("恢复「{}」。", PARTS[i].0)));
            }
        }
        if changed {
            self.nudge(g.h);
        }
        if lost {
            ev.push(Ev::Log("有几块界面被游戏重建了，重新查找。".to_string()));
            self.st = PSt::Idle;
            self.since = Instant::now() - Duration::from_secs(25);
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
                ev.push(Ev::Flash("正在查找这几块界面（十几秒），找到后自动隐藏".to_string()));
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
                for i in 0..PARTS.len() {
                    if self.applied & (1 << i) != 0 {
                        if let Some(t) = &self.targets[i] {
                            if self.valid(g.h, t) {
                                UiParts::show(g.h, t);
                                ev.push(Ev::Log(format!("恢复「{}」。", PARTS[i].0)));
                            }
                        }
                    }
                }
                self.applied = 0;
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
