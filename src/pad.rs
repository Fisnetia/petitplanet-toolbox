// 调试：只读检测内置手柄模式的状态
// RVA 仅适用于国服 1.0.0
use crate::mem;
use crate::util::w;
use std::fmt::Write;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::OpenProcess;

const LATE_UPDATE: u64 = 0xCB59650;
const LATE_UPDATE_HEAD: [u8; 14] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xB9, 0x55, 0x50, 0x00, 0x00];
const GAME_MANAGER: u64 = 0x5311C18;
const INPUT_MANAGER_REF: u64 = 0x50F3E68;
const HOTFIX_TABLE: u64 = 0x5313A20;

fn q(h: HANDLE, a: u64) -> u64 {
    if a < 0x10000 {
        return 0;
    }
    mem::read_bytes_u64(h, a).unwrap_or(0)
}

fn hex(h: HANDLE, a: u64, n: usize) -> String {
    let mut b = vec![0u8; n];
    if a < 0x10000 || !mem::read_bytes(h, a, &mut b) {
        return "读不到".to_string();
    }
    b.chunks(8).map(|c| c.iter().map(|x| format!("{:02X}", x)).collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// XInput 和 winmm 手柄状态
fn pads() -> String {
    type F = unsafe extern "system" fn(u32, *mut u8) -> u32;
    unsafe {
        let lib = LoadLibraryW(w("xinput1_4.dll").as_ptr());
        let f: F = match GetProcAddress(lib, c"XInputGetState".as_ptr() as *const u8) {
            Some(p) => std::mem::transmute::<unsafe extern "system" fn() -> isize, F>(p),
            None => return "没有 XInput".to_string(),
        };
        let mut s = String::new();
        for i in 0..4 {
            let mut st = [0u8; 16];
            if f(i, st.as_mut_ptr()) == 0 {
                let pressed = u16::from_le_bytes([st[4], st[5]]);
                let big = |k: usize| i16::from_le_bytes([st[k], st[k + 1]]).unsigned_abs() > 12000;
                let _ = write!(s, "[{}] 按键 {:04X}{} ", i, pressed, if (8..16).step_by(2).any(big) { " 推摇杆" } else { "" });
            }
        }
        // DualSense 不支持 XInput
        type J = unsafe extern "system" fn(u32, *mut u32) -> u32;
        if let Some(p) = GetProcAddress(LoadLibraryW(w("winmm.dll").as_ptr()), c"joyGetPosEx".as_ptr() as *const u8) {
            let f = std::mem::transmute::<unsafe extern "system" fn() -> isize, J>(p);
            for i in 0..4 {
                let mut st = [0u32; 13];
                st[0] = 52;
                st[1] = 0xFF;
                if f(i, st.as_mut_ptr()) == 0 {
                    let push = |v: u32| !(16000..49500).contains(&v);
                    let pov = if st[10] < 36000 { " 十字键" } else { "" };
                    let _ = write!(s, "[通用{}] 按键 {:04X}{}{} ", i, st[8], pov, if push(st[2]) || push(st[3]) { " 推左摇杆" } else { "" });
                }
            }
        }
        if s.is_empty() {
            "没接手柄".to_string()
        } else {
            s
        }
    }
}

pub fn run(out: &str, secs: u64) {
    let mut s = String::new();
    if let Err(e) = probe(&mut s, secs) {
        let _ = writeln!(s, "停止：{}", e);
    }
    let _ = std::fs::write(out, s);
}

fn probe(s: &mut String, secs: u64) -> Result<(), &'static str> {
    let pid = mem::find_process("PetitPlanet.exe").ok_or("游戏没在运行")?;
    let h = unsafe { OpenProcess(0x0010 | 0x0400, 0, pid) };
    if h.is_null() {
        return Err("打不开游戏进程");
    }
    let r = read_all(h, s, secs);
    unsafe { CloseHandle(h) };
    r
}

fn read_all(h: HANDLE, s: &mut String, secs: u64) -> Result<(), &'static str> {
    let (ga, size, _) = mem::find_module(h, "GameAssembly.dll").ok_or("没有 GameAssembly.dll")?;
    let mut head = [0u8; 14];
    if !mem::read_bytes(h, ga + LATE_UPDATE, &mut head) || head != LATE_UPDATE_HEAD {
        return Err("游戏版本不对");
    }
    let rva = |a: u64| if a > ga && a < ga + size { format!("GameAssembly+0x{:X}", a - ga) } else { format!("0x{:X}（不在 GameAssembly 里）", a) };

    let gm = q(h, ga + GAME_MANAGER);
    let _ = writeln!(s, "GameManager 0x{:X}  +0x38..0x50 {}  自动切换布局(+0x40) = {}", gm, hex(h, gm + 0x38, 24), hex(h, gm + 0x40, 1));

    let a = q(h, ga + INPUT_MANAGER_REF);
    let c = q(h, q(h, q(h, a + 0x20) + 0x48) + 8);
    let im = q(h, q(h, c + 0x30));
    let _ = writeln!(s, "InputManager 0x{:X}（引用 0x{:X} 类 0x{:X}）", im, a, c);
    if im == 0 {
        return Err("找不到 InputManager");
    }
    let mode = |o: u64| mem::read_i32(h, im + o).unwrap_or(-99);
    let _ = writeln!(s, "当前模式 +0x16C = {}（0 触屏 1 键鼠 2 手柄）  +0x148 = {}  +0x14C = {}  +0x158..0x170 {}", mode(0x16C), mode(0x148), mode(0x14C), hex(h, im + 0x158, 24));
    let cur = q(h, im + 0x58);
    let list = q(h, im + 0x40);
    let (arr, n) = (q(h, list + 0x10), mem::read_i32(h, list + 0x18).unwrap_or(0));
    let _ = writeln!(s, "模式列表 {} 项；当前 0x{:X} 触屏 0x{:X} 键鼠 0x{:X} 手柄 0x{:X}", n, cur, q(h, im + 0x120), q(h, im + 0x140), q(h, im + 0xA0));
    for i in 0..n.clamp(0, 8) as u64 {
        let o = q(h, arr + 0x20 + 8 * i);
        let k = q(h, o);
        let _ = writeln!(
            s,
            "  [{}] 0x{:X} 类型 {} 方案 {}  有没有输入 -> {}  内容 {}",
            i,
            o,
            mem::read_i32(h, o + 0x18).unwrap_or(-1),
            mem::read_i32(h, o + 0x1C).unwrap_or(-1),
            rva(q(h, k + 0x168)),
            hex(h, o + 0x10, 64)
        );
        for v in 0..10u64 {
            let _ = write!(s, "      虚函数{} {}", v, rva(q(h, k + 0x128 + 16 * v)));
            let _ = writeln!(s);
        }
    }

    // 被热更新替换的函数
    let t = q(h, ga + HOTFIX_TABLE);
    let len = q(h, t + 0x18) as usize;
    let mut b = vec![0u8; len.min(0x40000) * 8];
    if len > 0 && len < 0x40000 && mem::read_bytes(h, t + 0x20, &mut b) {
        let ids: Vec<String> = b.chunks(8).enumerate().filter(|(_, c)| c.iter().any(|&x| x != 0)).map(|(i, _)| format!("{:X}", i)).collect();
        let _ = writeln!(s, "热更新表 {} 项，换掉了 {} 个：{}", len, ids.len(), ids.join(" "));
    } else {
        let _ = writeln!(s, "热更新表 0x{:X} 长度 {}（没有或读不到）", t, len);
    }

    // 观察模式变化
    let _ = writeln!(s, "观察 {} 秒：", secs);
    let (t0, mut last) = (Instant::now(), String::new());
    while t0.elapsed() < Duration::from_secs(secs) {
        // +0x10 为 HashSet，元素数 = +0x20 - +0x28
        let held = |o: u64| {
            let set = q(h, q(h, im + o) + 0x10);
            mem::read_i32(h, set + 0x20).unwrap_or(0) - mem::read_i32(h, set + 0x28).unwrap_or(0)
        };
        let now = format!("模式 {}  自动切换 {}  游戏记到的按键：键鼠 {} 手柄 {}  手柄实际：{}", mode(0x16C), hex(h, gm + 0x40, 1), held(0x140), held(0xA0), pads());
        if now != last {
            let _ = writeln!(s, "  {:5.1} 秒  {}", t0.elapsed().as_secs_f32(), now);
            last = now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
