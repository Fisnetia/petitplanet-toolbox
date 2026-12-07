// 手柄模式：切换到游戏内置但未开放的 Joypad 控制模式
//
// InputManager 每帧执行：
//   autoChangeLayout 为 0 时返回（PC 版默认值）
//   touch 模式有输入时切换到 touch
//   当前模式有输入时返回
//   切换到任意有输入的模式
//
// 键鼠模式始终有输入，仅开启 autoChangeLayout 无法切换。将 touch 字段临时指向目标模式并开启
// autoChangeLayout，切换完成后还原。游戏需收到目标设备的输入才会切换。
use crate::mem;
use crate::uicam::{Ev, GameRef};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;

pub const TOUCH: i32 = 0;
pub const KBM: i32 = 1;
pub const PAD: i32 = 2;

// 国服 1.0.0 的 RVA，使用前校验
const LATE_UPDATE: u64 = 0xCB59650;
const LATE_UPDATE_HEAD: [u8; 14] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xB9, 0x55, 0x50, 0x00, 0x00];
/// mov reg, [rip+disp]，分别引用 GameManager、InputManager 和 IFix 表
const LOAD_GAME_MANAGER: u64 = 0xCB59718;
const LOAD_INPUT_MANAGER: u64 = 0xAFE9DBF;
const LOAD_HOTFIX: u64 = 0xCB59685;
/// 相关函数的 IFix 编号，被热更新后不可用
const HOTFIX_IDS: [u64; 6] = [0x504C, 0x5055, 0x5056, 0x505A, 0x5060, 0xB45B];

// InputManager
const IM_LIST: u64 = 0x40;
const IM_CURRENT: u64 = 0x58;
const IM_PAD: u64 = 0xA0;
const IM_FRONT: u64 = 0x120;
const IM_TYPE: u64 = 0x16C;
/// GameManager.autoChangeLayout
const GM_AUTO: u64 = 0x40;

const ARM_TIMEOUT: Duration = Duration::from_secs(60);
/// 切换后的观察时间
const SETTLE: Duration = Duration::from_millis(600);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum St {
    NoGame,
    Unsupported,
    Off,
    /// 等待手柄输入
    Arming,
    On,
    Returning,
}

pub struct Addrs {
    gm: u64,
    im: u64,
    /// 下标为模式类型：触屏 0、键鼠 1、手柄 2
    modes: [u64; 3],
}

fn q(h: HANDLE, a: u64) -> u64 {
    if a < 0x10000 {
        0
    } else {
        mem::read_bytes_u64(h, a).unwrap_or(0)
    }
}

/// 解析 mov reg, [rip+disp] 引用的地址
fn rip_load(h: HANDLE, at: u64) -> Option<u64> {
    let mut b = [0u8; 7];
    if mem::read_bytes(h, at, &mut b) && b[0] == 0x48 && b[1] == 0x8B && b[2] & 0xC7 == 0x05 {
        Some((at + 7).wrapping_add(i32::from_le_bytes(b[3..7].try_into().unwrap()) as i64 as u64))
    } else {
        None
    }
}

fn list_items(h: HANDLE, im: u64) -> Vec<(u64, i32)> {
    let list = q(h, im + IM_LIST);
    let (arr, n) = (q(h, list + 0x10), mem::read_i32(h, list + 0x18).unwrap_or(0));
    (0..n.clamp(0, 8) as u64).map(|i| q(h, arr + 0x20 + 8 * i)).map(|o| (o, mem::read_i32(h, o + 0x18).unwrap_or(-1))).collect()
}

