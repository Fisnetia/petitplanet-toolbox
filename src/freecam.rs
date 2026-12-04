// 自由视角（Cinemachine）
//
// 游戏每帧更新当前镜头的跟随点，直接修改会被覆盖。改为将虚拟摄像机的 Follow / LookAt
// 指向电视购物镜头的两个点（很少使用），再移动这对点。关闭时还原引用和位置。
use crate::mem;
use crate::scene::{self, CamRig};
use crate::uicam::{Ev, GameRef};
use crate::uiparts::trs_entry;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Instant;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};

/// 按键位掩码，由键盘钩子更新
pub static KEYS: AtomicU32 = AtomicU32::new(0);
pub const K_FWD: u32 = 1;
pub const K_BACK: u32 = 2;
pub const K_LEFT: u32 = 4;
pub const K_RIGHT: u32 = 8;
pub const K_UP: u32 = 16;
pub const K_DOWN: u32 = 32;

/// Follow、LookAt 及其缓存的偏移
const SLOTS: [u64; 5] = [0x70, 0x88, 0xA8, 0xB0, 0x200];
const SPEED: f32 = 3.0; // m/s
const FAST: f32 = 4.0; // Shift 倍率

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FSt {
    NoGame,
    Idle,
    Searching,
    Ready,
    NotFound,
}

pub struct FreeCam {
    pub st: FSt,
    pub on: bool,
    /// 查找完成后自动开启
    want_on: bool,
    pid: u32,
    rig: Option<CamRig>,
    rx: Option<Receiver<Option<CamRig>>>,
    /// 已替换的引用：(地址, 原值)
    swapped: Vec<(u64, u64)>,
    /// 借用点的原始位置
    saved: Option<([u8; 12], [u8; 12])>,
    last: Instant,
    pub live: Option<&'static str>,
    pub reswaps: u32,
}

fn rd(h: HANDLE, a: u64) -> Option<u64> {
    mem::read_bytes_u64(h, a)
}

fn rf(h: HANDLE, a: u64) -> f32 {
    mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN)
}

fn entry_of(h: HANDLE, m: u64) -> Option<u64> {
    scene::go_of_managed_transform(h, m).and_then(|go| trs_entry(h, go))
}

impl FreeCam {
    pub fn new() -> FreeCam {
        FreeCam {
            st: FSt::NoGame,
            on: false,
            want_on: false,
            pid: 0,
            rig: None,
            rx: None,
            swapped: Vec::new(),
            saved: None,
            last: Instant::now(),
            live: None,
            reswaps: 0,
        }
    }

    pub fn demo(st: FSt, on: bool) -> FreeCam {
        let mut f = FreeCam::new();
        f.st = st;
        f.on = on;
        f.live = if on { Some("FreeLookRoot") } else { None };
        f
    }

    fn reset(&mut self, pid: u32) {
        *self = FreeCam::new();
        self.pid = pid;
        self.st = if pid == 0 { FSt::NoGame } else { FSt::Idle };
        KEYS.store(0, Ordering::Relaxed);
    }

    fn search(&mut self, g: &GameRef) {
        if self.rx.is_some() || !g.known_build {
            if !g.known_build {
                self.st = FSt::NotFound;
            }
            return;
        }
        let (tx, rx) = channel();
        let (pid, base, size) = (g.pid, g.base, g.size);
        std::thread::spawn(move || {
            let _ = tx.send(scene::camera_rig(pid, base, size));
        });
        self.rx = Some(rx);
        self.st = FSt::Searching;
    }

