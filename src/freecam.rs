// 自由视角（Cinemachine）
//
// 游戏每帧更新当前镜头的跟随点，直接修改会被覆盖。改为将虚拟摄像机的 Follow / LookAt
// 指向另一个空闲镜头的点，再移动这对点。镜头按需创建，可借用的点取决于当时存在哪些镜头。
//
// 环绕镜头沿三条轨道旋转，将轨道缩小为 10 cm 的球面、注视点置于球心，即可原地转动，俯仰 ±89°。
// 同时清零阻尼和注视偏移，避免移动时画面倾斜。第一人称拍照镜头无需处理。
//
// 修改前逐项校验，不符则退回环绕模式，关闭时写回原值。
use crate::fov::Fov;
use crate::mem;
use crate::scene::{self, CamRig, Pair, Vcam};
use crate::uicam::{Ev, GameRef};
use crate::uiparts::trs_entry;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};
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
pub const K_NEAR: u32 = 64;
pub const K_FAR: u32 = 128;

/// Follow、LookAt 及其缓存的偏移
const SLOTS: [u64; 5] = [0x70, 0x88, 0xA8, 0xB0, 0x200];
const SPEED: f32 = 3.0; // m/s
const FAST: f32 = 4.0; // Shift 倍率

const POV_KEY: &str = "Photography";
const ORBIT_R: f32 = 0.10; // 球面半径（m），过小会因浮点精度抖动
const MAX_PITCH: f32 = 89.0; // 90° 时 up 向量未定义
// FreeLook 的 Y 轴，0 为最低轨道，1 为最高轨道
const Y_VALUE: u64 = 0x108;
const Y_SPEED: u64 = 0x110;
const Y_MIN: u64 = 0x130;
const Y_MAX: u64 = 0x134;
/// rig 实际注视点的高度
const RIG_LOOK_Y: u64 = 0x14C;
/// 连续被游戏改回的次数上限（约 16 ms 一次）
const FIGHT_LIMIT: u32 = 90;
/// 借用的点连续被移动的次数上限
const STOMP_LIMIT: u32 = 15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FSt {
    NoGame,
    Idle,
    Searching,
    Ready,
    NotFound,
}

/// guard：写入前需保持不变的 (地址, 值)
struct Tune {
    guard: Vec<(u64, u64)>,
    addr: u64,
    old: Vec<u8>,
    new: Vec<u8>,
}

impl Tune {
    fn guarded(&self, h: HANDLE) -> bool {
        self.guard.iter().all(|&(a, v)| rd(h, a) == Some(v))
    }

    fn is_ours(&self, h: HANDLE) -> bool {
        let mut b = vec![0u8; self.new.len()];
        mem::read_bytes(h, self.addr, &mut b) && b == self.new
    }
}

pub struct FreeCam {
    pub st: FSt,
    pub on: bool,
    /// 查找完成后自动开启
    want_on: bool,
    pid: u32,
    rig: Option<CamRig>,
    rx: Option<Receiver<Result<CamRig, String>>>,
    /// 当前借用的点
    borrow: Option<Pair>,
    /// 下次自动查找的时间
    retry_at: Option<Instant>,
    /// 上次记录的失败原因，避免重复
    last_err: String,
    /// 当前镜头未知的起始时间
    lost_since: Option<Instant>,
    /// 已替换的引用：(地址, 原值)
    swapped: Vec<(u64, u64)>,
    /// 借用点的原始位置
    saved: Option<([u8; 12], [u8; 12])>,
    tuned: Vec<Tune>,
    /// Y 轴原值：(地址, 值, guard)
    axes: Vec<(u64, f32, Vec<(u64, u64)>)>,
    /// 已接管的镜头：(C# 对象, 是否原地转动)
    taken: Vec<(u64, bool)>,
    /// 借用点是否按第一人称镜头放置
    at_pov: bool,
    /// 连续 / 累计被改回的次数
    fight: u32,
    fights: u32,
    /// 原地转动不可用，退回环绕模式
    no_inplace: bool,
    last: Instant,
    pub live: Option<String>,
    /// 当前场景的镜头，变化表示进出房间
    place: Option<String>,
    /// 借用点的预期位置，不符说明被游戏移动
    expect: Option<[u8; 12]>,
    stomps: u32,
    /// 会被游戏移动的点，不再借用
    bad: Vec<u64>,
    /// 上次查找的时间
    rig_at: Instant,
    need_search: bool,
    /// 已记录过不支持的镜头
    unsupported: String,
    pub reswaps: u32,
    /// 与自由视角共用镜头结构，可单独开启
    pub fov: Fov,
}