fn locate(h: HANDLE) -> Result<Addrs, &'static str> {
    let (ga, _, _) = mem::find_module(h, "GameAssembly.dll").ok_or("没有 GameAssembly.dll")?;
    let mut head = [0u8; 14];
    if !mem::read_bytes(h, ga + LATE_UPDATE, &mut head) || head != LATE_UPDATE_HEAD {
        return Err("游戏版本不对");
    }
    let load = |a: u64| rip_load(h, ga + a).ok_or("游戏版本不对");
    let table = q(h, load(LOAD_HOTFIX)?);
    if table != 0 {
        let n = q(h, table + 0x18);
        if HOTFIX_IDS.iter().any(|&i| i < n && q(h, table + 0x20 + 8 * i) != 0) {
            return Err("官方热更新过输入部分");
        }
    }
    let gm = q(h, load(LOAD_GAME_MANAGER)?);
    let m = q(h, load(LOAD_INPUT_MANAGER)?);
    let im = q(h, q(h, q(h, q(h, q(h, m + 0x20) + 0x48) + 8) + 0x30));
    if gm == 0 || im == 0 {
        return Err("输入系统还没准备好");
    }
    let items = list_items(h, im);
    let modes = [0, KBM, PAD].map(|t| items.iter().find(|x| x.1 == t).map(|x| x.0).unwrap_or(0));
    let (cur, ty) = (q(h, im + IM_CURRENT), mem::read_i32(h, im + IM_TYPE).unwrap_or(-1));
    let front = q(h, im + IM_FRONT);
    let mut auto = [9u8];
    let ok = items.len() == 3
        && !modes.contains(&0)
        && q(h, im + IM_PAD) == modes[PAD as usize]
        && modes.contains(&front)
        && items.iter().any(|&(o, t)| o == cur && t == ty)
        && mem::read_bytes(h, gm + GM_AUTO, &mut auto)
        && auto[0] <= 1;
    if ok {
        Ok(Addrs { gm, im, modes })
    } else {
        Err("输入系统的数据不对")
    }
}

/// 游戏当前状态
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
    mode: i32,
    auto: bool,
    /// touch 字段指向的模式
    front: i32,
}

/// 开启时先改引用再开 autoChangeLayout，关闭时相反
#[derive(Clone, Copy, PartialEq, Debug)]
enum Do {
    Auto(bool),
    Front(i32),
}

/// 状态机，返回新状态和需要的写入
fn step(st: St, v: View, settling: bool) -> (St, Vec<Do>) {
    let clean = || {
        let mut d = Vec::new();
        if v.auto {
            d.push(Do::Auto(false));
        }
        if v.front != TOUCH {
            d.push(Do::Front(TOUCH));
        }
        d
    };
    let ask_for = |m: i32| {
        let mut d = Vec::new();
        if v.front != m {
            d.push(Do::Front(m));
        }
        if !v.auto {
            d.push(Do::Auto(true));
        }
        d
    };
    match st {
        St::Arming if v.mode == PAD => (St::On, clean()),
        St::Arming => (St::Arming, ask_for(PAD)),
        // 还原前已被切回，重试
        St::On if v.mode != PAD && settling => (St::Arming, Vec::new()),
        St::On if v.mode != PAD => (St::Off, clean()),
        St::Returning if v.mode != PAD => (St::Off, clean()),
        St::Returning => (St::Returning, ask_for(KBM)),
        s => (s, Vec::new()),
    }
}

impl Addrs {
    /// 重新登录后对象可能重建，失效时返回 None
    fn view(&self, h: HANDLE) -> Option<View> {
        if (0..3).any(|t| mem::read_i32(h, self.modes[t] + 0x18) != Some(t as i32)) || q(h, self.im + IM_PAD) != self.modes[PAD as usize] {
            return None;
        }
        let f = q(h, self.im + IM_FRONT);
        let front = self.modes.iter().position(|&m| m == f)? as i32;
        let mut auto = [0u8];
        if !mem::read_bytes(h, self.gm + GM_AUTO, &mut auto) || auto[0] > 1 {
            return None;
        }
        Some(View { mode: mem::read_i32(h, self.im + IM_TYPE)?, auto: auto[0] == 1, front })
    }

    fn apply(&self, h: HANDLE, d: &[Do]) {
        for x in d {
            match *x {
                Do::Auto(on) => mem::write_bytes(h, self.gm + GM_AUTO, &[on as u8]),
                Do::Front(m) => mem::write_bytes(h, self.im + IM_FRONT, &self.modes[m as usize].to_le_bytes()),
            };
        }
    }
}

/// 退出时未切回键鼠，在后台等待切换完成后还原
pub struct Linger {
    pid: u32,
    at: Addrs,
}

#[derive(PartialEq, Debug)]
enum End {
    Wait,
    Undo,
    /// 已被还原或对象失效
    Gone,
}

fn linger_step(v: Option<View>) -> End {
    match v {
        None => End::Gone,
        Some(v) if !v.auto && v.front == TOUCH => End::Gone,
        Some(v) if v.mode != PAD => End::Undo,
        Some(_) => End::Wait,
    }
}