    /// 替换当前镜头的引用，被游戏改回时重新替换
    fn ensure_swaps(&mut self, h: HANDLE, ev: &mut Vec<Ev>) {
        let rig = match &self.rig {
            Some(r) => r,
            None => return,
        };
        self.live = None;
        for v in &rig.vcams {
            let enabled = rd(h, v.native + 0x30).map(|x| x as u8) == Some(1);
            if !enabled || rd(h, v.managed + 0x10) != Some(v.native) {
                continue;
            }
            self.live = Some(v.key);
            let f = rd(h, v.managed + 0x70).unwrap_or(0);
            let l = rd(h, v.managed + 0x88).unwrap_or(0);
            if f == rig.follow_m && l == rig.lookat_m {
                continue;
            }
            if f < 0x10000 || l < 0x10000 {
                continue;
            }
            // 首次开启时放到当前目标位置，避免画面跳变
            if self.saved.is_none() {
                if let (Some(fe), Some(le), Some(ofe), Some(ole)) =
                    (entry_of(h, f), entry_of(h, l), entry_of(h, rig.follow_m), entry_of(h, rig.lookat_m))
                {
                    let (mut a, mut b, mut fp, mut lp) = ([0u8; 12], [0u8; 12], [0u8; 12], [0u8; 12]);
                    if mem::read_bytes(h, ofe, &mut a) && mem::read_bytes(h, ole, &mut b) && mem::read_bytes(h, fe, &mut fp) && mem::read_bytes(h, le, &mut lp) {
                        self.saved = Some((a, b));
                        mem::write_bytes(h, ofe, &fp);
                        mem::write_bytes(h, ole, &lp);
                    }
                } else {
                    continue;
                }
            }
            let already = self.swapped.iter().any(|(a, _)| *a == v.managed + 0x70);
            for obj in std::iter::once(v.managed).chain(v.rigs.iter().copied()) {
                for off in SLOTS {
                    let addr = obj + off;
                    let cur = rd(h, addr).unwrap_or(0);
                    let new = if cur == f {
                        rig.follow_m
                    } else if cur == l {
                        rig.lookat_m
                    } else {
                        continue;
                    };
                    if !self.swapped.iter().any(|(a, _)| *a == addr) {
                        self.swapped.push((addr, cur));
                    }
                    mem::write_bytes(h, addr, &new.to_le_bytes());
                }
            }
            if already {
                self.reswaps += 1;
                if self.reswaps <= 3 {
                    ev.push(Ev::Log("游戏把镜头目标改回去了，已重新接管。".to_string()));
                }
            } else {
                ev.push(Ev::Log(format!("自由视角接管了镜头（{}）。", v.key)));
            }
        }
    }

    /// 还原引用和借用点
    fn release(&mut self, h: HANDLE) {
        if let Some(rig) = &self.rig {
            for (addr, orig) in self.swapped.drain(..) {
                let cur = rd(h, addr).unwrap_or(0);
                if cur == rig.follow_m || cur == rig.lookat_m {
                    mem::write_bytes(h, addr, &orig.to_le_bytes());
                }
            }
            if let Some((a, b)) = self.saved.take() {
                if let (Some(fe), Some(le)) = (entry_of(h, rig.follow_m), entry_of(h, rig.lookat_m)) {
                    mem::write_bytes(h, fe, &a);
                    mem::write_bytes(h, le, &b);
                }
            }
        }
        self.swapped.clear();
        self.saved = None;
        self.live = None;
        KEYS.store(0, Ordering::Relaxed);
    }

