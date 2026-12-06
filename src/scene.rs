// 通过 Unity 的实例 ID 表（Object::ms_IDToPointer）查找对象，避免扫描整个堆
// 表头 {槽数组指针, 掩码, 对象数} 在 .data 中按结构特征定位，不依赖版本
// 槽 24 字节：{u64 hash, i32 id, Object*}
// 运行时创建的对象 ID 为负，只取这些
use crate::mem;
use crate::uicam;
use crate::uiparts::slots;
use std::collections::HashMap;
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

// 已知版本（engine::DEFAULT_HASH）的虚表 RVA
const GO_VT_RVA: u64 = 0x1B04E50;
const NODE: u64 = 24;
// GameObject
const OFF_COMPS: u64 = 0x30;
const OFF_NCOMP: usize = 0x3C;
const OFF_LAYER: usize = 0x40;
const OFF_CACHED: usize = 0x47;
const OFF_NAME: usize = 0x50;
// Component / Transform / Canvas
const OFF_COMP_GO: u64 = 0x28;
const OFF_PARENT: u64 = 0x88;
const OFF_CANVAS_MODE: u64 = 0x38;
const OFF_CANVAS_PLANE: u64 = 0x1E8;
const UI_LAYER: i32 = 5;

pub struct Snapshot {
    pub go_vt: u64,
    /// (地址, 虚表, 当前图层)
    pub ui_camera: Option<(u64, u64, u32)>,
    /// 顺序同 uiparts::slots()
    pub parts: Vec<Option<(u64, String)>>,
    /// (地址, 虚表)
    pub canvas: Option<(u64, u64)>,
    pub secs: f32,
}