impl Linger {
    pub fn wait(self) {
        let h = mem::open_game(self.pid);
        if h.is_null() {
            return;
        }
        loop {
            match linger_step(self.at.view(h)) {
                End::Wait => std::thread::sleep(Duration::from_millis(50)),
                End::Undo => {
                    self.at.apply(h, &UNDO);
                    crate::util::Logger::new(&crate::util::exe_dir()).write("已切回键鼠，手柄模式的改动已还原。");
                    break;
                }
                End::Gone => break,
            }
        }
        mem::close(h);
    }
}

/// 还原所有修改
const UNDO: [Do; 2] = [Do::Auto(false), Do::Front(TOUCH)];

pub struct PadMode {
    pub st: St,
    pub mode: i32,
    pid: u32,
    at: Option<Addrs>,
    since: Instant,
    last_err: String,
    next_try: Instant,
}

impl PadMode {
    pub fn new() -> PadMode {
        PadMode { st: St::NoGame, mode: -1, pid: 0, at: None, since: Instant::now(), last_err: String::new(), next_try: Instant::now() }
    }

    pub fn demo(st: St) -> PadMode {
        let mut p = PadMode::new();
        p.st = st;
        p.mode = if st == St::On { PAD } else { KBM };
        p
    }

    fn view(&self, h: HANDLE) -> Option<View> {
        self.at.as_ref()?.view(h)
    }

    fn apply(&self, h: HANDLE, d: &[Do]) {
        if let Some(a) = &self.at {
            a.apply(h, d);
        }
    }

    fn find(&mut self, h: HANDLE, ev: &mut Vec<Ev>) {
        match locate(h) {
            Ok(a) => {
                self.at = Some(a);
                self.last_err.clear();
                if let Some(v) = self.view(h) {
                    self.mode = v.mode;
                    self.st = if v.mode == PAD { St::On } else { St::Off };
                    ev.push(Ev::Log(format!("找到输入系统（手柄模式可用，当前模式 {}）。", mode_name(v.mode))));
                    // 上次未正常退出
                    if v.front != TOUCH || v.auto {
                        self.apply(h, &UNDO);
                        ev.push(Ev::Log("上次的手柄模式没有恢复干净，已恢复。".to_string()));
                    }
                }
            }
            Err(e) => {
                self.at = None;
                self.st = St::Unsupported;
                self.next_try = Instant::now() + Duration::from_secs(10);
                if e != self.last_err {
                    ev.push(Ev::Log(format!("手柄模式暂时用不了：{}。", e)));
                    self.last_err = e.to_string();
                }
            }
        }
    }