    /// 每 0.5 秒调用
    pub fn tick(&mut self, g: Option<GameRef>, auto_ok: bool) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                if self.st != FSt::NoGame {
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
                Ok(r) => {
                    self.rx = None;
                    self.st = if r.is_some() { FSt::Ready } else { FSt::NotFound };
                    ev.push(Ev::Log(if r.is_some() { "找到镜头结构（自由视角可用）。".to_string() } else { "没找到镜头结构，自由视角用不了。".to_string() }));
                    self.rig = r;
                    if self.want_on && self.st == FSt::Ready {
                        self.want_on = false;
                        self.on = true;
                        self.last = Instant::now();
                    } else if self.want_on {
                        self.want_on = false;
                        ev.push(Ev::Flash("没找到镜头结构，自由视角用不了".to_string()));
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.st = FSt::NotFound;
                }
            }
        }
        if self.st == FSt::Idle && auto_ok {
            self.search(&g);
        }
        if self.on && self.st == FSt::Ready {
            self.ensure_swaps(g.h, &mut ev);
        }
        ev
    }

    /// 每 16 ms 调用，移动借用点
    pub fn move_tick(&mut self, g: Option<GameRef>, game_in_front: bool) {
        let dt = self.last.elapsed().as_secs_f32().min(0.05);
        self.last = Instant::now();
        let (g, rig) = match (g, &self.rig) {
            (Some(g), Some(r)) if self.on && g.pid == self.pid => (g, r),
            _ => return,
        };
        let k = KEYS.load(Ordering::Relaxed);
        if k == 0 || !game_in_front {
            return;
        }
        // 主摄像机没有父级，本地旋转即世界旋转
        let ce = match trs_entry(g.h, rig.cam_go) {
            Some(e) => e,
            None => return,
        };
        let (qx, qy, qz, qw) = (rf(g.h, ce + 16), rf(g.h, ce + 20), rf(g.h, ce + 24), rf(g.h, ce + 28));
        let (fx, fz) = (2.0 * (qx * qz + qw * qy), 1.0 - 2.0 * (qx * qx + qy * qy));
        let n = (fx * fx + fz * fz).sqrt();
        if !n.is_finite() || n < 1e-4 {
            return;
        }
        let (fx, fz) = (fx / n, fz / n);
        let (rx, rz) = (fz, -fx);
        let axis = |pos: u32, neg: u32| (k & pos != 0) as i32 as f32 - (k & neg != 0) as i32 as f32;
        let (a_f, a_r, a_u) = (axis(K_FWD, K_BACK), axis(K_RIGHT, K_LEFT), axis(K_UP, K_DOWN));
        let fast = unsafe { GetAsyncKeyState(VK_SHIFT as i32) } < 0;
        let step = SPEED * if fast { FAST } else { 1.0 } * dt;
        let d = ((a_f * fx + a_r * rx) * step, a_u * step, (a_f * fz + a_r * rz) * step);
        for m in [rig.follow_m, rig.lookat_m] {
            if let Some(e) = entry_of(g.h, m) {
                let p = (rf(g.h, e) + d.0, rf(g.h, e + 4) + d.1, rf(g.h, e + 8) + d.2);
                if p.0.is_finite() && p.1.is_finite() && p.2.is_finite() {
                    let mut b = [0u8; 12];
                    b[0..4].copy_from_slice(&p.0.to_le_bytes());
                    b[4..8].copy_from_slice(&p.1.to_le_bytes());
                    b[8..12].copy_from_slice(&p.2.to_le_bytes());
                    mem::write_bytes(g.h, e, &b);
                }
            }
        }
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
        if self.on {
            self.release(g.h);
            self.on = false;
            ev.push(Ev::Log("关闭自由视角，镜头还给游戏。".to_string()));
            return ev;
        }
        match self.st {
            FSt::Ready => {
                self.on = true;
                self.last = Instant::now();
                self.ensure_swaps(g.h, &mut ev);
            }
            FSt::Searching => {
                self.want_on = !self.want_on;
            }
            _ => {
                self.want_on = true;
                self.search(&g);
                ev.push(Ev::Flash("正在查找镜头结构，找到后自动开启".to_string()));
            }
        }
        ev
    }

    pub fn rescan(&mut self, g: Option<GameRef>) {
        if let Some(g) = g {
            if g.pid == self.pid && self.rx.is_none() {
                if self.on {
                    self.release(g.h);
                    self.on = false;
                }
                self.rig = None;
                self.search(&g);
            }
        }
    }

    /// 退出前恢复
    pub fn restore(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        if let Some(g) = g {
            if self.on && g.pid == self.pid {
                self.release(g.h);
                self.on = false;
                ev.push(Ev::Log("退出：镜头还给游戏。".to_string()));
            }
        }
        ev
    }

    pub fn wants_timer(&self) -> bool {
        self.on
    }
}

