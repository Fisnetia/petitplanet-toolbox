// 进程、模块、内存读写，以及帧率地址的自动分析
use crate::util::{from_wide, w};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{VirtualQueryEx, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleBaseNameW, GetModuleFileNameExW, GetModuleInformation,
    LIST_MODULES_64BIT, MODULEINFO,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetForegroundWindow, GetWindowThreadProcessId};

/// VM_READ | VM_WRITE | VM_OPERATION | QUERY_INFORMATION | SYNCHRONIZE
const ACCESS: u32 = 0x0010 | 0x0020 | 0x0008 | 0x0400 | 0x0010_0000;

pub fn open_game(pid: u32) -> HANDLE {
    unsafe { OpenProcess(ACCESS, 0, pid) }
}

pub fn close(h: HANDLE) {
    if !h.is_null() {
        unsafe {
            CloseHandle(h);
        }
    }
}

pub fn has_exited(h: HANDLE) -> bool {
    unsafe { WaitForSingleObject(h, 0) == 0 }
}

pub fn read_i32(h: HANDLE, addr: u64) -> Option<i32> {
    let mut v: i32 = 0;
    let mut n: usize = 0;
    let ok = unsafe {
        ReadProcessMemory(h, addr as *const c_void, &mut v as *mut i32 as *mut c_void, 4, &mut n)
    };
    if ok != 0 && n == 4 {
        Some(v)
    } else {
        None
    }
}

pub fn write_i32(h: HANDLE, addr: u64, v: i32) -> bool {
    let mut n: usize = 0;
    let ok = unsafe {
        WriteProcessMemory(h, addr as *const c_void, &v as *const i32 as *const c_void, 4, &mut n)
    };
    ok != 0 && n == 4
}

pub fn read_bytes_u64(h: HANDLE, addr: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if read_bytes(h, addr, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

pub fn write_bytes(h: HANDLE, addr: u64, v: &[u8]) -> bool {
    let mut n: usize = 0;
    let ok = unsafe { WriteProcessMemory(h, addr as *const c_void, v.as_ptr() as *const c_void, v.len(), &mut n) };
    ok != 0 && n == v.len()
}

pub fn read_bytes(h: HANDLE, addr: u64, buf: &mut [u8]) -> bool {
    let mut n: usize = 0;
    let ok = unsafe {
        ReadProcessMemory(h, addr as *const c_void, buf.as_mut_ptr() as *mut c_void, buf.len(), &mut n)
    };
    ok != 0 && n == buf.len()
}

pub fn find_process(exe: &str) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                if from_wide(&e.szExeFile).eq_ignore_ascii_case(exe) {
                    found = Some(e.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

/// 按窗口类名 UnityWndClass 查找并核对进程名，比进程快照快得多
pub fn find_game_window(exe: &str) -> Option<u32> {
    unsafe {
        let cls = w("UnityWndClass");
        let mut hwnd = std::ptr::null_mut();
        loop {
            hwnd = FindWindowExW(std::ptr::null_mut(), hwnd, cls.as_ptr(), std::ptr::null());
            if hwnd.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                continue;
            }
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                continue;
            }
            let path = image_path(h);
            CloseHandle(h);
            if path.rsplit('\\').next().unwrap_or("").eq_ignore_ascii_case(exe) {
                return Some(pid);
            }
        }
    }
}

/// 模块的 (基址, 大小, 路径)
pub fn find_module(h: HANDLE, name: &str) -> Option<(u64, u64, String)> {
    unsafe {
        let mut mods: Vec<HMODULE> = vec![std::ptr::null_mut(); 1024];
        let mut needed: u32 = 0;
        let cb = (mods.len() * size_of::<HMODULE>()) as u32;
        if EnumProcessModulesEx(h, mods.as_mut_ptr(), cb, &mut needed, LIST_MODULES_64BIT) == 0 {
            return None;
        }
        let count = (needed as usize / size_of::<HMODULE>()).min(mods.len());
        let mut buf = [0u16; 512];
        for &m in &mods[..count] {
            let n = GetModuleBaseNameW(h, m, buf.as_mut_ptr(), buf.len() as u32);
            if n == 0 || !String::from_utf16_lossy(&buf[..n as usize]).eq_ignore_ascii_case(name) {
                continue;
            }
            let mut info: MODULEINFO = zeroed();
            if GetModuleInformation(h, m, &mut info, size_of::<MODULEINFO>() as u32) == 0 {
                return None;
            }
            let mut pbuf = [0u16; 1024];
            let pn = GetModuleFileNameExW(h, m, pbuf.as_mut_ptr(), pbuf.len() as u32);
            let path = String::from_utf16_lossy(&pbuf[..pn as usize]);
            return Some((info.lpBaseOfDll as u64, info.SizeOfImage as u64, path));
        }
        None
    }
}

pub fn image_path(h: HANDLE) -> String {
    unsafe {
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) != 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        }
    }
}

pub fn is_foreground(pid: u32) -> bool {
    unsafe {
        let mut p: u32 = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut p);
        p == pid
    }
}

/// [start, end) 内已提交的可写区域
pub fn writable_regions(h: HANDLE, start: u64, end: u64) -> Vec<(u64, usize)> {
    let mut v = Vec::new();
    let mut a = start;
    unsafe {
        while a < end {
            let mut m: MEMORY_BASIC_INFORMATION = zeroed();
            if VirtualQueryEx(h, a as *const c_void, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
                break;
            }
            let b = m.BaseAddress as u64;
            let s = m.RegionSize as u64;
            if s == 0 {
                break;
            }
            let p = m.Protect & 0xFF;
            if m.State == 0x1000 && (m.Protect & 0x100) == 0 && matches!(p, 0x04 | 0x08 | 0x40 | 0x80) {
                let rb = b.max(start);
                let re = (b + s).min(end);
                if re > rb {
                    v.push((rb, (re - rb) as usize));
                }
            }
            a = b + s;
        }
    }
    v
}