fn read_u64(h: HANDLE, a: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if mem::read_bytes(h, a, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

fn heap_ptr(p: u64) -> bool {
    p > 0x10000 && p < 0x7FFF_FFFF_FFFF
}

fn read_str(h: HANDLE, p: u64) -> Option<String> {
    if !heap_ptr(p) {
        return None;
    }
    let mut b = [0u8; 96];
    if !mem::read_bytes(h, p, &mut b) {
        return None;
    }
    let n = b.iter().position(|&c| c == 0)?;
    String::from_utf8(b[..n].to_vec()).ok()
}

/// UnityPlayer.dll 的 .data 和 .rdata 范围
fn sections(h: HANDLE, base: u64) -> Option<((u64, u64), (u64, u64))> {
    let mut hdr = vec![0u8; 0x1000];
    if !mem::read_bytes(h, base, &mut hdr) {
        return None;
    }
    let pe = u32::from_le_bytes(hdr[0x3C..0x40].try_into().ok()?) as usize;
    let n = u16::from_le_bytes(hdr[pe + 6..pe + 8].try_into().ok()?) as usize;
    let opt = u16::from_le_bytes(hdr[pe + 20..pe + 22].try_into().ok()?) as usize;
    let (mut data, mut rdata) = (None, None);
    for k in 0..n {
        let o = pe + 24 + opt + k * 40;
        if o + 40 > hdr.len() {
            break;
        }
        let vs = u32::from_le_bytes(hdr[o + 8..o + 12].try_into().ok()?) as u64;
        let va = u32::from_le_bytes(hdr[o + 12..o + 16].try_into().ok()?) as u64;
        match &hdr[o..o + 8] {
            b".data\0\0\0" => data = Some((base + va, base + va + vs)),
            b".rdata\0\0" => rdata = Some((base + va, base + va + vs)),
            _ => {}
        }
    }
    Some((data?, rdata?))
}

/// 返回所有 ID 为负的对象
fn runtime_objects(h: HANDLE, base: u64, size: u64, rdata: (u64, u64), data: (u64, u64)) -> Option<Vec<u64>> {
    let dlen = (data.1 - data.0) as usize;
    if dlen == 0 || dlen > (16 << 20) {
        return None;
    }
    let mut d = vec![0u8; dlen];
    if !mem::read_bytes(h, data.0, &mut d) {
        return None;
    }
    // 掩码 = (槽数 - 1) * 8
    let mut best: Option<(u64, u64, u32)> = None;
    let mut hdr = [0u8; 16];
    for o in (0..dlen.saturating_sub(8)).step_by(8) {
        let q = u64::from_le_bytes(d[o..o + 8].try_into().unwrap());
        if !heap_ptr(q) || (q >= base && q < base + size) {
            continue;
        }
        if !mem::read_bytes(h, q, &mut hdr) {
            continue;
        }
        let buckets = u64::from_le_bytes(hdr[0..8].try_into().unwrap());
        let mask = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as u64;
        let cnt = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        if !heap_ptr(buckets) || mask % 8 != 0 {
            continue;
        }
        let nodes = mask / 8 + 1;
        if !nodes.is_power_of_two() || nodes < 4096 || nodes > (1 << 25) || cnt as u64 > nodes || cnt < 1000 {
            continue;
        }
        if best.map(|b| cnt > b.2).unwrap_or(true) {
            // 抽查前 256 个槽，对象的虚表应在 UnityPlayer 内
            let mut s = vec![0u8; (256 * NODE) as usize];
            if !mem::read_bytes(h, buckets, &mut s) {
                continue;
            }
            let (mut good, mut bad) = (0, 0);
            for i in 0..256usize {
                let e = &s[i * NODE as usize..(i + 1) * NODE as usize];
                if u32::from_le_bytes(e[0..4].try_into().unwrap()) >= 0xFFFF_FFFE {
                    continue;
                }
                let p = u64::from_le_bytes(e[16..24].try_into().unwrap());
                match read_u64(h, p) {
                    Some(vt) if vt >= rdata.0 && vt < rdata.1 => good += 1,
                    _ => bad += 1,
                }
            }
            if good >= 20 && bad * 10 <= good {
                best = Some((buckets, nodes, cnt));
            }
        }
    }
    let (buckets, nodes, _) = best?;
    let mut out = Vec::new();
    let per = 43_690u64; // 约 1 MB
    let mut buf = vec![0u8; (per * NODE) as usize];
    let mut i = 0u64;
    while i < nodes {
        let n = per.min(nodes - i);
        let bytes = (n * NODE) as usize;
        if mem::read_bytes(h, buckets + i * NODE, &mut buf[..bytes]) {
            for k in 0..n as usize {
                let e = &buf[k * NODE as usize..(k + 1) * NODE as usize];
                if u32::from_le_bytes(e[0..4].try_into().unwrap()) >= 0xFFFF_FFFE {
                    continue;
                }
                let id = i32::from_le_bytes(e[8..12].try_into().unwrap());
                let p = u64::from_le_bytes(e[16..24].try_into().unwrap());
                if id < 0 && heap_ptr(p) {
                    out.push(p);
                }
            }
        }
        i += n;
    }
    Some(out)
}

/// 首个组件的 m_GameObject 指回自身
fn is_go(h: HANDLE, o: u64) -> bool {
    let mut b = [0u8; 0x40];
    if !mem::read_bytes(h, o, &mut b) {
        return false;
    }
    let c = OFF_COMPS as usize;
    let arr = u64::from_le_bytes(b[c..c + 8].try_into().unwrap());
    let n = u16::from_le_bytes([b[OFF_NCOMP], b[OFF_NCOMP + 1]]);
    if !heap_ptr(arr) || n == 0 || n > 64 {
        return false;
    }
    match read_u64(h, arr + 8) {
        Some(c) if heap_ptr(c) => read_u64(h, c + OFF_COMP_GO) == Some(o),
        _ => false,
    }
}

struct Node {
    tr: u64,
    parent_go: u64,
    name: String,
    cached: u8,
    comps: (u64, u16),
}

/// 读取对象表，查找 UICamera、可隐藏的界面和主画布
pub fn snapshot(pid: u32, base: u64, size: u64, known: bool) -> Option<Snapshot> {
    let t0 = Instant::now();
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return None;
        }
        let r = snapshot_inner(h, base, size, known);
        CloseHandle(h);
        r.map(|mut s| {
            s.secs = t0.elapsed().as_secs_f32();
            s
        })
    }
}

