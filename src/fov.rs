// 视野（FOV）
//
// 拍照时游戏每帧写入虚拟摄像机的 FOV。FreeLook 的 m_CommonLens 开启时，外层镜头参数会同步到三个 rig，
// 画面使用 rig 的参数，因此关闭 m_CommonLens 并修改 rig 的 FOV，恢复时重新开启。
// 第一人称拍照镜头没有 rig，不支持。
use crate::mem;
use crate::scene::{self, CamRig, Vcam};
use crate::uicam::{Ev, GameRef, CAMERA_VT_RVA};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;

pub const MIN: f32 = 5.0;
pub const MAX: f32 = 100.0;
/// 每秒约 2.2 倍（e^0.8）
const ZOOM_RATE: f32 = 0.8;

/// m_CommonLens，其后为 FOV、正交大小、近平面、远平面
const COMMON: u64 = 0xB8;
const OUTER_FOV: u64 = 0xBC;
/// rig 的镜头参数，顺序相同
const RIG_FOV: u64 = 0xB8;
/// Camera 实际使用的 FOV
const CAMERA_FOV: u64 = 0x188;

/// guard：写入前需保持不变的 (地址, 值)
struct Lens {
    managed: u64,
    native: u64,
    rigs: Vec<u64>,
    guard: Vec<(u64, u64)>,
}

impl Lens {
    fn alive(&self, h: HANDLE) -> bool {
        self.guard.iter().all(|&(a, v)| mem::read_bytes_u64(h, a) == Some(v))
    }
}

pub struct Fov {
    /// 面板设置
    pub set_on: bool,
    pub set_val: i32,
    /// 自由视角中的临时变焦
    pub zoom: Option<f32>,
    /// 已写入但画面未变化
    pub failed: bool,
    /// 当前镜头不支持
    pub unsupported: bool,
    lens: Vec<Lens>,
    last: Option<f32>,
    /// (下次校验时间, 已校验次数)
    check: Option<(Instant, u32)>,
    told_ok: bool,
    told: Vec<String>,
    log: Vec<String>,
}

fn rf(h: HANDLE, a: u64) -> f32 {
    mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN)
}

fn is_on(h: HANDLE, native: u64) -> bool {
    mem::read_bytes_u64(h, native + 0x30).map(|x| x as u8) == Some(1)
}

fn f32s(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// 校验镜头参数，outer 从 m_CommonLens 开始
fn lens_ok(outer: &[u8], rigs: &[Vec<u8>]) -> Result<(), &'static str> {
    // 上次未正常退出时可能为 0
    if outer.len() < 20 || outer[0] > 1 || outer[1..4] != [0, 0, 0] {
        return Err("共用开关的数据不对");
    }
    let sane = |v: &[f32]| v.iter().all(|x| x.is_finite()) && v[0] > 1.0 && v[0] < 179.0 && v[1] > 0.0 && v[2] > 0.0 && v[2] < 10.0 && v[3] > v[2] && v[3] < 1e6;
    let o = f32s(&outer[4..20]);
    if !sane(&o) {
        return Err("镜头参数不对");
    }
    if rigs.len() != 3 {
        return Err("轨道不是三条");
    }
    for r in rigs {
        let r = f32s(r);
        if r.len() != 4 || !sane(&r) || r[1..] != o[1..] {
            return Err("轨道的镜头参数和外层对不上");
        }
    }
    Ok(())
}

fn zoomed(cur: f32, dir: f32, dt: f32) -> f32 {
    (cur * (dir * ZOOM_RATE * dt).exp()).clamp(MIN, MAX)
}

impl Fov {
    pub fn new(on: bool, val: i32) -> Fov {
        Fov {
            set_on: on,
            set_val: val,
            zoom: None,
            failed: false,
            unsupported: false,
            lens: Vec::new(),
            last: None,
            check: None,
            told_ok: false,
            told: Vec::new(),
            log: Vec::new(),
        }
    }

    /// None 表示使用游戏默认值
    pub fn want(&self) -> Option<f32> {
        self.zoom.or(if self.set_on { Some(self.set_val as f32) } else { None })
    }