// targetFrameRate 是 .data 中初始值为 -1 的 int，旁边有一对 getter / setter：
//   mov eax,[rip+X]; ret   ...   mov [rip+X],ecx; ret      （同一个 X，相距不超过 32 字节）
// 返回所有匹配变量的 RVA

fn u16at(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}
fn u32at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
fn i32at(d: &[u8], o: usize) -> Option<i32> {
    u32at(d, o).map(|v| v as i32)
}

pub fn find_candidates(path: &str) -> Vec<u64> {
    match std::fs::read(path) {
        Ok(d) => candidates_in(&d).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn candidates_in(d: &[u8]) -> Option<Vec<u64>> {
    let pe = u32at(d, 0x3C)? as usize;
    let nsec = u16at(d, pe + 6)? as usize;
    let opt = u16at(d, pe + 20)? as usize;
    let mut text = None;
    let mut data = None;
    for i in 0..nsec {
        let o = pe + 24 + opt + i * 40;
        let raw_name = d.get(o..o + 8)?;
        let name = raw_name.split(|&c| c == 0).next().unwrap_or(&[]);
        let va = u32at(d, o + 12)? as u64;
        let rs = u32at(d, o + 16)? as usize;
        let rp = u32at(d, o + 20)? as usize;
        if name == b".text" {
            text = Some((va, rs, rp));
        } else if name == b".data" {
            data = Some((va, rs, rp));
        }
    }
    let (tva, trs, trp) = text?;
    let (dva, drs, drp) = data?;
    let code = d.get(trp..(trp + trs).min(d.len()))?;
    if code.len() < 8 {
        return Some(Vec::new());
    }
    let target = |j: usize| -> u64 {
        let disp = i32::from_le_bytes([code[j + 2], code[j + 3], code[j + 4], code[j + 5]]) as i64;
        (tva as i64 + j as i64 + 6 + disp) as u64
    };
    let mut getters: HashMap<u64, Vec<usize>> = HashMap::new();
    for j in 0..code.len() - 7 {
        if code[j] == 0x8B && code[j + 1] == 0x05 && code[j + 6] == 0xC3 {
            getters.entry(target(j)).or_default().push(j);
        }
    }
    let mut res = Vec::new();
    for j in 0..code.len() - 7 {
        if !(code[j] == 0x89 && code[j + 1] == 0x0D && code[j + 6] == 0xC3) {
            continue;
        }
        let tgt = target(j);
        let near = getters
            .get(&tgt)
            .map(|gs| gs.iter().any(|&g| j > g && j - g <= 32))
            .unwrap_or(false);
        if !near || tgt < dva {
            continue;
        }
        let off = (tgt - dva) as usize;
        if off + 4 > drs {
            continue;
        }
        if i32at(d, drp + off) == Some(-1) && !res.contains(&tgt) {
            res.push(tgt);
        }
    }
    Some(res)
}

// 兜底：用户在 30/60 之间切换时，查找随之变化的变量

pub struct FlipTracker {
    h: HANDLE,
    regions: Vec<(u64, usize)>,
    prev: Vec<Vec<i32>>,
    flips: Vec<Vec<i32>>,
    first: bool,
    buf: Vec<u8>,
}

fn is_fr(v: i32) -> bool {
    v == 30 || v == 60
}

impl FlipTracker {
    pub fn new(h: HANDLE, base: u64, size: u64) -> FlipTracker {
        let regions = writable_regions(h, base, base + size);
        let prev = regions.iter().map(|r| vec![0; r.1 / 4]).collect();
        let flips = regions.iter().map(|r| vec![0; r.1 / 4]).collect();
        FlipTracker { h, regions, prev, flips, first: true, buf: Vec::new() }
    }

    pub fn bytes(&self) -> usize {
        self.regions.iter().map(|r| r.1).sum()
    }

    pub fn tick(&mut self) {
        let FlipTracker { h, regions, prev, flips, first, buf } = self;
        for (i, &(a, len)) in regions.iter().enumerate() {
            buf.resize(len, 0);
            if !read_bytes(*h, a, &mut buf[..len]) {
                continue;
            }
            let p = &mut prev[i];
            let f = &mut flips[i];
            for k in 0..p.len() {
                let v = i32::from_le_bytes([buf[4 * k], buf[4 * k + 1], buf[4 * k + 2], buf[4 * k + 3]]);
                if !*first && f[k] >= 0 {
                    if is_fr(p[k]) && is_fr(v) && p[k] != v {
                        f[k] += 1;
                    } else if f[k] > 0 && !is_fr(v) {
                        f[k] = -1; // 出现过其他值，排除
                    }
                }
                p[k] = v;
            }
        }
        *first = false;
    }

    pub fn with_flips(&self, min: i32) -> Vec<u64> {
        let mut res = Vec::new();
        for (i, f) in self.flips.iter().enumerate() {
            for (k, &x) in f.iter().enumerate() {
                if x >= min {
                    res.push(self.regions[i].0 + 4 * k as u64);
                }
            }
        }
        res
    }

    pub fn max_flips(&self) -> i32 {
        self.flips.iter().flat_map(|f| f.iter().copied()).max().unwrap_or(0).max(0)
    }
}