/// 返回 GameObject 虚表、Camera 虚表（仅已知版本）和 UI 图层的 GameObject
fn ui_nodes(h: HANDLE, base: u64, size: u64, known: bool) -> Option<(u64, Option<u64>, HashMap<u64, Node>)> {
    let (data, rdata) = sections(h, base)?;
    let objs = runtime_objects(h, base, size, rdata, data)?;

    // 未知版本按出现次数推断 GameObject 虚表
    let mut vts: Vec<u64> = Vec::with_capacity(objs.len());
    let mut by_vt: HashMap<u64, (usize, Vec<u64>)> = HashMap::new();
    for &o in &objs {
        let vt = read_u64(h, o).unwrap_or(0);
        vts.push(vt);
        if vt >= rdata.0 && vt < rdata.1 {
            let e = by_vt.entry(vt).or_insert((0, Vec::new()));
            e.0 += 1;
            if e.1.len() < 6 {
                e.1.push(o);
            }
        }
    }
    let go_vt = if known {
        base + GO_VT_RVA
    } else {
        let mut list: Vec<(&u64, &(usize, Vec<u64>))> = by_vt.iter().collect();
        list.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
        *list.iter().take(30).find(|(_, (_, s))| s.iter().all(|&o| is_go(h, o)))?.0
    };
    let cam_vt = if known { Some(base + uicam::CAMERA_VT_RVA) } else { None };

    let mut nodes: HashMap<u64, Node> = HashMap::new();
    let mut tr_go: HashMap<u64, u64> = HashMap::new();
    let mut gb = [0u8; 0x58];
    for (k, &o) in objs.iter().enumerate() {
        if vts[k] != go_vt || !mem::read_bytes(h, o, &mut gb) {
            continue;
        }
        if i32::from_le_bytes(gb[OFF_LAYER..OFF_LAYER + 4].try_into().unwrap()) != UI_LAYER {
            continue;
        }
        let c = OFF_COMPS as usize;
        let arr = u64::from_le_bytes(gb[c..c + 8].try_into().unwrap());
        let n = u16::from_le_bytes([gb[OFF_NCOMP], gb[OFF_NCOMP + 1]]);
        let tr = match read_u64(h, arr + 8) {
            Some(t) if heap_ptr(t) => t,
            _ => continue,
        };
        let name = read_str(h, u64::from_le_bytes(gb[OFF_NAME..OFF_NAME + 8].try_into().unwrap())).unwrap_or_default();
        nodes.insert(o, Node { tr, parent_go: 0, name, cached: gb[OFF_CACHED], comps: (arr, n) });
        tr_go.insert(tr, o);
    }
    let keys: Vec<u64> = nodes.keys().copied().collect();
    for g in keys {
        let tr = nodes[&g].tr;
        if let Some(p) = read_u64(h, tr + OFF_PARENT) {
            if let Some(&pg) = tr_go.get(&p) {
                nodes.get_mut(&g).unwrap().parent_go = pg;
            }
        }
    }
    Some((go_vt, cam_vt, nodes))
}

/// 从根到该对象的路径
fn path_of(nodes: &HashMap<u64, Node>, g: u64) -> String {
    let mut parts = Vec::new();
    let mut cur = g;
    for _ in 0..48 {
        match nodes.get(&cur) {
            Some(n) => {
                parts.push(n.name.as_str());
                cur = n.parent_go;
            }
            None => break,
        }
    }
    parts.reverse();
    parts.join("/")
}

/// 调试：所有 UI 对象的路径和显示状态
pub fn ui_paths(pid: u32, base: u64, size: u64, known: bool) -> Option<Vec<String>> {
    unsafe {
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return None;
        }
        let r = ui_nodes(h, base, size, known).map(|(_, _, nodes)| {
            let mut v: Vec<String> = nodes.iter().map(|(&g, n)| format!("{}  [{}]", path_of(&nodes, g), n.cached)).collect();
            v.sort();
            v
        });
        CloseHandle(h);
        r
    }
}

