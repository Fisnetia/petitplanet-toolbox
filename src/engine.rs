// 状态机：等待游戏 -> 定位 UnityPlayer.dll -> 确认地址 -> 保持帧率
use crate::mem::{self, FlipTracker};
use crate::util::{exe_dir, sha256_file, Logger};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, HANDLE};

/// -1 为不限帧
pub const PRESETS: [i32; 6] = [60, 90, 120, 144, 165, -1];
const GAME_EXE: &str = "PetitPlanet.exe";
const DEFAULT_OFFSET: u64 = 0x1E01E60;
pub const DEFAULT_HASH: &str ="0FEAD3335C0F4041B8919B5432FE4D29805CB246E0546FC8E610F7158CCA0157";

pub fn fps_text(f: i32) -> String {
    if f < 0 {
        "不限帧".to_string()
    } else {
        format!("{} 帧", f)
    }
}

pub struct Config {
    pub fps: i32,
    pub offset: u64,
    pub hash: String,
    /// 位掩码，顺序同 uiparts::PARTS
    pub hide_parts: u32,
    pub fov_on: bool,
    pub fov: i32,
    path: Option<PathBuf>,
}

fn json_value<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let k = format!("\"{}\"", key);
    let i = s.find(&k)? + k.len();
    let rest = &s[i..];
    let c = rest.find(':')?;
    Some(rest[c + 1..].trim_start())
}
fn json_str(s: &str, key: &str) -> Option<String> {
    let v = json_value(s, key)?.strip_prefix('"')?;
    Some(v[..v.find('"')?].to_string())
}
fn json_num(s: &str, key: &str) -> Option<i64> {
    let v = json_value(s, key)?;
    let end = v
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && c == '-')))
        .map(|(i, _)| i)
        .unwrap_or(v.len());
    v[..end].parse().ok()
}

impl Config {
    pub fn memory() -> Config {
        Config { fps: 120, offset: DEFAULT_OFFSET, hash: DEFAULT_HASH.to_string(), hide_parts: 0, fov_on: false, fov: 45, path: None }
    }