fn rd(h: HANDLE, a: u64) -> Option<u64> {
    mem::read_bytes_u64(h, a)
}

fn rf(h: HANDLE, a: u64) -> f32 {
    mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN)
}

/// Behaviour.enabled
fn is_on(h: HANDLE, native: u64) -> bool {
    rd(h, native + 0x30).map(|x| x as u8) == Some(1)
}

/// 室外和室内镜头返回名称，拍照、钓鱼返回 None
fn place_of(key: &str) -> Option<&str> {
    if key == "FreeLook" || key.starts_with("Room") {
        Some(key)
    } else {
        None
    }
}

fn bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn read_vec(h: HANDLE, a: u64, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; n];
    if mem::read_bytes(h, a, &mut b) {
        Some(b)
    } else {
        None
    }
}

/// 点的位置（原始字节）
fn read_point(h: HANDLE, m: u64) -> Option<[u8; 12]> {
    let mut b = [0u8; 12];
    if mem::read_bytes(h, entry_of(h, m)?, &mut b) {
        Some(b)
    } else {
        None
    }
}

fn entry_of(h: HANDLE, m: u64) -> Option<u64> {
    scene::go_of_managed_transform(h, m).and_then(|go| trs_entry(h, go))
}

/// 引擎组件与 C# 对象互相引用
fn link((native, managed): (u64, u64)) -> Vec<(u64, u64)> {
    vec![(native + 0x20, managed), (managed + 0x10, native)]
}

/// 四元数转朝向
fn forward(q: [f32; 4]) -> [f32; 3] {
    let [x, y, z, w] = q;
    [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)]
}

/// 主摄像机的世界坐标和朝向
fn camera_pose(h: HANDLE, cam_go: u64) -> Option<([f32; 3], [f32; 3])> {
    let e = trs_entry(h, cam_go)?;
    let p = [rf(h, e), rf(h, e + 4), rf(h, e + 8)];
    let d = forward([rf(h, e + 16), rf(h, e + 20), rf(h, e + 24), rf(h, e + 28)]);
    if p.iter().chain(d.iter()).all(|v| v.is_finite()) {
        Some((p, d))
    } else {
        None
    }
}

/// 半径 ORBIT_R 球面上的三条轨道：(高度, 半径)
fn tiny_orbits() -> [f32; 6] {
    let e = MAX_PITCH.to_radians();
    [ORBIT_R * e.sin(), ORBIT_R * e.cos(), 0.0, ORBIT_R, -ORBIT_R * e.sin(), ORBIT_R * e.cos()]
}

/// 由朝向计算 Y 轴取值，避免开启时俯仰跳变
fn y_axis_for(dir_y: f32) -> f32 {
    let elevation = (-dir_y).clamp(-1.0, 1.0).asin().to_degrees();
    (0.5 + elevation / (2.0 * MAX_PITCH)).clamp(0.02, 0.98)
}

/// 原轨道的俯仰范围，look 为注视偏移
fn pitch_span(o: &[f32], look: f32) -> f32 {
    let el = |h: f32, r: f32| (h - look).atan2(r.max(0.01)).to_degrees();
    (el(o[0], o[1]) - el(o[4], o[5])).abs()
}