fn snapshot_inner(h: HANDLE, base: u64, size: u64, known: bool) -> Option<Snapshot> {
    let (go_vt, cam_vt, nodes) = ui_nodes(h, base, size, known)?;
    let mut ui_camera = None;

    // UICamera
    let mut cbuf = vec![0u8; uicam::SPAN];
    for n in nodes.values() {
        if n.name != "UICamera" {
            continue;
        }
        for k in 1..n.comps.1.min(16) as u64 {
            let c = match read_u64(h, n.comps.0 + k * 16 + 8) {
                Some(c) if heap_ptr(c) => c,
                _ => continue,
            };
            let vt = read_u64(h, c).unwrap_or(0);
            let is_cam = match cam_vt {
                Some(v) => vt == v,
                None => mem::read_bytes(h, c, &mut cbuf) && uicam::looks_like_camera(&cbuf, 0),
            };
            if is_cam {
                let mask = mem::read_i32(h, c + uicam::OFF_MASK).unwrap_or(0) as u32;
                if mask != 0 {
                    ui_camera = Some((c, vt, mask));
                }
            }
        }
    }

    // 按路径后缀匹配，多个时取正在显示的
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
    let mut parts = Vec::new();
    for (_, suffix) in slots() {
        let last = suffix.rsplit('/').next().unwrap();
        let mut best: Option<u64> = None;
        for (&g, n) in &nodes {
            if n.name == last && ends_with(g, suffix) && (best.is_none() || (n.cached == 1 && nodes[&best.unwrap()].cached != 1)) {
                best = Some(g);
            }
        }
        parts.push(best.map(|g| (g, nodes[&g].name.clone())));
    }

    // 主画布 UIRoot/Canvas，Screen Space - Camera 模式
    let mut canvas = None;
    for n in nodes.values() {
        if n.name != "Canvas" || nodes.get(&n.parent_go).map(|p| p.name.as_str()) != Some("UIRoot") {
            continue;
        }
        for k in 0..n.comps.1.min(16) as u64 {
            let c = match read_u64(h, n.comps.0 + k * 16 + 8) {
                Some(c) if heap_ptr(c) => c,
                _ => continue,
            };
            let mode = mem::read_i32(h, c + OFF_CANVAS_MODE);
            let plane = mem::read_i32(h, c + OFF_CANVAS_PLANE).map(|v| f32::from_bits(v as u32)).unwrap_or(0.0);
            if mode == Some(1) && plane.is_finite() && plane > 0.01 && plane < 10000.0 {
                canvas = Some((c, read_u64(h, c).unwrap_or(0)));
                break;
            }
        }
    }

    Some(Snapshot { go_vt, ui_camera, parts, canvas, secs: 0.0 })
}

// 调试：场景快照，用于对比模式切换前后的变化

pub struct GoState {
    pub path: String,
    pub layer: i32,
    pub me: u8,
    pub cached: u8,
}

pub struct State {
    pub cams: Vec<String>,
    pub gos: HashMap<u64, GoState>,
}

pub fn state(pid: u32, base: u64, size: u64) -> Option<State> {
    unsafe {
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return None;
        }
        let r = state_inner(h, base, size);
        CloseHandle(h);
        r
    }
}