    /// 每 0.5 秒调用
    pub fn tick(&mut self, g: Option<GameRef>, loaded: bool) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                if self.st != St::NoGame {
                    *self = PadMode::new();
                }
                return ev;
            }
        };
        if g.pid != self.pid {
            *self = PadMode::new();
            self.pid = g.pid;
        }
        if !loaded {
            return ev;
        }
        if self.at.is_some() && self.view(g.h).is_none() {
            ev.push(Ev::Log("输入系统重建了，重新查找。".to_string()));
            self.at = None;
            self.next_try = Instant::now();
        }
        if self.at.is_none() {
            if Instant::now() >= self.next_try {
                self.find(g.h, &mut ev);
            }
            return ev;
        }
        ev.extend(self.fast_tick(Some(g)));
        ev
    }

    /// 切换过程中每 15 ms 调用
    pub fn fast_tick(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) if g.pid == self.pid => g,
            _ => return ev,
        };
        let v = match self.view(g.h) {
            Some(v) => v,
            None => return ev,
        };
        self.mode = v.mode;
        if self.st == St::Arming && v.mode != PAD && self.since.elapsed() > ARM_TIMEOUT {
            self.apply(g.h, &UNDO);
            self.st = St::Off;
            ev.push(Ev::Log("60 秒没有手柄输入，取消切换。".to_string()));
            ev.push(Ev::Flash("未检测到手柄输入".to_string()));
            return ev;
        }
        let (st, d) = step(self.st, v, self.since.elapsed() < SETTLE);
        self.apply(g.h, &d);
        if st != self.st {
            match (self.st, st) {
                (St::Arming, St::On) => ev.push(Ev::Log("已切到手柄模式。".to_string())),
                (St::On, St::Arming) => ev.push(Ev::Log("刚切过去就被游戏切回来了，再试。".to_string())),
                (St::Returning, _) => ev.push(Ev::Log(format!("已切回{}。", mode_name(v.mode)))),
                (St::On, _) => ev.push(Ev::Log(format!("游戏自己切回了{}。", mode_name(v.mode)))),
                _ => {}
            }
            // 重试时不重置超时
            if !(self.st == St::On && st == St::Arming) {
                self.since = Instant::now();
            }
            self.st = st;
        }
        ev
    }

    pub fn toggle(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) if g.pid == self.pid => g,
            _ => {
                ev.push(Ev::Flash("游戏未运行".to_string()));
                return ev;
            }
        };
        match self.st {
            St::Off | St::Returning => {
                self.st = St::Arming;
                self.since = Instant::now();
                ev.push(Ev::Log("准备切到手柄模式，等待手柄输入。".to_string()));
            }
            St::Arming => {
                self.apply(g.h, &UNDO);
                self.st = St::Off;
                ev.push(Ev::Log("取消切换手柄模式。".to_string()));
            }
            St::On => {
                self.st = St::Returning;
                self.since = Instant::now();
                ev.push(Ev::Log("准备切回键鼠。".to_string()));
            }
            St::NoGame | St::Unsupported => ev.push(Ev::Flash("手柄模式不可用".to_string())),
        }
        ev.extend(self.fast_tick(Some(g)));
        ev
    }

    /// 退出前切回键鼠并还原
    pub fn restore(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) if g.pid == self.pid && self.at.is_some() => g,
            _ => return ev,
        };
        match self.st {
            St::Arming => {
                self.apply(g.h, &UNDO);
                self.st = St::Off;
            }
            St::On | St::Returning => {
                self.st = St::Returning;
                let t = Instant::now();
                while self.st == St::Returning && t.elapsed() < Duration::from_millis(800) {
                    ev.extend(self.fast_tick(Some(g)));
                    std::thread::sleep(Duration::from_millis(15));
                }
                if self.st == St::Returning {
                    // 游戏在后台时收不到输入，由 Linger 继续等待
                    ev.push(Ev::Log("退出：还没切回键鼠，回到游戏移动鼠标后切换并还原。".to_string()));
                }
            }
            _ => {}
        }
        ev
    }

    /// 未切回键鼠时返回 Linger
    pub fn linger(&mut self) -> Option<Linger> {
        if self.st == St::Returning {
            self.at.take().map(|at| Linger { pid: self.pid, at })
        } else {
            None
        }
    }

    pub fn wants_timer(&self) -> bool {
        matches!(self.st, St::Arming | St::Returning) || (self.st == St::On && self.since.elapsed() < SETTLE)
    }
}