    pub fn load(dir: &Path) -> Config {
        let mut c = Config::memory();
        let path = dir.join("config.json");
        c.path = Some(path.clone());
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                let s = s.trim_start_matches('\u{feff}');
                if let Some(v) = json_num(s, "Fps") {
                    if v == -1 || (30..=1000).contains(&v) {
                        c.fps = v as i32;
                    }
                }
                if let Some(v) = json_str(s, "Offset") {
                    let hex = v.trim_start_matches("0x").trim_start_matches("0X");
                    if let Ok(o) = u64::from_str_radix(hex, 16) {
                        c.offset = o;
                    }
                }
                if let Some(v) = json_str(s, "UnityPlayerSha256") {
                    c.hash = v;
                }
                if let Some(v) = json_num(s, "HideParts") {
                    c.hide_parts = (v as u32) & 0b11111;
                }
                if let Some(v) = json_num(s, "Fov") {
                    if (crate::fov::MIN as i64..=crate::fov::MAX as i64).contains(&v) {
                        c.fov = v as i32;
                    }
                }
                c.fov_on = json_num(s, "FovOn") == Some(1);
            }
            Err(_) => c.save(),
        }
        c
    }

    pub fn save(&self) {
        if let Some(p) = &self.path {
            let s = format!(
                "{{\r\n  \"Fps\": {},\r\n  \"Offset\": \"0x{:X}\",\r\n  \"UnityPlayerSha256\": \"{}\",\r\n  \"HideParts\": {},\r\n  \"FovOn\": {},\r\n  \"Fov\": {}\r\n}}\r\n",
                self.fps, self.offset, self.hash, self.hide_parts, self.fov_on as i32, self.fov
            );
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(s.as_bytes());
            let _ = std::fs::write(p, bytes);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum St {
    WaitGame,
    WaitModule,
    WaitValue,
    Hold,
    Paused,
    Rescan,
    Idle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Neutral,
    Ok,
    Busy,
    Warn,
    Error,
}

pub struct Engine {
    pub cfg: Config,
    pub resident: bool,
    log: Option<Logger>,
    pub state: St,
    pub status: String,
    pub level: Level,
    pub hint: String,
    pub pid: u32,
    h: HANDLE,
    base: u64,
    size: u64,
    addr: u64,
    hash: String,
    pub trusted: bool,
    pub adapted: bool,
    auto_cands: Vec<u64>,
    load_since: Instant,
    rescan_since: Instant,
    tracker: Option<FlipTracker>,
    unique: u32,
    pub rewrites: u32,
    was_fg: bool,
    pub game_value: i32,
    pub live: Option<i32>,
    pub keep: bool,
    tick: u32,
    pub notes: Vec<(String, String)>,
    pub exit_requested: bool,
}

impl Engine {
    fn blank(cfg: Config, log: Option<Logger>, resident: bool) -> Engine {
        Engine {
            cfg,
            resident,
            log,
            state: St::WaitGame,
            status: "等待游戏启动".to_string(),
            level: Level::Neutral,
            hint: String::new(),
            pid: 0,
            h: std::ptr::null_mut(),
            base: 0,
            size: 0,
            addr: 0,
            hash: String::new(),
            trusted: false,
            adapted: false,
            auto_cands: Vec::new(),
            load_since: Instant::now(),
            rescan_since: Instant::now(),
            tracker: None,
            unique: 0,
            rewrites: 0,
            was_fg: false,
            game_value: 60,
            live: None,
            keep: true,
            tick: 0,
            notes: Vec::new(),
            exit_requested: false,
        }
    }

    pub fn new(resident: bool) -> Engine {
        let dir = exe_dir();
        Engine::blank(Config::load(&dir), Some(Logger::new(&dir)), resident)
    }

    /// 截图用的假数据
    pub fn demo(kind: &str) -> Engine {
        let mut e = Engine::blank(Config::memory(), None, false);
        e.pid = 34376;
        e.trusted = true;
        e.state = St::Hold;
        e.rewrites = 3;
        e.live = Some(120);
        e.set("已开启 120 帧", Level::Ok);
        match kind {
            "unlimited" => {
                e.cfg.fps = -1;
                e.live = Some(-1);
                e.set("已开启 不限帧", Level::Ok);
            }
            "paused" => {
                e.keep = false;
                e.state = St::Paused;
                e.live = Some(60);
                e.set("已暂停", Level::Neutral);
            }
            "rescan" => {
                e.state = St::Rescan;
                e.live = Some(60);
                e.hint = "在游戏设置中来回切换 30/60 帧 3 次 · 已识别 1 次".to_string();
                e.set("正在查找帧率地址", Level::Warn);
            }
            "wait" => {
                e.pid = 0;
                e.trusted = false;
                e.state = St::WaitGame;
                e.live = None;
                e.rewrites = 0;
                e.set("等待游戏启动", Level::Neutral);
            }
            _ => {}
        }
        e
    }

    fn log(&self, m: &str) {
        if let Some(l) = &self.log {
            l.write(m);
        }
    }

    pub fn log_line(&self, m: &str) {
        self.log(m);
    }

    /// 供其他模块共用进程句柄
    pub fn game_ref(&self) -> Option<crate::uicam::GameRef> {
        if self.h.is_null() || self.base == 0 || self.exited() {
            return None;
        }
        Some(crate::uicam::GameRef {
            h: self.h,
            pid: self.pid,
            base: self.base,
            size: self.size,
            known_build: self.hash.eq_ignore_ascii_case(DEFAULT_HASH),
        })
    }

    /// 帧率地址已确认
    pub fn game_loaded(&self) -> bool {
        matches!(self.state, St::Hold | St::Paused)
    }

    pub fn log_path(&self) -> String {
        self.log.as_ref().map(|l| l.path.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn log_start(&self) {
        self.log(&format!(
            "==================== 启动（{}，Rust 版） ====================",
            if self.resident { "常驻" } else { "单次" }
        ));
    }

    fn set(&mut self, s: impl Into<String>, l: Level) {
        self.status = s.into();
        self.level = l;
    }

    fn note(&mut self, t: &str, m: &str) {
        self.notes.push((t.to_string(), m.to_string()));
    }

    fn is_known(&self, v: i32) -> bool {
        v == -1 || v == 30 || v == 60 || v == self.cfg.fps || PRESETS.contains(&v)
    }

    fn exited(&self) -> bool {
        !self.h.is_null() && mem::has_exited(self.h)
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.step();
        if self.tick % 20 == 0 && !crate::util::mem_tag().is_empty() {
            self.log(&format!("（定时，状态 {:?}）", self.state));
        }
        self.live = if !self.h.is_null() && self.addr != 0 { mem::read_i32(self.h, self.addr) } else { None };
    }

    fn step(&mut self) {
        match self.state {
            St::WaitGame => {
                if self.tick % 4 != 1 {
                    return;
                }
                // 每 2 秒按窗口查找，每 20 秒用进程快照兜底
                let found = mem::find_game_window(GAME_EXE)
                    .or_else(|| if self.tick % 40 == 1 { mem::find_process(GAME_EXE) } else { None });
                let pid = match found {
                    Some(p) => p,
                    None => return,
                };
                self.pid = pid;
                self.h = mem::open_game(pid);
                if self.h.is_null() {
                    let err = unsafe { GetLastError() };
                    self.log(&format!("打不开游戏进程（错误 {}），没有做任何修改。", err));
                    self.set("无法打开游戏进程", Level::Error);
                    self.state = St::Idle;
                    return;
                }
                self.log(&format!("发现游戏（pid {}）。", pid));
                self.set("游戏加载中", Level::Busy);
                self.state = St::WaitModule;
            }
            St::WaitModule => {
                if self.exited() {
                    return self.on_exited();
                }
                let (base, size, path) = match mem::find_module(self.h, "UnityPlayer.dll") {
                    Some(m) => m,
                    None => return,
                };
                self.base = base;
                self.size = size;
                if !crate::util::mem_tag().is_empty() {
                    self.log("（找到 UnityPlayer.dll，开始算指纹）");
                }
                self.hash = sha256_file(&path).unwrap_or_default();
                self.trusted = self.hash.eq_ignore_ascii_case(&self.cfg.hash);
                self.addr = if self.trusted { base + self.cfg.offset } else { 0 };
                self.load_since = Instant::now();
                if self.trusted {
                    self.log(&format!("UnityPlayer.dll 没变，偏移 0x{:X}。", self.cfg.offset));
                } else {
                    self.auto_cands = mem::find_candidates(&path);
                    let list: Vec<String> = self.auto_cands.iter().map(|c| format!("0x{:X}", c)).collect();
                    self.log(&format!(
                        "UnityPlayer.dll 变了（游戏可能更新过），自动分析找到 {} 个候选：{}",
                        list.len(),
                        list.join(", ")
                    ));
                    self.set("游戏已更新，正在适配", Level::Busy);
                }
                self.state = St::WaitValue;
            }
            St::WaitValue => {
                if self.exited() {
                    return self.on_exited();
                }
                if !self.trusted {
                    // 候选的初始值都是 -1，只取当前值像帧率的唯一一个
                    let mut hits = Vec::new();
                    let mut desc = Vec::new();
                    for &c in &self.auto_cands {
                        if let Some(v) = mem::read_i32(self.h, self.base + c) {
                            desc.push(format!("0x{:X}={}", c, v));
                            if v > 0 && self.is_known(v) {
                                hits.push((c, v));
                            }
                        }
                    }
                    if hits.len() == 1 {
                        let (c, v) = hits[0];
                        self.cfg.offset = c;
                        self.cfg.hash = self.hash.clone();
                        self.cfg.save();
                        self.addr = self.base + c;
                        self.trusted = true;
                        self.adapted = true;
                        self.log(&format!("自动找到新地址：UnityPlayer.dll+0x{:X}，已存进 config.json。", c));
                        return self.enter_hold(v);
                    }
                    if self.load_since.elapsed() > Duration::from_secs(120) {
                        let why = format!("自动分析没找到唯一的帧率地址（{}）", desc.join(", "));
                        self.start_rescan(&why);
                    }
                    return;
                }
                match mem::read_i32(self.h, self.addr) {
                    Some(v) if self.is_known(v) => self.enter_hold(v),
                    Some(0) | None => {}
                    Some(v) => {
                        self.log(&format!("值是 {}，不认识，没有修改。", v));
                        self.set(format!("值异常（{}），未修改", v), Level::Error);
                        self.state = St::Idle;
                    }
                }
            }
            St::Hold => {
                if self.exited() {
                    return self.on_exited();
                }
                let fg = mem::is_foreground(self.pid);
                if fg != self.was_fg {
                    self.log(if fg { "切回游戏" } else { "切出游戏" });
                    self.was_fg = fg;
                }
                match mem::read_i32(self.h, self.addr) {
                    Some(v) if v == self.cfg.fps => {}
                    Some(v) if self.is_known(v) => {
                        if v == 30 || v == 60 {
                            self.game_value = v;
                        }
                        if mem::write_i32(self.h, self.addr, self.cfg.fps) {
                            self.rewrites += 1;
                            self.log(&format!(
                                "第 {} 次：游戏把帧率改回了 {}（{}），已重新改成 {}。",
                                self.rewrites,
                                v,
                                if fg { "游戏在前台" } else { "游戏在后台" },
                                fps_text(self.cfg.fps)
                            ));
                        }
                    }
                    Some(0) | None => {}
                    Some(v) => {
                        self.log(&format!("值变成了 {}，不认识，停止修改。", v));
                        self.set(format!("值异常（{}），已停止", v), Level::Error);
                        self.state = St::Idle;
                    }
                }
            }
            St::Paused => {
                if self.exited() {
                    return self.on_exited();
                }
                if let Some(v) = mem::read_i32(self.h, self.addr) {
                    if v == 30 || v == 60 {
                        self.game_value = v;
                    }
                }
            }
            St::Rescan => {
                if self.exited() {
                    return self.on_exited();
                }
                let (found, maxf) = match self.tracker.as_mut() {
                    Some(t) => {
                        t.tick();
                        (t.with_flips(2), t.max_flips())
                    }
                    None => return,
                };
                self.unique = if found.len() == 1 { self.unique + 1 } else { 0 };
                if self.unique >= 4 {
                    // 连续 2 秒只剩一个候选
                    let a = found[0];
                    self.cfg.offset = a - self.base;
                    self.cfg.hash = self.hash.clone();
                    self.cfg.save();
                    self.addr = a;
                    self.trusted = true;
                    self.tracker = None;
                    self.hint.clear();
                    self.log(&format!("找到新地址：UnityPlayer.dll+0x{:X}，已存进 config.json。", self.cfg.offset));
                    let v = mem::read_i32(self.h, a).unwrap_or(60);
                    return self.enter_hold(v);
                }
                self.hint = format!("在游戏设置中来回切换 30/60 帧 3 次 · 已识别 {} 次", maxf);
                if self.rescan_since.elapsed() > Duration::from_secs(300) {
                    self.log(&format!(
                        "5 分钟内没找到唯一的帧率地址（符合条件的有 {} 个），没有做任何修改。",
                        found.len()
                    ));
                    self.set("未找到帧率地址", Level::Error);
                    self.note("未找到帧率地址", "帧率未修改，请在面板中重新查找地址。");
                    self.tracker = None;
                    self.hint.clear();
                    self.state = St::Idle;
                }
            }
            St::Idle => {
                if self.h.is_null() {
                    if self.pid != 0 && self.tick % 4 == 1 && mem::find_process(GAME_EXE) != Some(self.pid) {
                        self.on_exited();
                    }
                } else if self.exited() {
                    self.on_exited();
                }
            }
        }
    }

    fn enter_hold(&mut self, from: i32) {
        if from == 30 || from == 60 {
            self.game_value = from;
        }
        self.rewrites = 0;
        self.was_fg = mem::is_foreground(self.pid);
        if self.keep {
            mem::write_i32(self.h, self.addr, self.cfg.fps);
            self.state = St::Hold;
            self.set(format!("已开启 {}", fps_text(self.cfg.fps)), Level::Ok);
            self.log(&format!(
                "已开启 {}（原来是 {}，UnityPlayer.dll+0x{:X}）。",
                fps_text(self.cfg.fps),
                from,
                self.cfg.offset
            ));
            let title = format!("已开启 {}", fps_text(self.cfg.fps));
            self.note(&title, "单击托盘图标打开面板。");
        } else {
            self.state = St::Paused;
            self.set("已暂停", Level::Neutral);
        }
    }

    fn start_rescan(&mut self, why: &str) {
        if self.h.is_null() || self.base == 0 {
            return;
        }
        let t = FlipTracker::new(self.h, self.base, self.size);
        self.log(&format!(
            "开始重新找地址：{}（盯着 UnityPlayer.dll 数据区 {:.1} MB）。",
            why,
            t.bytes() as f64 / 1048576.0
        ));
        self.tracker = Some(t);
        self.rescan_since = Instant::now();
        self.unique = 0;
        self.state = St::Rescan;
        self.hint = "在游戏设置中来回切换 30/60 帧 3 次 · 已识别 0 次".to_string();
        self.set("正在查找帧率地址", Level::Warn);
        self.note("需要重新查找帧率地址", "请在游戏设置中将帧率在 30 和 60 之间来回切换 3 次，每次间隔 2 秒。");
    }

    pub fn rescan_manual(&mut self) {
        if self.state == St::Rescan {
            return;
        }
        if self.h.is_null() || self.base == 0 || self.exited() {
            self.note("无法查找帧率地址", "游戏未运行或未加载完成。");
            return;
        }
        self.start_rescan("手动");
    }

    pub fn set_keep(&mut self, on: bool) {
        self.keep = on;
        if !on && self.state == St::Hold {
            mem::write_i32(self.h, self.addr, self.game_value);
            self.state = St::Paused;
            self.set("已暂停", Level::Neutral);
            self.log(&format!("暂停：帧率恢复为游戏设置的 {} 帧。", self.game_value));
        } else if on && self.state == St::Paused {
            mem::write_i32(self.h, self.addr, self.cfg.fps);
            self.state = St::Hold;
            self.set(format!("已开启 {}", fps_text(self.cfg.fps)), Level::Ok);
            self.log(&format!("继续：帧率改成 {}。", fps_text(self.cfg.fps)));
        }
    }

    pub fn set_fps(&mut self, f: i32) {
        if f == self.cfg.fps {
            return;
        }
        self.cfg.fps = f;
        self.cfg.save();
        self.log(&format!("目标帧率改为 {}。", fps_text(f)));
        if self.state == St::Hold {
            mem::write_i32(self.h, self.addr, f);
            self.set(format!("已开启 {}", fps_text(f)), Level::Ok);
        }
    }

    fn close_game(&mut self) {
        mem::close(self.h);
        self.h = std::ptr::null_mut();
        self.pid = 0;
        self.base = 0;
        self.size = 0;
        self.addr = 0;
        self.tracker = None;
        self.hint.clear();
        self.auto_cands.clear();
        self.adapted = false;
        self.trusted = false;
        self.live = None;
    }

    fn on_exited(&mut self) {
        self.log(&format!("游戏已关闭（这次被改回 {} 次）。", self.rewrites));
        self.close_game();
        if self.resident {
            self.state = St::WaitGame;
            self.set("等待游戏启动", Level::Neutral);
        } else {
            self.exit_requested = true;
        }
    }

    /// 退出时恢复游戏设置的帧率
    pub fn shutdown(&mut self) {
        if self.state == St::Hold && !self.h.is_null() && !self.exited() {
            mem::write_i32(self.h, self.addr, self.game_value);
            self.log(&format!("退出：帧率恢复为游戏设置的 {} 帧。", self.game_value));
        }
        self.close_game();
        self.log("退出。");
    }
}