fn state_inner(h: HANDLE, base: u64, size: u64) -> Option<State> {
    let (data, rdata) = sections(h, base)?;
    let objs = runtime_objects(h, base, size, rdata, data)?;
    let (go_vt, cam_vt) = (base + GO_VT_RVA, base + uicam::CAMERA_VT_RVA);
    let mut cams_at = Vec::new();
    let mut raw: HashMap<u64, (u64, i32, u8, u8, String)> = HashMap::new(); // go -> (tr, layer, self, cached, name)
    let mut tr_go: HashMap<u64, u64> = HashMap::new();
    let mut gb = [0u8; 0x58];
    for &o in &objs {
        let vt = read_u64(h, o).unwrap_or(0);
        if vt == cam_vt {
            cams_at.push(o);
            continue;
        }
        if vt != go_vt || !mem::read_bytes(h, o, &mut gb) {
            continue;
        }
        let c = OFF_COMPS as usize;
        let arr = u64::from_le_bytes(gb[c..c + 8].try_into().unwrap());
        let tr = read_u64(h, arr + 8).unwrap_or(0);
        let layer = i32::from_le_bytes(gb[OFF_LAYER..OFF_LAYER + 4].try_into().unwrap());
        let name = read_str(h, u64::from_le_bytes(gb[OFF_NAME..OFF_NAME + 8].try_into().unwrap())).unwrap_or_default();
        raw.insert(o, (tr, layer, gb[OFF_CACHED - 1], gb[OFF_CACHED], name));
        if heap_ptr(tr) {
            tr_go.insert(tr, o);
        }
    }
    let mut parent: HashMap<u64, u64> = HashMap::new();
    for (&g, v) in &raw {
        if let Some(p) = read_u64(h, v.0 + OFF_PARENT) {
            if let Some(&pg) = tr_go.get(&p) {
                parent.insert(g, pg);
            }
        }
    }
    let mut gos = HashMap::new();
    for (&g, v) in &raw {
        let mut names = vec![v.4.as_str()];
        let mut cur = g;
        for _ in 0..48 {
            match parent.get(&cur) {
                Some(&p) => {
                    names.push(raw[&p].4.as_str());
                    cur = p;
                }
                None => break,
            }
        }
        names.reverse();
        gos.insert(g, GoState { path: names.join("/"), layer: v.1, me: v.2, cached: v.3 });
    }
    let mut cams = Vec::new();
    for c in cams_at {
        let mut b = vec![0u8; 0x540];
        if !mem::read_bytes(h, c, &mut b) {
            continue;
        }
        let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let go = u64::from_le_bytes(b[0x28..0x30].try_into().unwrap());
        let name = raw.get(&go).map(|x| x.4.clone()).unwrap_or_else(|| "?".into());
        cams.push(format!(
            "camera '{}' 0x{:X}: enabled {} mask 0x{:08X} depth {} fov {} near {} far {} ortho {} rect {},{},{},{}",
            name, c, b[0x30], u32::from_le_bytes(b[0x444..0x448].try_into().unwrap()), f(0x44C), f(0x188), f(0x46C), f(0x470), b[0x52B],
            f(0x434), f(0x438), f(0x43C), f(0x440)
        ));
    }
    cams.sort();
    Some(State { cams, gos })
}
pub fn go_name(h: HANDLE, go: u64) -> Option<String> {
    read_str(h, read_u64(h, go + OFF_NAME as u64)?)
}

/// 调试：主摄像机的 (Camera, GameObject)
pub fn main_camera(pid: u32, base: u64, size: u64) -> Option<(u64, u64)> {
    unsafe {
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return None;
        }
        let r = (|| {
            let (data, rdata) = sections(h, base)?;
            let objs = runtime_objects(h, base, size, rdata, data)?;
            let cam_vt = base + uicam::CAMERA_VT_RVA;
            for o in objs {
                if read_u64(h, o) != Some(cam_vt) {
                    continue;
                }
                let go = read_u64(h, o + OFF_COMP_GO)?;
                if go_name(h, go).map(|n| n.starts_with("MainCamera")).unwrap_or(false) {
                    return Some((o, go));
                }
            }
            None
        })();
        CloseHandle(h);
        r
    }
}
/// 第一个是 Transform
pub fn go_components(h: HANDLE, go: u64) -> Vec<u64> {
    let mut v = Vec::new();
    let mut b = [0u8; 0x40];
    if !mem::read_bytes(h, go, &mut b) {
        return v;
    }
    let c = OFF_COMPS as usize;
    let arr = u64::from_le_bytes(b[c..c + 8].try_into().unwrap());
    let n = u16::from_le_bytes([b[OFF_NCOMP], b[OFF_NCOMP + 1]]) as u64;
    for k in 0..n.min(32) {
        if let Some(p) = read_u64(h, arr + k * 16 + 8) {
            if heap_ptr(p) {
                v.push(p);
            }
        }
    }
    v
}

/// 读取 C 字符串
pub fn cstr(h: HANDLE, p: u64) -> Option<String> {
    read_str(h, p)
}