pub fn mode_name(m: i32) -> &'static str {
    match m {
        0 => "触屏",
        KBM => "键鼠",
        PAD => "手柄",
        _ => "—",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟 InputManager 的切换逻辑
    struct Game {
        mode: i32,
        auto: bool,
        front: i32,
        kbm: bool,
        pad: bool,
    }

    impl Game {
        fn new() -> Game {
            // 键鼠始终有输入
            Game { mode: KBM, auto: false, front: 0, kbm: true, pad: false }
        }

        fn active(&self, m: i32) -> bool {
            match m {
                KBM => self.kbm,
                PAD => self.pad,
                _ => false,
            }
        }

        fn frame(&mut self) {
            if !self.auto {
                return;
            }
            if self.mode != self.front && self.active(self.front) {
                self.mode = self.front;
            }
            if self.active(self.mode) {
                return;
            }
            if let Some(m) = [KBM, 0, PAD].into_iter().find(|&m| m != self.mode && self.active(m)) {
                self.mode = m;
            }
        }

        fn tool(&mut self, st: St, settling: bool) -> St {
            let (st, d) = step(st, View { mode: self.mode, auto: self.auto, front: self.front }, settling);
            for x in d {
                match x {
                    Do::Auto(on) => self.auto = on,
                    Do::Front(m) => self.front = m,
                }
            }
            st
        }

        fn clean(&self) -> bool {
            !self.auto && self.front == 0
        }
    }

    #[test]
    fn auto_switch_alone_is_not_enough() {
        let mut g = Game::new();
        g.auto = true;
        g.pad = true;
        (0..100).for_each(|_| g.frame());
        assert_eq!(g.mode, KBM);
    }

    #[test]
    fn goes_to_pad_stays_there_and_comes_back() {
        for every in 1..=4 {
            let mut g = Game::new();
            let mut st = St::Arming;
            // 无手柄输入
            for i in 0..50 {
                g.frame();
                if i % every == 0 {
                    st = g.tool(st, false);
                }
            }
            assert_eq!((st, g.mode), (St::Arming, KBM));
            // 按下 6 帧后松开
            g.pad = true;
            for i in 0..6 {
                g.frame();
                if i % every == 0 {
                    st = g.tool(st, true);
                }
            }
            g.pad = false;
            for _ in 0..200 {
                g.frame();
                st = g.tool(st, false);
            }
            assert_eq!((st, g.mode), (St::On, PAD), "每 {every} 帧看一次");
            assert!(g.clean(), "换好后要还原");
            // 键鼠输入不影响手柄模式
            g.kbm = true;
            (0..50).for_each(|_| g.frame());
            assert_eq!(g.mode, PAD);
            // 切回键鼠
            st = St::Returning;
            for _ in 0..10 {
                st = g.tool(st, false);
                g.frame();
            }
            assert_eq!((st, g.mode), (St::Off, KBM));
            assert!(g.clean());
        }
    }

    #[test]
    fn a_press_too_short_to_catch_is_retried() {
        let mut g = Game::new();
        let mut st = g.tool(St::Arming, false);
        // 仅按下一帧
        g.pad = true;
        g.frame();
        assert_eq!(g.mode, PAD);
        g.pad = false;
        g.frame();
        assert_eq!(g.mode, KBM);
        st = g.tool(st, true);
        assert_eq!(st, St::Arming);
        // 切换后立即被切回
        assert_eq!(step(St::On, View { mode: KBM, auto: false, front: TOUCH }, true).0, St::Arming);
        g.pad = true;
        for _ in 0..5 {
            g.frame();
            st = g.tool(st, true);
        }
        g.pad = false;
        (0..20).for_each(|_| g.frame());
        assert_eq!((st, g.mode), (St::On, PAD));
        assert!(g.clean());
    }

    #[test]
    fn returns_even_while_the_pad_is_held() {
        let mut g = Game::new();
        g.mode = PAD;
        g.pad = true;
        let mut st = St::Returning;
        for _ in 0..3 {
            st = g.tool(st, false);
            g.frame();
        }
        assert_eq!((st, g.mode), (St::Off, KBM));
        assert!(g.clean());
        (0..50).for_each(|_| g.frame());
        assert_eq!(g.mode, KBM);
    }

    #[test]
    fn returning_in_the_background_waits_for_the_mouse() {
        // 游戏在后台，无键鼠输入
        let mut g = Game::new();
        g.mode = PAD;
        g.kbm = false;
        let mut st = St::Returning;
        for _ in 0..50 {
            st = g.tool(st, false);
            g.frame();
        }
        assert_eq!((st, g.mode), (St::Returning, PAD));
        // 工具已退出，修改仍保留
        g.kbm = true;
        g.frame();
        assert_eq!(g.mode, KBM);
        g.pad = true;
        (0..20).for_each(|_| g.frame());
        assert_eq!(g.mode, KBM);
        // 工具未退出时还原
        st = g.tool(st, false);
        assert_eq!(st, St::Off);
        assert!(g.clean());
    }

    #[test]
    fn leaves_nothing_behind_after_exit() {
        // 退出时的残留状态
        let mut g = Game::new();
        (g.mode, g.kbm, g.auto, g.front) = (PAD, false, true, KBM);
        let look = |g: &Game| linger_step(Some(View { mode: g.mode, auto: g.auto, front: g.front }));
        for _ in 0..100 {
            g.frame();
            assert_eq!(look(&g), End::Wait);
        }
        // 恢复键鼠输入
        g.kbm = true;
        g.frame();
        assert_eq!(look(&g), End::Undo);
        (g.auto, g.front) = (false, TOUCH);
        assert_eq!(look(&g), End::Gone);
        // 还原后不再响应手柄
        (g.kbm, g.pad) = (false, true);
        (0..100).for_each(|_| g.frame());
        assert_eq!(g.mode, KBM);
        assert_eq!(linger_step(None), End::Gone);
    }

    #[test]
    fn idle_states_write_nothing() {
        let v = View { mode: KBM, auto: false, front: TOUCH };
        for s in [St::Off, St::NoGame, St::Unsupported] {
            assert_eq!(step(s, v, false), (s, vec![]));
        }
        assert_eq!(step(St::On, View { mode: PAD, ..v }, false), (St::On, vec![]));
    }
}