    fn take(h: HANDLE, v: &Vcam) -> Result<Lens, &'static str> {
        let read = |a: u64, n: usize| {
            let mut b = vec![0u8; n];
            if mem::read_bytes(h, a, &mut b) {
                Ok(b)
            } else {
                Err("读不到镜头参数")
            }
        };
        let mut guard = vec![(v.managed + 0x10, v.native)];
        let mut rigs = Vec::new();
        for &r in &v.rigs {
            let native = mem::read_bytes_u64(h, r + 0x10).filter(|&n| mem::read_bytes_u64(h, n + 0x20) == Some(r)).ok_or("轨道对象不对")?;
            guard.push((r + 0x10, native));
            rigs.push(read(r + RIG_FOV, 16)?);
        }
        lens_ok(&read(v.managed + COMMON, 20)?, &rigs)?;
        let l = Lens { managed: v.managed, native: v.native, rigs: v.rigs.clone(), guard };
        if l.alive(h) {
            Ok(l)
        } else {
            Err("镜头对象不对")
        }
    }

    /// 接管镜头并写入 FOV
    fn apply(&mut self, h: HANDLE, rig: &CamRig, want: f32) {
        self.lens.retain(|l| l.alive(h));
        for v in rig.vcams.iter().filter(|v| v.rigs.len() == 3) {
            if self.lens.iter().any(|l| l.managed == v.managed) {
                continue;
            }
            match Self::take(h, v) {
                Ok(l) => {
                    self.lens.push(l);
                    self.log.push(format!("视野接管了镜头 {}（游戏的值是 {:.1}°）。", v.key, rf(h, v.managed + OUTER_FOV)));
                }
                // 未启用的镜头可能尚未就绪，暂不记录
                Err(why) => {
                    if is_on(h, v.native) && !self.told.contains(&v.key) {
                        self.log.push(format!("镜头 {} 改不了视野：{}。", v.key, why));
                        self.told.push(v.key.clone());
                    }
                }
            }
        }
        for l in &self.lens {
            let mut b = [0u8; 1];
            if mem::read_bytes(h, l.managed + COMMON, &mut b) && b[0] != 0 {
                mem::write_bytes(h, l.managed + COMMON, &[0]);
            }
            for &r in &l.rigs {
                if rf(h, r + RIG_FOV) != want {
                    mem::write_bytes(h, r + RIG_FOV, &want.to_le_bytes());
                }
            }
        }
    }

    /// 返回是否有修改被还原
    pub fn release(&mut self, h: HANDLE) -> bool {
        let had = !self.lens.is_empty();
        for l in self.lens.drain(..) {
            if !l.alive(h) {
                continue;
            }
            let v = rf(h, l.managed + OUTER_FOV);
            if v > 1.0 && v < 179.0 {
                for &r in &l.rigs {
                    mem::write_bytes(h, r + RIG_FOV, &v.to_le_bytes());
                }
            }
            mem::write_bytes(h, l.managed + COMMON, &[1]);
        }
        self.last = None;
        self.check = None;
        self.told_ok = false;
        self.failed = false;
        self.unsupported = false;
        had
    }

    /// 每 0.5 秒及设置变化时调用
    pub fn sync(&mut self, g: &GameRef, rig: &CamRig, ev: &mut Vec<Ev>) {
        match self.want() {
            None => {
                if self.release(g.h) {
                    self.log.push("视野还给游戏。".to_string());
                }
            }
            Some(want) => {
                self.apply(g.h, rig, want);
                if self.last != Some(want) {
                    self.last = Some(want);
                    self.check = Some((Instant::now() + Duration::from_millis(1500), 0));
                }
                self.unsupported = rig.vcams.iter().any(|v| v.rigs.len() != 3 && is_on(g.h, v.native));
                self.verify(g, rig, want);
            }
        }
        ev.extend(self.log.drain(..).map(Ev::Log));
    }

    /// 校验画面的 FOV 是否生效
    fn verify(&mut self, g: &GameRef, rig: &CamRig, want: f32) {
        let n = match self.check {
            Some((at, n)) if Instant::now() >= at => n,
            _ => return,
        };
        // 当前为界面镜头，稍后再校验
        if !self.lens.iter().any(|l| is_on(g.h, l.native)) {
            self.check = Some((Instant::now() + Duration::from_secs(2), n));
            return;
        }
        let cam = scene::go_components(g.h, rig.cam_go).into_iter().find(|&c| mem::read_bytes_u64(g.h, c) == Some(g.base + CAMERA_VT_RVA));
        let now = match cam {
            Some(c) => rf(g.h, c + CAMERA_FOV),
            None => {
                self.check = None;
                return;
            }
        };
        if (now - want).abs() < 0.6 {
            self.failed = false;
            self.check = None;
            if !self.told_ok {
                self.told_ok = true;
                self.log.push(format!("视野已生效（设定 {:.1}°，画面 {:.1}°）。", want, now));
            }
        } else if n >= 3 {
            // 镜头切换有过渡，多次校验后再判定
            self.failed = true;
            self.check = None;
            self.log.push(format!("视野没有生效（设定 {:.1}°，画面 {:.1}°）。", want, now));
        } else {
            self.check = Some((Instant::now() + Duration::from_secs(1), n + 1));
        }
    }

    /// dir：-1 拉近，1 拉远
    pub fn zoom_by(&mut self, h: HANDLE, rig: &CamRig, dir: f32, dt: f32) {
        let live = rig.vcams.iter().find(|v| v.rigs.len() == 3 && is_on(h, v.native));
        let cur = match (self.want(), live) {
            (_, None) => return,
            (Some(v), _) => v,
            (None, Some(v)) => rf(h, v.managed + OUTER_FOV),
        };
        if cur > 1.0 && cur < 179.0 {
            let v = zoomed(cur, dir, dt);
            self.zoom = Some(v);
            self.apply(h, rig, v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn outer(common: u8, v: &[f32]) -> Vec<u8> {
        let mut o = vec![common, 0, 0, 0];
        o.extend(b(v));
        o
    }

    #[test]
    fn accepts_the_real_lenses() {
        // 游戏内的实际数值
        for fov in [30.0, 28.0, 27.985] {
            let l = [fov, 10.0, 0.15, 500.0];
            assert!(lens_ok(&outer(1, &l), &vec![b(&l); 3]).is_ok());
        }
        // 未正常退出时的残留状态
        assert!(lens_ok(&outer(0, &[30.0, 10.0, 0.15, 500.0]), &vec![b(&[60.0, 10.0, 0.15, 500.0]); 3]).is_ok());
    }

    #[test]
    fn refuses_anything_else() {
        let l = [30.0, 10.0, 0.15, 500.0];
        assert!(lens_ok(&outer(7, &l), &vec![b(&l); 3]).is_err());
        assert!(lens_ok(&outer(1, &l), &vec![b(&l); 2]).is_err());
        assert!(lens_ok(&outer(1, &[f32::NAN, 10.0, 0.15, 500.0]), &vec![b(&l); 3]).is_err());
        assert!(lens_ok(&outer(1, &l), &vec![b(&[30.0, 10.0, 0.3, 500.0]); 3]).is_err());
        assert!(lens_ok(&[1, 0, 0], &vec![b(&l); 3]).is_err());
    }

    #[test]
    fn zoom_is_smooth_and_bounded() {
        let mut v = 30.0;
        for _ in 0..60 {
            v = zoomed(v, -1.0, 1.0 / 60.0);
        }
        assert!((v - 30.0 / 0.8f32.exp()).abs() < 0.01);
        assert_eq!(zoomed(MIN, -1.0, 1.0), MIN);
        assert_eq!(zoomed(MAX, 1.0, 1.0), MAX);
    }

    #[test]
    fn zoom_overrides_the_panel_setting_until_cleared() {
        let mut f = Fov::new(true, 45);
        assert_eq!(f.want(), Some(45.0));
        f.zoom = Some(20.0);
        assert_eq!(f.want(), Some(20.0));
        f.zoom = None;
        f.set_on = false;
        assert_eq!(f.want(), None);
    }
}