/// Cinemachine 虚拟摄像机
pub struct Vcam {
    pub key: String,
    pub native: u64,
    pub managed: u64,
    pub rigs: Vec<u64>,
    /// 上中下三条轨道：(引用地址, 数组对象)
    pub orbits: Option<(u64, u64)>,
    /// 顺序同 rigs
    pub rig_parts: Vec<RigParts>,
    /// 第一人称拍照镜头的 Transposer
    pub pov_body: Option<(u64, u64)>,
    /// 结构不完整的原因
    pub note: String,
}

/// (引擎组件, C# 对象)
pub struct RigParts {
    pub aim: (u64, u64),
    pub body: (u64, u64),
}

fn fat(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn within(v: f32, lo: f32, hi: f32) -> bool {
    v.is_finite() && v >= lo && v <= hi
}

/// Transposer：+0x28 绑定模式，+0x2C 偏移，+0x38 阻尼
pub fn is_body(b: &[u8]) -> bool {
    b.len() >= 0x70
        && (1..=5).contains(&i32::from_le_bytes(b[0x28..0x2C].try_into().unwrap()))
        && (0..3).all(|k| within(fat(b, 0x2C + k * 4), -100.0, 100.0) && within(fat(b, 0x38 + k * 4), 0.0, 20.0))
}

/// Composer：+0x28 注视偏移，+0x40 阻尼，+0x48 屏幕位置，+0x50 死区，+0x58 软区
pub fn is_aim(b: &[u8]) -> bool {
    b.len() >= 0x70
        && !is_body(b)
        && (0..3).all(|k| within(fat(b, 0x28 + k * 4), -10.0, 10.0))
        && within(fat(b, 0x40), 0.0, 20.0)
        && within(fat(b, 0x44), 0.0, 20.0)
        && within(fat(b, 0x48), 0.05, 0.95)
        && within(fat(b, 0x4C), 0.05, 0.95)
        && (0..4).all(|k| within(fat(b, 0x50 + k * 4), 0.0, 2.0))
}

/// 校验三条轨道的 (高度, 半径)
pub fn orbits_ok(b: &[u8]) -> bool {
    b.len() >= 24
        && (0..3).all(|k| within(fat(b, k * 8), -50.0, 50.0) && within(fat(b, k * 8 + 4), 0.0, 50.0))
        && (0..3).any(|k| fat(b, k * 8 + 4) > 0.3)
        && fat(b, 0) > fat(b, 16)
}

/// 查找 Composer 和 Transposer，同类多于一个视为无法识别
fn rig_parts_of(h: HANDLE, cm: u64) -> (Option<(u64, u64)>, Option<(u64, u64)>) {
    let (mut aims, mut bodies) = (Vec::new(), Vec::new());
    for n in go_components(h, cm).into_iter().skip(1) {
        let m = match managed_of(h, n) {
            Some(m) => m,
            None => continue,
        };
        let mut b = [0u8; 0x80];
        if !mem::read_bytes(h, m, &mut b) {
            continue;
        }
        if is_body(&b) {
            bodies.push((n, m));
        } else if is_aim(&b) {
            aims.push((n, m));
        }
    }
    let one = |v: Vec<(u64, u64)>| if v.len() == 1 { Some(v[0]) } else { None };
    (one(aims), one(bodies))
}

/// 查找指向轨道数组的引用
fn find_orbits(h: HANDLE, managed: u64) -> Option<(u64, u64)> {
    let mut hits = Vec::new();
    for off in (0x1D8..0x300u64).step_by(8) {
        let arr = match read_u64(h, managed + off) {
            Some(p) if heap_ptr(p) => p,
            _ => continue,
        };
        // C# 数组：+0x10 bounds，+0x18 长度，+0x20 数据
        if read_u64(h, arr + 0x10) != Some(0) || read_u64(h, arr + 0x18) != Some(3) {
            continue;
        }
        let mut b = [0u8; 24];
        if mem::read_bytes(h, arr + 0x20, &mut b) && orbits_ok(&b) {
            hits.push((managed + off, arr));
        }
    }
    hits.dedup_by_key(|x| x.1);
    if hits.len() == 1 {
        Some(hits[0])
    } else {
        None
    }
}

pub struct CamRig {
    pub cam_go: u64,
    pub vcams: Vec<Vcam>,
    /// 按使用频率从低到高
    pub pairs: Vec<Pair>,
    /// 所有虚拟摄像机：(名称, 引擎组件)
    pub all: Vec<(String, u64)>,
}

/// 可接管的镜头：环绕镜头和两种拍照镜头，不含界面镜头
pub fn supported(key: &str) -> bool {
    key.contains("FreeLook") || key == "TpsPhotography" || key == "Photography"
}

/// 镜头的跟随点和注视点（C# Transform），镜头空闲时游戏不会修改
#[derive(Clone)]
pub struct Pair {
    pub key: String,
    /// 所属的虚拟摄像机，可能尚未创建
    pub vcam: Option<u64>,
    pub follow_m: u64,
    pub lookat_m: u64,
}

/// 借用优先级，越少用越靠前
pub fn pair_rank(key: &str) -> usize {
    const ORDER: [&str; 13] = [
        "TVShopping", "GachaPage2", "CurioShopPage1", "CodexScene", "Selfie", "FishSprintLeft", "FishSprintR", "ChatHistory",
        "HardFollow", "FishFreeLook", "Phone", "UIBackpack", "Dialog",
    ];
    match key {
        "TpsPhotography" => 100,
        "Photography" => 101,
        // 室外镜头，仅在室内时空闲
        "FreeLook" => 102,
        _ => ORDER.iter().position(|k| *k == key).unwrap_or(50),
    }
}

/// 单位变换，子对象的本地坐标等于世界坐标
fn is_identity(h: HANDLE, go: u64) -> bool {
    let mut b = [0u8; 48];
    match crate::uiparts::trs_entry(h, go) {
        Some(e) if mem::read_bytes(h, e, &mut b) => {
            (0..3).all(|k| fat(&b, k * 4).abs() < 0.001 && fat(&b, 16 + k * 4).abs() < 0.001 && (fat(&b, 32 + k * 4) - 1.0).abs() < 0.001)
        }
        _ => false,
    }
}

/// 引擎组件对应的 C# 对象，校验双向引用
pub fn managed_of(h: HANDLE, native: u64) -> Option<u64> {
    let m = read_u64(h, native + 0x20)?;
    if heap_ptr(m) && read_u64(h, m + 0x10) == Some(native) {
        Some(m)
    } else {
        None
    }
}

/// C# Transform 所在的 GameObject
pub fn go_of_managed_transform(h: HANDLE, m: u64) -> Option<u64> {
    let native = read_u64(h, m + 0x10)?;
    if read_u64(h, native + 0x20) != Some(m) {
        return None;
    }
    read_u64(h, native + OFF_COMP_GO)
}

/// 查找主摄像机、可接管的虚拟摄像机和可借用的点，失败返回原因
pub fn camera_rig(pid: u32, base: u64, size: u64) -> Result<CamRig, String> {
    let st = state(pid, base, size).ok_or("读不到对象表")?;
    unsafe {
        let h = OpenProcess(0x0010 | 0x0400, 0, pid);
        if h.is_null() {
            return Err("打不开游戏进程".to_string());
        }
        let r = (|| {
            let by_path: HashMap<&str, u64> = st.gos.iter().map(|(&a, g)| (g.path.as_str(), a)).collect();
            let find = |p: &str| by_path.get(p).copied();
            let mut keys: Vec<&str> = by_path.keys().filter_map(|p| p.strip_prefix("CameraRoot/")).filter(|p| !p.contains('/')).map(|p| p.strip_suffix("Root").unwrap_or(p)).collect();
            keys.sort_by_key(|k| (pair_rank(k), *k));
            let have = || if keys.is_empty() { "没有任何镜头".to_string() } else { format!("现有镜头：{}", keys.join("、")) };
            let cam_go = find("MainCamera(Clone)").ok_or_else(|| format!("没有主摄像机，可能还没进游戏（{}）", have()))?;
            let mut vcams = Vec::new();
            for key in keys.iter().copied().filter(|k| supported(k)) {
                let prefix = format!("CameraRoot/{}Root/", key);
                let (go, path) = match st.gos.iter().find(|(_, g)| g.path.starts_with(&prefix) && g.path.matches('/').count() == 2 && g.path.rsplit('/').next().unwrap_or("").starts_with("Cam")) {
                    Some((&a, g)) => (a, g.path.clone()),
                    None => continue,
                };
                let native = match go_components(h, go).get(1) {
                    Some(&n) => n,
                    None => continue,
                };
                let managed = match managed_of(h, native) {
                    Some(m) => m,
                    None => continue,
                };
                let (mut rigs, mut rig_parts) = (Vec::new(), Vec::new());
                let mut note = String::new();
                for rig in ["TopRig", "MiddleRig", "BottomRig"] {
                    if let Some(rg) = find(&format!("{}/{}", path, rig)) {
                        if let Some(m) = go_components(h, rg).get(1).and_then(|&n| managed_of(h, n)) {
                            rigs.push(m);
                            match find(&format!("{}/{}/cm", path, rig)).map(|cm| rig_parts_of(h, cm)) {
                                Some((Some(aim), Some(body))) => rig_parts.push(RigParts { aim, body }),
                                Some((a, b)) => note += &format!("{} 没认出{}{}；", rig, if a.is_none() { "瞄准组件" } else { "" }, if b.is_none() { "跟随组件" } else { "" }),
                                None => note += &format!("{} 没有 cm；", rig),
                            }
                        }
                    }
                }
                let orbits = if rigs.is_empty() { None } else { find_orbits(h, managed) };
                if !rigs.is_empty() && orbits.is_none() {
                    note += "没找到轨道数据；";
                }
                let pov_body = if rigs.is_empty() { find(&format!("{}/cm", path)).and_then(|cm| rig_parts_of(h, cm).1) } else { None };
                vcams.push(Vcam { key: key.to_string(), native, managed, rigs, orbits, rig_parts, pov_body, note });
            }
            if vcams.is_empty() {
                return Err(format!("没有可以接管的镜头，可能还没进游戏（{}）", have()));
            }
            // 正在使用的镜头在借用时排除
            let (mut pairs, mut skipped) = (Vec::new(), Vec::new());
            let root_ok = find("CameraRoot").map(|g| is_identity(h, g)).unwrap_or(false);
            if root_ok {
                for key in keys.iter() {
                    let dir = format!("CameraRoot/{}Root", key);
                    let wrap = |name: &str| find(&format!("{}/{}{}", dir, key, name)).and_then(|g| go_components(h, g).first().copied()).and_then(|n| managed_of(h, n));
                    if let (Some(rg), Some(follow_m), Some(lookat_m)) = (find(&dir), wrap("Follow"), wrap("LookAt")) {
                        if !is_identity(h, rg) {
                            skipped.push(*key);
                            continue;
                        }
                        let prefix = format!("{}/Cam", dir);
                        let vcam = by_path.iter().find(|(p, _)| p.starts_with(&prefix) && p.matches('/').count() == 2).and_then(|(_, &g)| go_components(h, g).get(1).copied());
                        pairs.push(Pair { key: key.to_string(), vcam, follow_m, lookat_m });
                    }
                }
            }
            if pairs.is_empty() {
                let why = if !root_ok { "镜头根对象不在原点".to_string() } else if !skipped.is_empty() { format!("{} 不在原点", skipped.join("、")) } else { "都还没创建".to_string() };
                return Err(format!("没有可以借的点：{}（{}）", why, have()));
            }
            let all = keys
                .iter()
                .filter_map(|key| {
                    let prefix = format!("CameraRoot/{}Root/Cam", key);
                    let go = by_path.iter().find(|(p, _)| p.starts_with(&prefix) && p.matches('/').count() == 2).map(|(_, &g)| g)?;
                    Some((key.to_string(), *go_components(h, go).get(1)?))
                })
                .collect();
            Ok(CamRig { cam_go, vcams, pairs, all })
        })();
        CloseHandle(h);
        r
    }
}