/// 计算原地转动所需的修改，校验失败返回原因且不写入
#[allow(clippy::type_complexity)]
fn plan_inplace(h: HANDLE, v: &Vcam, look_target: u64) -> Result<(Vec<Tune>, (u64, f32, Vec<(u64, u64)>)), String> {
    let (slot, arr) = match v.orbits {
        Some(x) if v.rigs.len() == 3 && v.rig_parts.len() == 3 => x,
        _ => return Err(if v.note.is_empty() { "结构不全".to_string() } else { v.note.clone() }),
    };
    let vlink = link((v.native, v.managed));
    let mut oguard = vlink.clone();
    oguard.push((slot, arr));
    let orbits = read_vec(h, arr + 0x20, 24).filter(|b| scene::orbits_ok(b)).ok_or("轨道数据不对")?;
    let of: Vec<f32> = orbits.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    let (yv, ys) = (rf(h, v.managed + Y_VALUE), rf(h, v.managed + Y_SPEED));
    if rf(h, v.managed + Y_MIN) != 0.0 || rf(h, v.managed + Y_MAX) != 1.0 || !(0.0..=1.0).contains(&yv) || !(ys > 0.0 && ys < 10000.0) {
        return Err("竖直轴的数据不对".to_string());
    }
    let ly = entry_of(h, look_target).map(|e| rf(h, e + 4)).ok_or("读不到注视目标")?;
    let mut tunes = Vec::new();
    let mut look = 0.0;
    for (rig, p) in v.rigs.iter().zip(&v.rig_parts) {
        let aim = read_vec(h, p.aim.1, 0x80).filter(|b| scene::is_aim(b)).ok_or("瞄准组件的数据不对")?;
        let body = read_vec(h, p.body.1, 0x80).filter(|b| scene::is_body(b)).ok_or("跟随组件的数据不对")?;
        // 注视偏移应等于实际注视点与目标之差
        let off = f32::from_le_bytes(aim[0x2C..0x30].try_into().unwrap());
        let seen = rf(h, rig + RIG_LOOK_Y) - ly;
        if !seen.is_finite() || (seen - off).abs() > 0.2 {
            return Err(format!("注视偏移对不上（{:.2} / {:.2}）", off, seen));
        }
        look = off;
        // 清零注视偏移、阻尼和死区
        tunes.push(Tune { guard: link(p.aim), addr: p.aim.1 + 0x28, old: aim[0x28..0x34].to_vec(), new: bytes(&[0.0; 3]) });
        tunes.push(Tune { guard: link(p.aim), addr: p.aim.1 + 0x40, old: aim[0x40..0x58].to_vec(), new: bytes(&[0.0, 0.0, 0.5, 0.5, 0.0, 0.0]) });
        tunes.push(Tune { guard: link(p.body), addr: p.body.1 + 0x38, old: body[0x38..0x44].to_vec(), new: bytes(&[0.0; 3]) });
    }
    tunes.push(Tune { guard: oguard, addr: arr + 0x20, old: orbits, new: bytes(&tiny_orbits()) });
    // 俯仰范围变大，按比例降低 Y 轴速度
    let ratio = (pitch_span(&of, look) / (2.0 * MAX_PITCH)).clamp(0.2, 1.0);
    tunes.push(Tune { guard: vlink.clone(), addr: v.managed + Y_SPEED, old: bytes(&[ys]), new: bytes(&[ys * ratio]) });
    Ok((tunes, (v.managed + Y_VALUE, yv, vlink)))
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
            borrow: None,
            retry_at: None,
            last_err: String::new(),
            lost_since: None,
            swapped: Vec::new(),
            saved: None,
            tuned: Vec::new(),
            axes: Vec::new(),
            taken: Vec::new(),
            at_pov: false,
            fight: 0,
            fights: 0,
            no_inplace: false,
            last: Instant::now(),
            live: None,
            place: None,
            expect: None,
            stomps: 0,
            bad: Vec::new(),
            rig_at: Instant::now(),
            need_search: false,
            unsupported: String::new(),
            reswaps: 0,
            fov: Fov::new(false, 45),
        }
    }

    pub fn demo(st: FSt, on: bool) -> FreeCam {
        let mut f = FreeCam::new();
        f.st = st;
        f.on = on;
        f.live = if on { Some("FreeLook".to_string()) } else { None };
        f.fov = Fov::new(on, 45);
        f
    }

    fn reset(&mut self, pid: u32) {
        let (on, val) = (self.fov.set_on, self.fov.set_val);
        *self = FreeCam::new();
        self.fov = Fov::new(on, val);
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
        self.retry_at = None;
        if self.rig.is_none() {
            self.st = FSt::Searching;
        }
    }

    /// 选择一对空闲的点
    fn pick_pair(h: HANDLE, rig: &CamRig, bad: &[u64]) -> Option<Pair> {
        rig.pairs.iter().find(|p| !bad.contains(&p.follow_m) && !Self::busy(h, p) && entry_of(h, p.follow_m).is_some() && entry_of(h, p.lookat_m).is_some()).cloned()
    }

    /// 所属镜头正在使用
    fn busy(h: HANDLE, p: &Pair) -> bool {
        p.vcam.map(|n| is_on(h, n)).unwrap_or(false)
    }

    /// 接管当前镜头，被游戏改回时重新替换
    fn ensure_swaps(&mut self, h: HANDLE, ev: &mut Vec<Ev>) {
        // 进出房间后先归还，下次 tick 重新接管
        let now = self.rig.as_ref().and_then(|r| r.vcams.iter().find(|v| is_on(h, v.native)).and_then(|v| place_of(&v.key)).map(|k| k.to_string()));
        if let Some(now) = now {
            let moved = self.place.as_ref().map(|p| *p != now).unwrap_or(false);
            self.place = Some(now.clone());
            if moved && self.borrow.is_some() {
                self.release(h);
                ev.push(Ev::Log(format!("换了场景（现在是 {}），镜头先回到角色身上再接管。", now)));
                return;
            }
        }
        // 当前镜头未知，立即重新查找
        if self.borrow.is_none() && self.rig_at.elapsed() > Duration::from_secs(3) {
            if let Some(r) = &self.rig {
                if !r.vcams.iter().any(|v| is_on(h, v.native)) {
                    self.need_search = true;
                }
            }
        }
        // 借用的点会被游戏移动，更换
        if self.stomps > STOMP_LIMIT {
            if let Some(p) = self.borrow.clone() {
                self.bad.push(p.follow_m);
                self.release(h);
                ev.push(Ev::Log(format!("游戏自己也在挪 {} 的点，换一对。", p.key)));
            }
        }
        // 借用的点被占用或销毁，更换
        let gone = self.borrow.as_ref().map(|p| Self::busy(h, p) || entry_of(h, p.follow_m).is_none()).unwrap_or(false);
        if gone {
            self.release(h);
            ev.push(Ev::Log("借来的点被游戏用上了，换一对。".to_string()));
        }
        if let Some(rig) = self.rig.take() {
            if self.borrow.is_none() {
                self.borrow = Self::pick_pair(h, &rig, &self.bad);
            }
            self.live = None;
            match self.borrow.clone() {
                Some(pair) => {
                    for v in &rig.vcams {
                        self.take_over(h, &rig, &pair, v, ev);
                    }
                    if self.saved.is_some() && self.expect.is_none() {
                        self.expect = read_point(h, pair.follow_m);
                    }
                }
                None if self.rig_at.elapsed() > Duration::from_secs(3) => {
                    // 查找结果可能过期，重新查找后自动开启
                    self.on = false;
                    self.want_on = true;
                    self.need_search = true;
                }
                None => {
                    self.on = false;
                    ev.push(Ev::Log("没有闲着的点可以借，自由视角没开成。".to_string()));
                    ev.push(Ev::Flash("自由视角未就绪，请打开一次相机后重试".to_string()));
                }
            }
            self.rig = Some(rig);
        }
    }

    fn take_over(&mut self, h: HANDLE, rig: &CamRig, pair: &Pair, v: &Vcam, ev: &mut Vec<Ev>) {
        if !is_on(h, v.native) || rd(h, v.managed + 0x10) != Some(v.native) {
            return;
        }
        self.live = Some(v.key.clone());
        let f = rd(h, v.managed + 0x70).unwrap_or(0);
        let l = rd(h, v.managed + 0x88).unwrap_or(0);
        if f < 0x10000 || l < 0x10000 {
            return;
        }
        let pov = v.key == POV_KEY;
        let known = self.taken.iter().find(|(m, _)| *m == v.managed).map(|x| x.1);
        // 首次接管，判断能否原地转动
        let mut why = String::new();
        let mut plan = None;
        if known.is_none() && !pov {
            if self.no_inplace {
                why = "这次游戏里行不通".to_string();
            } else {
                match plan_inplace(h, v, l) {
                    Ok(p) => plan = Some(p),
                    Err(e) => why = e,
                }
            }
        }
        let inplace = known.unwrap_or(plan.is_some());
        // 原地转动时跟随点与注视点相同
        let look_m = if inplace { pair.follow_m } else { pair.lookat_m };
        let pose = camera_pose(h, rig.cam_go);

        // 保存借用点的位置，再放到画面不跳变的位置
        if self.saved.is_none() {
            let (ofe, ole, fe, le) = match (entry_of(h, pair.follow_m), entry_of(h, pair.lookat_m), entry_of(h, f), entry_of(h, l)) {
                (Some(a), Some(b), Some(c), Some(d)) => (a, b, c, d),
                _ => return,
            };
            let (mut a, mut b, mut fp, mut lp) = ([0u8; 12], [0u8; 12], [0u8; 12], [0u8; 12]);
            if !(mem::read_bytes(h, ofe, &mut a) && mem::read_bytes(h, ole, &mut b) && mem::read_bytes(h, fe, &mut fp) && mem::read_bytes(h, le, &mut lp)) {
                return;
            }
            self.saved = Some((a, b));
            self.at_pov = pov;
            match (&plan, pose) {
                // 球心位于镜头前方一个半径处
                (Some(_), Some((p, d))) => {
                    let c: Vec<f32> = (0..3).map(|k| p[k] + d[k] * ORBIT_R).collect();
                    mem::write_bytes(h, ofe, &bytes(&c));
                }
                _ => {
                    mem::write_bytes(h, ofe, &fp);
                    mem::write_bytes(h, ole, &lp);
                }
            }
        } else if self.at_pov != pov {
            // 第一人称镜头高于跟随点，切换时补偿高度
            let body = rig.vcams.iter().find(|x| x.key == POV_KEY).and_then(|x| x.pov_body);
            let off = body.map(|b| rf(h, b.1 + 0x30)).unwrap_or(0.0);
            if let Some(e) = entry_of(h, pair.follow_m) {
                let y = rf(h, e + 4) + if pov { -off } else { off };
                if y.is_finite() && off.abs() < 5.0 {
                    mem::write_bytes(h, e + 4, &y.to_le_bytes());
                }
            }
            self.at_pov = pov;
            self.expect = None;
        }

        if let Some((tunes, axis)) = plan {
            for t in &tunes {
                mem::write_bytes(h, t.addr, &t.new);
            }
            if let Some((_, d)) = pose {
                mem::write_bytes(h, axis.0, &y_axis_for(d[1]).to_le_bytes());
            }
            self.tuned.extend(tunes);
            self.axes.push(axis);
        }

        let ours = |p: u64| p == pair.follow_m || p == pair.lookat_m;
        if !(ours(f) && ours(l)) {
            for obj in std::iter::once(v.managed).chain(v.rigs.iter().copied()) {
                for off in SLOTS {
                    let addr = obj + off;
                    let cur = rd(h, addr).unwrap_or(0);
                    if ours(cur) {
                        continue;
                    }
                    let new = if cur == f {
                        pair.follow_m
                    } else if cur == l {
                        look_m
                    } else {
                        continue;
                    };
                    if !self.swapped.iter().any(|(a, _)| *a == addr) {
                        self.swapped.push((addr, cur));
                    }
                    mem::write_bytes(h, addr, &new.to_le_bytes());
                }
            }
            if known.is_some() {
                self.reswaps += 1;
                if self.reswaps <= 3 {
                    ev.push(Ev::Log("游戏把镜头目标改回去了，已重新接管。".to_string()));
                }
            }
        }
        if known.is_none() {
            self.taken.push((v.managed, inplace));
            ev.push(Ev::Log(if pov || inplace {
                format!("自由视角接管了镜头（{}，鼠标原地转，借用 {} 的点）。", v.key, pair.key)
            } else {
                format!("自由视角接管了镜头（{}，鼠标仍绕着点转：{}，借用 {} 的点）。", v.key, why, pair.key)
            }));
        }
    }

    /// 还原引用、镜头设置和借用点
    fn release(&mut self, h: HANDLE) {
        if let Some(pair) = self.borrow.take() {
            for (addr, orig) in self.swapped.drain(..) {
                let cur = rd(h, addr).unwrap_or(0);
                if cur == pair.follow_m || cur == pair.lookat_m {
                    mem::write_bytes(h, addr, &orig.to_le_bytes());
                }
            }
            for t in self.tuned.drain(..) {
                // 已被游戏改动的不还原
                if t.guarded(h) && t.is_ours(h) {
                    mem::write_bytes(h, t.addr, &t.old);
                }
            }
            for (addr, v, guard) in self.axes.drain(..) {
                if guard.iter().all(|&(a, x)| rd(h, a) == Some(x)) {
                    mem::write_bytes(h, addr, &v.to_le_bytes());
                }
            }
            if let Some((a, b)) = self.saved.take() {
                if let (Some(fe), Some(le)) = (entry_of(h, pair.follow_m), entry_of(h, pair.lookat_m)) {
                    mem::write_bytes(h, fe, &a);
                    mem::write_bytes(h, le, &b);
                }
            }
        }
        self.swapped.clear();
        self.tuned.clear();
        self.axes.clear();
        self.taken.clear();
        self.saved = None;
        self.live = None;
        self.fight = 0;
        self.expect = None;
        self.stomps = 0;
        KEYS.store(0, Ordering::Relaxed);
    }

    fn fights_note(&mut self) -> String {
        let n = std::mem::take(&mut self.fights);
        if n > 0 {
            format!("（期间游戏改过 {} 次镜头设置，都已改回）", n)
        } else {
            String::new()
        }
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
                Ok(Ok(r)) => {
                    self.rx = None;
                    if self.rig.is_none() {
                        ev.push(Ev::Log(format!("找到镜头结构（自由视角可用，可以接管 {} 台，可以借 {} 对点）。", r.vcams.len(), r.pairs.len())));
                    }
                    self.rig = Some(r);
                    self.rig_at = Instant::now();
                    self.st = FSt::Ready;
                    self.last_err.clear();
                    if self.want_on {
                        self.want_on = false;
                        self.on = true;
                        self.last = Instant::now();
                    }
                }
                Ok(Err(e)) => {
                    self.rx = None;
                    // 补充查找失败，沿用已有结果
                    if self.rig.is_none() {
                        self.st = FSt::NotFound;
                        self.retry_at = Some(Instant::now() + Duration::from_secs(10));
                        if e != self.last_err {
                            ev.push(Ev::Log(format!("暂时用不了自由视角：{}。每 10 秒自动再找。", e)));
                            self.last_err = e;
                        }
                        if self.want_on {
                            self.want_on = false;
                            ev.push(Ev::Flash("未找到镜头，请进入游戏后重试".to_string()));
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.st = FSt::NotFound;
                }
            }
        }
        if auto_ok && (self.st == FSt::Idle || (self.st == FSt::NotFound && self.retry_at.map(|t| Instant::now() >= t).unwrap_or(false))) {
            self.search(&g);
        }
        if self.need_search && self.rx.is_none() {
            self.need_search = false;
            self.search(&g);
        }
        if self.on && self.st == FSt::Ready {
            if self.fight > FIGHT_LIMIT {
                // 设置持续被改回，退回环绕模式
                self.release(g.h);
                self.fights = 0;
                self.no_inplace = true;
                ev.push(Ev::Log("游戏一直在改镜头设置，原地转行不通，改回绕着点转。".to_string()));
                ev.push(Ev::Flash("当前镜头不支持原地转动".to_string()));
            }
            self.ensure_swaps(g.h, &mut ev);
            // 当前镜头未知，1 秒后重新查找，之后每 10 秒一次
            if self.on && self.live.is_none() {
                let since = *self.lost_since.get_or_insert_with(Instant::now);
                if Instant::now() >= since + Duration::from_secs(1) {
                    self.lost_since = Some(Instant::now() + Duration::from_secs(9));
                    self.search(&g);
                }
                let cur = self.rig.as_ref().and_then(|r| r.all.iter().find(|(k, n)| !scene::supported(k) && is_on(g.h, *n)).map(|x| x.0.clone()));
                if let Some(k) = cur {
                    if k != self.unsupported {
                        ev.push(Ev::Log(format!("当前镜头是 {}，自由视角不接管它。", k)));
                        self.unsupported = k;
                    }
                }
            } else {
                self.lost_since = None;
            }
        }
        if !self.on {
            self.fov.zoom = None;
        }
        self.sync_fov(&g, &mut ev);
        // 仅开启视野时，当前镜头未知则重新查找
        if !self.on && self.fov.want().is_some() && self.rx.is_none() && self.rig_at.elapsed() > Duration::from_secs(10) {
            if let Some(r) = &self.rig {
                if !r.vcams.iter().any(|v| is_on(g.h, v.native)) && !r.all.iter().any(|(_, n)| is_on(g.h, *n)) {
                    self.search(&g);
                }
            }
        }
        ev
    }

    fn sync_fov(&mut self, g: &GameRef, ev: &mut Vec<Ev>) {
        if let Some(rig) = &self.rig {
            self.fov.sync(g, rig, ev);
        }
    }

    pub fn set_fov(&mut self, on: bool, val: i32, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        self.fov.set_on = on;
        self.fov.set_val = val;
        self.fov.zoom = None;
        if let Some(g) = g {
            if g.pid == self.pid {
                self.sync_fov(&g, &mut ev);
            }
        }
        ev
    }

    /// 每 16 ms 调用：保持镜头设置，处理移动和变焦
    pub fn move_tick(&mut self, g: Option<GameRef>, game_in_front: bool) {
        let dt = self.last.elapsed().as_secs_f32().min(0.05);
        self.last = Instant::now();
        let (g, rig) = match (g, &self.rig) {
            (Some(g), Some(r)) if self.on && g.pid == self.pid => (g, r),
            _ => return,
        };
        let mut touched = false;
        for t in &self.tuned {
            if !t.is_ours(g.h) && t.guarded(g.h) {
                mem::write_bytes(g.h, t.addr, &t.new);
                touched = true;
            }
        }
        if touched {
            self.fight += 1;
            self.fights += 1;
        } else {
            self.fight = 0;
        }
        if let (Some(p), Some(want)) = (&self.borrow, self.expect) {
            match read_point(g.h, p.follow_m) {
                Some(b) if b != want => {
                    self.stomps += 1;
                    self.expect = Some(b);
                }
                _ => self.stomps = self.stomps.saturating_sub(1),
            }
        }
        let k = KEYS.load(Ordering::Relaxed);
        if !game_in_front {
            return;
        }
        if (k & K_NEAR != 0) != (k & K_FAR != 0) {
            self.fov.zoom_by(g.h, rig, if k & K_FAR != 0 { 1.0 } else { -1.0 }, dt);
        }
        if k & !(K_NEAR | K_FAR) == 0 {
            return;
        }
        let d = match camera_pose(g.h, rig.cam_go) {
            Some((_, d)) => d,
            None => return,
        };
        let n = (d[0] * d[0] + d[2] * d[2]).sqrt();
        if n < 1e-4 {
            return;
        }
        let (fx, fz) = (d[0] / n, d[2] / n);
        let (rx, rz) = (fz, -fx);
        let axis = |pos: u32, neg: u32| (k & pos != 0) as i32 as f32 - (k & neg != 0) as i32 as f32;
        let (a_f, a_r, a_u) = (axis(K_FWD, K_BACK), axis(K_RIGHT, K_LEFT), axis(K_UP, K_DOWN));
        let fast = unsafe { GetAsyncKeyState(VK_SHIFT as i32) } < 0;
        let step = SPEED * if fast { FAST } else { 1.0 } * dt;
        let mv = [(a_f * fx + a_r * rx) * step, a_u * step, (a_f * fz + a_r * rz) * step];
        let pair = match &self.borrow {
            Some(p) => p,
            None => return,
        };
        for m in [pair.follow_m, pair.lookat_m] {
            if let Some(e) = entry_of(g.h, m) {
                let p = [rf(g.h, e) + mv[0], rf(g.h, e + 4) + mv[1], rf(g.h, e + 8) + mv[2]];
                if p.iter().all(|v| v.is_finite()) {
                    let b = bytes(&p);
                    if mem::write_bytes(g.h, e, &b) && m == pair.follow_m {
                        self.expect = b.try_into().ok();
                    }
                }
            }
        }
    }

    pub fn toggle(&mut self, g: Option<GameRef>) -> Vec<Ev> {
        let mut ev = Vec::new();
        let g = match g {
            Some(g) => g,
            None => {
                ev.push(Ev::Flash("游戏未运行".to_string()));
                return ev;
            }
        };
        if g.pid != self.pid {
            self.reset(g.pid);
        }
        if self.on {
            self.release(g.h);
            self.on = false;
            self.place = None;
            self.unsupported.clear();
            let note = self.fights_note();
            ev.push(Ev::Log(format!("关闭自由视角，镜头还给游戏{}。", note)));
            self.fov.zoom = None;
            self.sync_fov(&g, &mut ev);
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
                ev.push(Ev::Flash("正在查找镜头，完成后自动开启".to_string()));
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
                self.fov.release(g.h);
                self.no_inplace = false;
                self.bad.clear();
                self.unsupported.clear();
                self.rig = None;
                self.last_err.clear();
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
                let note = self.fights_note();
                ev.push(Ev::Log(format!("退出：镜头还给游戏{}。", note)));
            }
            if g.pid == self.pid && self.fov.release(g.h) {
                ev.push(Ev::Log("退出：视野还给游戏。".to_string()));
            }
        }
        ev
    }

    pub fn wants_timer(&self) -> bool {
        self.on
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(fields: &[(usize, f32)], bind: Option<i32>) -> Vec<u8> {
        let mut b = vec![0u8; 0x80];
        for &(o, v) in fields {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        if let Some(i) = bind {
            b[0x28..0x2C].copy_from_slice(&i.to_le_bytes());
        }
        b
    }

    #[test]
    fn takes_over_orbit_and_photo_cameras_only() {
        for k in ["FreeLook", "RoomFreeLook10T10", "RoomFreeLook8T8", "FishFreeLook", "TpsPhotography", "Photography"] {
            assert!(scene::supported(k), "{k}");
        }
        for k in ["UIBackpack", "ChatHistory", "Dialog", "Phone", "TVShopping", "GachaPage2", "HardFollow"] {
            assert!(!scene::supported(k), "{k}");
        }
        // 拍照和钓鱼不算切换场景
        assert_ne!(place_of("FreeLook"), place_of("RoomFreeLook10T10"));
        assert!(place_of("TpsPhotography").is_none() && place_of("FishFreeLook").is_none());
        // 室外镜头最后借用
        assert!(scene::pair_rank("FreeLook") > scene::pair_rank("Photography"));
    }

    #[test]
    fn borrows_rarely_used_points_first() {
        let mut k = vec!["Photography", "Dialog", "SomethingNew", "TVShopping", "TpsPhotography", "Phone"];
        k.sort_by_key(|x| scene::pair_rank(x));
        assert_eq!(k, ["TVShopping", "Phone", "Dialog", "SomethingNew", "TpsPhotography", "Photography"]);
    }

    // 数据取自游戏内的实际组件
    #[test]
    fn recognises_real_components() {
        let dialog_aim = obj(&[(0x2C, 0.4), (0x48, 0.5), (0x4C, 0.5)], None);
        let tv_aim = obj(&[(0x30, -1.0), (0x48, 0.5), (0x4C, 0.5)], None);
        let dialog_body = obj(&[(0x2C, 2.349), (0x30, 1.05), (0x34, 2.177), (0x5C, 10.303)], Some(1));
        let pov_body = obj(&[(0x30, 0.75), (0x5C, -5.137)], Some(1));
        let pov_aim = obj(&[(0x30, 4.687), (0x38, 300.0), (0x3C, 0.1), (0x40, 0.1), (0x58, -89.0), (0x5C, 89.0)], None);
        for a in [&dialog_aim, &tv_aim] {
            assert!(scene::is_aim(a) && !scene::is_body(a));
        }
        for b in [&dialog_body, &pov_body] {
            assert!(scene::is_body(b) && !scene::is_aim(b));
        }
        assert!(!scene::is_aim(&pov_aim) && !scene::is_body(&pov_aim));
        assert!(!scene::is_aim(&vec![0u8; 0x80]) && !scene::is_body(&vec![0u8; 0x80]));
    }

    #[test]
    fn tiny_orbits_are_a_small_sphere_and_pass_their_own_layout() {
        let o = tiny_orbits();
        for k in 0..3 {
            assert!(((o[k * 2].powi(2) + o[k * 2 + 1].powi(2)).sqrt() - ORBIT_R).abs() < 1e-6);
        }
        assert!(o[0] > o[2] && o[2] > o[4]);
        // 缩小后的轨道不应视为原始数据
        assert!(!scene::orbits_ok(&bytes(&o)));
        assert!(scene::orbits_ok(&bytes(&[4.5, 1.75, 2.5, 3.0, 0.4, 1.3])));
    }

    #[test]
    fn pitch_maps_to_axis() {
        assert!((y_axis_for(0.0) - 0.5).abs() < 1e-6);
        assert!(y_axis_for(-0.5) > 0.5); // 向下看对应高处
        assert!(y_axis_for(0.5) < 0.5);
        assert!((y_axis_for(-(89f32.to_radians().sin())) - 0.98).abs() < 1e-6);
        let s = pitch_span(&[4.5, 1.75, 2.5, 3.0, 0.4, 1.3], 0.75);
        assert!(s > 60.0 && s < 110.0, "{s}");
    }

    #[test]
    fn forward_of_known_camera() {
        // 镜头位于 (12.516,2.436,13.558)，注视 (10.341,1.431,9.507)
        let d = forward([-0.026, 0.964, -0.104, -0.242]);
        let v = [10.341 - 12.516, 1.431 - 2.436, 9.507 - 13.558f32];
        let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2] as f32).sqrt();
        let m = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt(); // 四元数仅三位小数，长度不为 1
        let dot = (d[0] * v[0] + d[1] * v[1] + d[2] * v[2]) / (n * m);
        assert!(dot > 0.9999, "{dot}");
    }
}
