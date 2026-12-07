// 星布谷地工具箱
#![windows_subsystem = "windows"]

mod engine;
mod fov;
mod freecam;
mod gdip;
mod mem;
mod pad;
mod padmode;
mod scene;
mod ui;
mod uicam;
mod uiparts;
mod util;

use std::ptr::{null, null_mut};
use util::w;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MessageBoxW, PostMessageW, MB_ICONINFORMATION, MB_OK, SW_SHOWNORMAL,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 调试：渲染面板截图
    if args.first().map(|a| a == "--snapshot").unwrap_or(false) {
        ui::snapshot(&args[1..]);
        return;
    }
    // 调试：测量基础内存
    if args.first().map(|a| a == "--idle").unwrap_or(false) {
        let dll = r"E:\Program Files\miHoYo Launcher\games\PetitPlanet Game\UnityPlayer.dll";
        match args.get(1).map(|s| s.as_str()) {
            Some("gdip") => gdip::startup(),
            Some("hash") => {
                let _ = util::sha256_file(dll);
            }
            Some("cands") => {
                let _ = mem::find_candidates(dll);
            }
            _ => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(8));
        return;
    }
    // 调试：检测手柄模式，参数为输出文件和秒数
    if args.first().map(|a| a == "--pad-test").unwrap_or(false) {
        pad::run(args.get(1).map(|s| s.as_str()).unwrap_or("pad-test.txt"), args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0));
        return;
    }
    // 调试：读取对象表并记录耗时
    if args.first().map(|a| a == "--scene-test").unwrap_or(false) {
        let mut s = String::new();
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                for known in [true, false] {
                    match scene::snapshot(pid, base, size, known) {
                        Some(sn) => {
                            s += &format!(
                                "known={} {:.2}s go_vt=+0x{:X} camera={:?} canvas={:?} parts={:?}\r\n",
                                known,
                                sn.secs,
                                sn.go_vt.wrapping_sub(base),
                                sn.ui_camera.map(|c| (format!("0x{:X}", c.0), format!("vt+0x{:X}", c.1.wrapping_sub(base)), format!("mask 0x{:X}", c.2))),
                                sn.canvas.map(|c| format!("0x{:X}", c.0)),
                                sn.parts.iter().map(|p| p.as_ref().map(|x| x.1.clone())).collect::<Vec<_>>()
                            )
                        }
                        None => s += &format!("known={} snapshot failed\r\n", known),
                    }
                }
            } else {
                s += "UnityPlayer.dll not found (no admin?)\r\n";
            }
            mem::close(h);
        } else {
            s += "game not running\r\n";
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "scene-test.txt".into()), s);
        return;
    }
    // 调试：导出 UI 对象路径
    if args.first().map(|a| a == "--ui-tree").unwrap_or(false) {
        let mut s = String::new();
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                match scene::ui_paths(pid, base, size, true) {
                    Some(v) => s = v.join("\r\n"),
                    None => s += "object table not readable\r\n",
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "ui-tree.txt".into()), s);
        return;
    }
    // 调试：对比模式切换前后的场景
    if args.first().map(|a| a == "--mode-diff").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                let a = scene::state(pid, base, size);
                unsafe {
                    MessageBeep(0x40);
                }
                std::thread::sleep(std::time::Duration::from_secs(12));
                let b = scene::state(pid, base, size);
                unsafe {
                    MessageBeep(0x40);
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    MessageBeep(0x40);
                }
                if let (Some(a), Some(b)) = (a, b) {
                    s += "== cameras before ==\r\n";
                    for c in &a.cams {
                        s += &format!("  {}\r\n", c);
                    }
                    s += "== cameras after ==\r\n";
                    for c in &b.cams {
                        s += &format!("  {}\r\n", c);
                    }
                    let mut changed = Vec::new();
                    for (g, x) in &a.gos {
                        if let Some(y) = b.gos.get(g) {
                            if (x.layer, x.me, x.cached) != (y.layer, y.me, y.cached) {
                                changed.push(format!(
                                    "  {}  layer {}->{}  self {}->{}  inHierarchy {}->{}",
                                    y.path, x.layer, y.layer, x.me, y.me, x.cached, y.cached
                                ));
                            }
                        }
                    }
                    changed.sort();
                    s += &format!("== changed GameObjects ({}) ==\r\n", changed.len());
                    for l in changed.iter().take(400) {
                        s += l;
                        s += "\r\n";
                    }
                    let mut added: Vec<String> = b.gos.iter().filter(|(g, _)| !a.gos.contains_key(g)).map(|(_, y)| format!("  {}  layer {} active {}/{}", y.path, y.layer, y.me, y.cached)).collect();
                    let mut removed: Vec<String> = a.gos.iter().filter(|(g, _)| !b.gos.contains_key(g)).map(|(_, x)| format!("  {}  layer {}", x.path, x.layer)).collect();
                    added.sort();
                    removed.sort();
                    s += &format!("== created GameObjects ({}) ==\r\n", added.len());
                    for l in added.iter().take(200) {
                        s += l;
                        s += "\r\n";
                    }
                    s += &format!("== destroyed GameObjects ({}) ==\r\n", removed.len());
                    for l in removed.iter().take(200) {
                        s += l;
                        s += "\r\n";
                    }
                } else {
                    s += "object table not readable\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "mode-diff.txt".into()), s);
        return;
    }
    // 调试：替换当前镜头的跟随和注视目标
    if args.first().map(|a| a == "--swap-test").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        let rf = |h, a: u64| mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
        let managed = |h, n: u64| mem::read_bytes_u64(h, n + 0x20).filter(|&m| mem::read_bytes_u64(h, m + 0x10) == Some(n));
        let beep = |n: u32| unsafe {
            for _ in 0..n {
                MessageBeep(0x40);
                std::thread::sleep(std::time::Duration::from_millis(350));
            }
        };
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let (Some((_, cam_go)), Some(st)) = (scene::main_camera(pid, base, size), scene::state(pid, base, size)) {
                    let go_of = |p: &str| st.gos.iter().find(|(_, g)| g.path == p).map(|(&a, _)| a);
                    let mgd = |p: &str| go_of(p).and_then(|go| scene::go_components(h, go).get(1).copied()).map(|n| (n, managed(h, n)));
                    // 当前启用的虚拟摄像机
                    let mut live = None;
                    for (&go, g) in &st.gos {
                        let parts: Vec<&str> = g.path.split('/').collect();
                        if parts.len() == 3 && parts[0] == "CameraRoot" && parts[2].starts_with("Cam") {
                            if let Some(&n) = scene::go_components(h, go).get(1) {
                                if mem::read_bytes_u64(h, n + 0x30).map(|v| v as u8) == Some(1) {
                                    live = managed(h, n).map(|m| (g.path.clone(), m));
                                }
                            }
                        }
                    }
                    let dialog = mgd("CameraRoot/DialogRoot/CamFixed(Clone)").and_then(|x| x.1);
                    match (live, dialog) {
                        (Some((lpath, lm)), Some(dm)) => {
                            s += &format!("live vcam {}\r\n", lpath);
                            let mut slots: Vec<u64> = vec![lm + 0x70, lm + 0x88, lm + 0xA8, lm + 0xB0];
                            for rig in ["TopRig", "MiddleRig", "BottomRig"] {
                                if let Some((_, Some(rm))) = mgd(&format!("{}/{}", lpath, rig)) {
                                    slots.push(rm + 0x70);
                                    slots.push(rm + 0x88);
                                }
                            }
                            let (f_orig, l_orig) = (mem::read_bytes_u64(h, lm + 0x70).unwrap_or(0), mem::read_bytes_u64(h, lm + 0x88).unwrap_or(0));
                            let (df, dl) = (mem::read_bytes_u64(h, dm + 0x70).unwrap_or(0), mem::read_bytes_u64(h, dm + 0x88).unwrap_or(0));
                            // C# Transform -> 引擎 Transform -> GameObject
                            let tr_entry = |mt: u64| mem::read_bytes_u64(h, mt + 0x10).and_then(|n| mem::read_bytes_u64(h, n + 0x28)).and_then(|go| uiparts::trs_entry(h, go));
                            let (fe, le, dfe, dle) = (tr_entry(f_orig), tr_entry(l_orig), tr_entry(df), tr_entry(dl));
                            if let (Some(fe), Some(le), Some(dfe), Some(dle)) = (fe, le, dfe, dle) {
                                let mut save_df = [0u8; 12];
                                let mut save_dl = [0u8; 12];
                                mem::read_bytes(h, dfe, &mut save_df);
                                mem::read_bytes(h, dle, &mut save_dl);
                                let fp = (rf(h, fe), rf(h, fe + 4), rf(h, fe + 8));
                                let lp = (rf(h, le), rf(h, le + 4), rf(h, le + 8));
                                s += &format!("orig follow {:?} lookat {:?}\r\n", fp, lp);
                                std::thread::sleep(std::time::Duration::from_secs(4)); // 等待切回游戏
                                let fp = (rf(h, fe), rf(h, fe + 4), rf(h, fe + 8));
                                let lp = (rf(h, le), rf(h, le + 4), rf(h, le + 8));
                                let put = |e: u64, p: (f32, f32, f32)| {
                                    mem::write_bytes(h, e, &p.0.to_le_bytes());
                                    mem::write_bytes(h, e + 4, &p.1.to_le_bytes());
                                    mem::write_bytes(h, e + 8, &p.2.to_le_bytes());
                                };
                                put(dfe, fp);
                                put(dle, lp);
                                // 替换引用
                                let saved: Vec<(u64, u64)> = slots.iter().map(|&a| (a, mem::read_bytes_u64(h, a).unwrap_or(0))).collect();
                                for (a, old) in &saved {
                                    let new = if *old == f_orig { df } else if *old == l_orig { dl } else { continue };
                                    mem::write_bytes(h, *a, &new.to_le_bytes());
                                }
                                let campos = |h| uiparts::trs_entry(h, cam_go).map(|e| (rf(h, e), rf(h, e + 4), rf(h, e + 8))).unwrap_or((0.0, 0.0, 0.0));
                                let c0 = campos(h);
                                beep(1);
                                let mut cmid = c0;
                                for k in 0..120 {
                                    let rise = (k as f32 / 40.0).min(1.0) * 2.0;
                                    if let (Some(dfe), Some(dle)) = (tr_entry(df), tr_entry(dl)) {
                                        put(dfe, (fp.0, fp.1 + rise, fp.2));
                                        put(dle, (lp.0, lp.1 + rise, lp.2));
                                    }
                                    if k == 90 {
                                        cmid = campos(h);
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                }
                                // 还原
                                let mut changed_by_game = 0;
                                for (a, old) in &saved {
                                    let cur = mem::read_bytes_u64(h, *a).unwrap_or(0);
                                    if cur != df && cur != dl && cur != *old {
                                        changed_by_game += 1;
                                    }
                                    mem::write_bytes(h, *a, &old.to_le_bytes());
                                }
                                if let (Some(dfe), Some(dle)) = (tr_entry(df), tr_entry(dl)) {
                                    mem::write_bytes(h, dfe, &save_df);
                                    mem::write_bytes(h, dle, &save_dl);
                                }
                                s += &format!(
                                    "camera before {:?}, after raising targets 2 m {:?}; slots {} (game changed {} of them); restored\r\n",
                                    c0, cmid, saved.len(), changed_by_game
                                );
                                beep(2);
                            } else {
                                s += "transform entries not valid\r\n";
                            }
                        }
                        _ => s += "no live vcam or dialog vcam\r\n",
                    }
                } else {
                    s += "MainCamera or object table not found\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "swap-test.txt".into()), s);
        return;
    }
    // 调试：列出虚拟摄像机引用的 Unity 对象
    if args.first().map(|a| a == "--cm-refs").unwrap_or(false) {
        let mut s = String::new();
        let managed = |h, n: u64| mem::read_bytes_u64(h, n + 0x20).filter(|&m| mem::read_bytes_u64(h, m + 0x10) == Some(n));
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let Some(st) = scene::state(pid, base, size) {
                    let want = [
                        "CameraRoot/TpsPhotographyRoot/CamFreeLook(Clone)",
                        "CameraRoot/FreeLookRoot/CamFreeLook(Clone)",
                        "CameraRoot/FreeLookRoot/CamFreeLook(Clone)/MiddleRig",
                        "CameraRoot/PhotographyRoot/CamPOV(Clone)",
                        "CameraRoot/DialogRoot/CamFixed(Clone)",
                    ];
                    for path in want {
                        let go = match st.gos.iter().find(|(_, g)| g.path == path) {
                            Some((&a, _)) => a,
                            None => {
                                s += &format!("== {}: not found\r\n", path);
                                continue;
                            }
                        };
                        for (k, &n) in scene::go_components(h, go).iter().enumerate().skip(1) {
                            let m = match managed(h, n) {
                                Some(m) => m,
                                None => continue,
                            };
                            s += &format!("== {} comp[{}] managed 0x{:X} enabled {}\r\n", path, k, m, mem::read_bytes_u64(h, n + 0x30).map(|v| v as u8).unwrap_or(9));
                            let mut b = vec![0u8; 0x300];
                            if !mem::read_bytes(h, m, &mut b) {
                                continue;
                            }
                            for o in (0x18..0x300).step_by(8) {
                                let p = u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
                                if p < 0x10000 || p > 0x7FFF_FFFF_FFFF {
                                    continue;
                                }
                                // +0x10 为引擎对象，组件 +0x28 为 GameObject
                                let native = match mem::read_bytes_u64(h, p + 0x10) {
                                    Some(x) if x > 0x10000 && x < 0x7FFF_FFFF_FFFF => x,
                                    _ => continue,
                                };
                                if mem::read_bytes_u64(h, native + 0x20) != Some(p) {
                                    continue;
                                }
                                let go2 = mem::read_bytes_u64(h, native + 0x28).unwrap_or(0);
                                let name = scene::go_name(h, go2).or_else(|| scene::go_name(h, native)).unwrap_or_else(|| "?".into());
                                let vt = mem::read_bytes_u64(h, native).unwrap_or(0).wrapping_sub(base);
                                s += &format!("   +0x{:X} -> managed 0x{:X} native 0x{:X} (vt+0x{:X}) on '{}'\r\n", o, p, native, vt, name);
                            }
                        }
                    }
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "cm-refs.txt".into()), s);
        return;
    }
    // 调试：测试修改 FOV 和借用对话镜头
    if args.first().map(|a| a == "--cm-test").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        let rf = |h, a: u64| mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
        let wf = |h, a: u64, v: f32| mem::write_bytes(h, a, &v.to_le_bytes());
        let managed = |h, n: u64| mem::read_bytes_u64(h, n + 0x20).filter(|&m| mem::read_bytes_u64(h, m + 0x10) == Some(n));
        let beep = |n: u32| unsafe {
            for _ in 0..n {
                MessageBeep(0x40);
                std::thread::sleep(std::time::Duration::from_millis(350));
            }
        };
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let (Some((cam, cam_go)), Some(st)) = (scene::main_camera(pid, base, size), scene::state(pid, base, size)) {
                    let find = |suffix: &str| st.gos.iter().find(|(_, g)| g.path.ends_with(suffix)).map(|(&a, _)| a);
                    // 所有虚拟摄像机及优先级
                    let mut vcams = Vec::new();
                    for (&go, g) in &st.gos {
                        let parts: Vec<&str> = g.path.split('/').collect();
                        if parts.len() == 3 && parts[0] == "CameraRoot" && parts[2].starts_with("Cam") {
                            if let Some(&n) = scene::go_components(h, go).get(1) {
                                if let Some(m) = managed(h, n) {
                                    let seq = mem::read_i32(h, m + 0x40).unwrap_or(i32::MIN);
                                    let en = mem::read_bytes_u64(h, n + 0x30).map(|v| v as u8).unwrap_or(9);
                                    s += &format!("vcam {} enabled {} prio(+3C) {} seq(+40) {}\r\n", g.path, en, mem::read_i32(h, m + 0x3C).unwrap_or(-1), seq);
                                    vcams.push((seq, g.path.clone(), m, parts[2].starts_with("CamFreeLook")));
                                }
                            }
                        }
                    }
                    vcams.sort_by(|a, b| b.0.cmp(&a.0));

                    let campos = |h| uiparts::trs_entry(h, cam_go).map(|e| (rf(h, e), rf(h, e + 4), rf(h, e + 8))).unwrap_or((0.0, 0.0, 0.0));
                    std::thread::sleep(std::time::Duration::from_secs(4)); // 等待切回游戏
                    // 修改 FOV
                    if let Some((_, path, m, freelook)) = vcams.first().cloned() {
                        let fa = m + if freelook { 0xBC } else { 0xB8 };
                        let f0 = rf(h, fa);
                        s += &format!("live vcam {} fov {} (camera fov {})\r\n", path, f0, rf(h, cam + 0x188));
                        if false && f0.is_finite() && f0 > 1.0 && f0 < 120.0 {
                            beep(1);
                            let mut back = 0;
                            let mut seen = f32::NAN;
                            for k in 0..80 {
                                if k > 0 && (rf(h, fa) - f0 * 0.5).abs() > 1e-3 {
                                    back += 1;
                                }
                                wf(h, fa, f0 * 0.5);
                                if k == 40 {
                                    seen = rf(h, cam + 0x188);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(50));
                            }
                            wf(h, fa, f0);
                            s += &format!("phase 1: lens fov {} -> {} for 4 s, game reset {} times, camera fov during: {}\r\n", f0, f0 * 0.5, back, seen);
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    // 借用对话镜头
                    let dv = vcams.iter().find(|v| v.1 == "CameraRoot/DialogRoot/CamFixed(Clone)").cloned();
                    let (fo, la, av) = (find("CameraRoot/DialogRoot/DialogFollow"), find("CameraRoot/DialogRoot/DialogLookAt"), find("GameSceneRoot_2_1/GoodAvatar(Clone)"));
                    match (dv, fo, la, av) {
                        (Some((p0, _, m, _)), Some(fo), Some(la), Some(av)) => {
                            let top = vcams.first().map(|v| v.0).unwrap_or(0);
                            let (fe, le, ae) = (uiparts::trs_entry(h, fo), uiparts::trs_entry(h, la), uiparts::trs_entry(h, av));
                            if let (Some(fe), Some(le), Some(ae)) = (fe, le, ae) {
                                let mut fo0 = [0u8; 12];
                                let mut la0 = [0u8; 12];
                                mem::read_bytes(h, fe, &mut fo0);
                                mem::read_bytes(h, le, &mut la0);
                                let (cx, cy, cz) = campos(h);
                                let (ax, ay, az) = (rf(h, ae), rf(h, ae + 4), rf(h, ae + 8));
                                s += &format!("phase 2: dialog vcam seq {} (prio +3C -> 100, was seq top {}); follow -> ({:.2},{:.2},{:.2}), lookat -> avatar ({:.2},{:.2},{:.2})\r\n", p0, top, cx, cy + 3.0, cz, ax, ay + 1.0, az);
                                beep(2);
                                let _ = top;
                                let p3c = mem::read_i32(h, m + 0x3C).unwrap_or(10);
                                let mut prio_back = 0;
                                for k in 0..100 {
                                    if k > 0 && mem::read_i32(h, m + 0x3C) != Some(100) {
                                        prio_back += 1;
                                    }
                                    mem::write_bytes(h, m + 0x3C, &100i32.to_le_bytes());
                                    if let (Some(fe), Some(le)) = (uiparts::trs_entry(h, fo), uiparts::trs_entry(h, la)) {
                                        wf(h, fe, cx);
                                        wf(h, fe + 4, cy + 3.0);
                                        wf(h, fe + 8, cz);
                                        wf(h, le, ax);
                                        wf(h, le + 4, ay + 1.0);
                                        wf(h, le + 8, az);
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                }
                                let after = campos(h);
                                let _ = p0;
                                mem::write_bytes(h, m + 0x3C, &p3c.to_le_bytes());
                                if let (Some(fe), Some(le)) = (uiparts::trs_entry(h, fo), uiparts::trs_entry(h, la)) {
                                    mem::write_bytes(h, fe, &fo0);
                                    mem::write_bytes(h, le, &la0);
                                }
                                s += &format!(
                                    "phase 2 result: camera ({:.2},{:.2},{:.2}) -> ({:.2},{:.2},{:.2}); game reset priority {} times; restored\r\n",
                                    cx, cy, cz, after.0, after.1, after.2, prio_back
                                );
                                beep(1);
                            }
                        }
                        _ => s += "phase 2: dialog vcam / targets / avatar not found\r\n",
                    }
                } else {
                    s += "MainCamera or object table not found\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "cm-test.txt".into()), s);
        return;
    }
    // 调试：导出摄像机脚本组件的字段
    if args.first().map(|a| a == "--cm-dump").unwrap_or(false) {
        let mut s = String::new();
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let Some(st) = scene::state(pid, base, size) {
                    let mut gos: Vec<(u64, &scene::GoState)> = st
                        .gos
                        .iter()
                        .filter(|(_, g)| (g.path.starts_with("CameraRoot/") && g.path.matches('/').count() <= 3) || g.path.starts_with("MainCamera"))
                        .map(|(&a, g)| (a, g))
                        .collect();
                    gos.sort_by(|a, b| a.1.path.cmp(&b.1.path));
                    let (mut linked, mut unlinked) = (0, 0);
                    for (go, g) in gos {
                        let comps = scene::go_components(h, go);
                        if comps.len() <= 1 {
                            continue;
                        }
                        s += &format!("== {} [active {}/{}] ==\r\n", g.path, g.me, g.cached);
                        for (k, &n) in comps.iter().enumerate().skip(1) {
                            let vt = mem::read_bytes_u64(h, n).unwrap_or(0);
                            let mut nb = [0u8; 0x100];
                            mem::read_bytes(h, n, &mut nb);
                            // 满足 *(q+0x10) == 引擎对象 的指针
                            let mut managed = None;
                            for o in (0..0x100).step_by(8) {
                                let q = u64::from_le_bytes(nb[o..o + 8].try_into().unwrap());
                                if q > 0x10000 && q < 0x7FFF_FFFF_FFFF && mem::read_bytes_u64(h, q + 0x10) == Some(n) {
                                    managed = Some((o, q));
                                    break;
                                }
                            }
                            match managed {
                                None => {
                                    unlinked += 1;
                                    s += &format!("  comp[{}] native 0x{:X} vt+0x{:X}: no direct link\r\n", k, n, vt.wrapping_sub(base));
                                }
                                Some((o, m)) => {
                                    linked += 1;
                                    let klass = mem::read_bytes_u64(h, m).unwrap_or(0);
                                    let name = mem::read_bytes_u64(h, klass + 0x10).and_then(|p| scene::cstr(h, p)).unwrap_or_else(|| "?".into());
                                    let ns = mem::read_bytes_u64(h, klass + 0x18).and_then(|p| scene::cstr(h, p)).unwrap_or_default();
                                    s += &format!("  comp[{}] native 0x{:X} (+0x{:X} -> managed 0x{:X}) class {}.{}\r\n", k, n, o, m, ns, name);
                                    let mut mb = vec![0u8; 0x200];
                                    if mem::read_bytes(h, m, &mut mb) {
                                        let mut line = String::from("    ");
                                        for i in (0x18..0x200).step_by(4) {
                                            let w = u32::from_le_bytes(mb[i..i + 4].try_into().unwrap());
                                            let f = f32::from_bits(w);
                                            if w == 0 {
                                                continue;
                                            }
                                            if f.is_finite() && f.abs() > 1e-4 && f.abs() < 1e5 {
                                                line += &format!("+{:X}:{} ", i, (f * 1000.0).round() / 1000.0);
                                            } else if w < 100000 {
                                                line += &format!("+{:X}:i{} ", i, w);
                                            }
                                            if line.len() > 160 {
                                                s += &line;
                                                s += "\r\n";
                                                line = String::from("    ");
                                            }
                                        }
                                        if line.trim().len() > 0 {
                                            s += &line;
                                            s += "\r\n";
                                        }
                                    }
                                }
                            }
                        }
                    }
                    s = format!("linked {} / not linked {}\r\n", linked, unlinked) + &s;
                } else {
                    s += "object table not readable\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "cm-dump.txt".into()), s);
        return;
    }
    // 调试：逐个移动对象，查找镜头的跟随点
    if args.first().map(|a| a == "--orbit-test").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        let rf = |h, a: u64| mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let (Some((_, cam_go)), Some(st)) = (scene::main_camera(pid, base, size), scene::state(pid, base, size)) {
                    let cam = |h| uiparts::trs_entry(h, cam_go).map(|e| (rf(h, e), rf(h, e + 4), rf(h, e + 8)));
                    // CameraRoot 下的对象，以及角色下的非骨骼对象
                    let roots: Vec<String> = st
                        .gos
                        .values()
                        .filter(|g| g.path == "CameraRoot" || g.path.ends_with("/GoodAvatar(Clone)") || g.path == "GoodAvatar(Clone)")
                        .map(|g| g.path.clone())
                        .collect();
                    s += &format!("roots: {:?}\r\n", roots);
                    let mut cands: Vec<(u64, String)> = st
                        .gos
                        .iter()
                        .filter(|(_, g)| g.cached == 1 && roots.iter().any(|r| g.path == *r || g.path.starts_with(&format!("{}/", r))) && !g.path.contains("Bip001"))
                        .map(|(&a, g)| (a, g.path.clone()))
                        .collect();
                    cands.sort_by(|a, b| a.1.cmp(&b.1));
                    s += &format!("candidates: {}\r\ncamera {:?}\r\n", cands.len(), cam(h));
                    unsafe {
                        MessageBeep(0x40);
                    }
                    for (g, path) in cands.iter().take(120) {
                        let e = match uiparts::trs_entry(h, *g) {
                            Some(e) => e,
                            None => continue,
                        };
                        let y0 = rf(h, e + 4);
                        let before = cam(h);
                        let target = y0 + 1.0;
                        let mut back = 0;
                        for k in 0..8 {
                            if let Some(e) = uiparts::trs_entry(h, *g) {
                                if k > 0 && (rf(h, e + 4) - target).abs() > 1e-4 {
                                    back += 1;
                                }
                                mem::write_bytes(h, e + 4, &target.to_le_bytes());
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                        let after = cam(h);
                        if let Some(e) = uiparts::trs_entry(h, *g) {
                            if (rf(h, e + 4) - target).abs() < 1e-4 {
                                mem::write_bytes(h, e + 4, &y0.to_le_bytes());
                            }
                        }
                        let dy = match (before, after) {
                            (Some(b), Some(a)) => a.1 - b.1,
                            _ => f32::NAN,
                        };
                        if dy.abs() > 0.2 || back < 7 {
                            s += &format!("  {}  game reset {}/7  camera dy {:.3}{}\r\n", path, back, dy, if dy > 0.2 { "   <== CAMERA FOLLOWS" } else { "" });
                        }
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                    unsafe {
                        MessageBeep(0x40);
                        std::thread::sleep(std::time::Duration::from_millis(350));
                        MessageBeep(0x40);
                    }
                } else {
                    s += "MainCamera or object table not found\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "orbit-test.txt".into()), s);
        return;
    }
    // 调试：测试移动拍照镜头的目标点
    if args.first().map(|a| a == "--follow-test").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        let rf = |h, a: u64| mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let (Some((_, cam_go)), Some(st)) = (scene::main_camera(pid, base, size), scene::state(pid, base, size)) {
                    let cam_y = |h| uiparts::trs_entry(h, cam_go).map(|e| (rf(h, e), rf(h, e + 4), rf(h, e + 8)));
                    // 等待切回游戏
                    s += &format!("camera pos at start {:?}\r\n", cam_y(h));
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    s += &format!("camera pos after 5 s {:?}\r\n", cam_y(h));
                    unsafe {
                        MessageBeep(0x40);
                    }
                    for name in ["PhotographyRoot/PhotographyFollow", "PhotographyRoot/PhotographyLookAt", "TpsPhotographyRoot/TpsPhotographyFollow", "TpsPhotographyRoot/TpsPhotographyLookAt"] {
                        let g = match st.gos.iter().find(|(_, x)| x.path.ends_with(name)) {
                            Some((&g, _)) => g,
                            None => {
                                s += &format!("{}: not found\r\n", name);
                                continue;
                            }
                        };
                        let e = match uiparts::trs_entry(h, g) {
                            Some(e) => e,
                            None => continue,
                        };
                        let (x0, y0, z0) = (rf(h, e), rf(h, e + 4), rf(h, e + 8));
                        let before = cam_y(h);
                        let target = y0 + 1.0;
                        let (mut writes, mut back) = (0, 0);
                        let t0 = std::time::Instant::now();
                        while t0.elapsed() < std::time::Duration::from_secs(3) {
                            if let Some(e) = uiparts::trs_entry(h, g) {
                                if writes > 0 && (rf(h, e + 4) - target).abs() > 1e-4 {
                                    back += 1;
                                }
                                mem::write_bytes(h, e + 4, &target.to_le_bytes());
                                writes += 1;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                        let after = cam_y(h);
                        if let Some(e) = uiparts::trs_entry(h, g) {
                            if (rf(h, e + 4) - target).abs() < 1e-4 {
                                mem::write_bytes(h, e + 4, &y0.to_le_bytes());
                            }
                        }
                        s += &format!(
                            "{}: local pos {:.3},{:.3},{:.3}; held +1 m: {} writes, game reset it {} times; camera {:?} -> {:?}\r\n",
                            name, x0, y0, z0, writes, back, before, after
                        );
                        std::thread::sleep(std::time::Duration::from_millis(800));
                    }
                    unsafe {
                        MessageBeep(0x40);
                        std::thread::sleep(std::time::Duration::from_millis(350));
                        MessageBeep(0x40);
                    }
                } else {
                    s += "MainCamera or object table not found\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "follow-test.txt".into()), s);
        return;
    }
    // 调试：查找主摄像机的位置来源
    if args.first().map(|a| a == "--cam-source").unwrap_or(false) {
        let mut s = String::new();
        let rf = |h, a: u64| mem::read_i32(h, a).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                if let (Some((_, cam_go)), Some(st)) = (scene::main_camera(pid, base, size), scene::state(pid, base, size)) {
                    let ce = uiparts::trs_entry(h, cam_go).unwrap_or(0);
                    let (cx, cy, cz) = (rf(h, ce), rf(h, ce + 4), rf(h, ce + 8));
                    s += &format!("camera pos {:.3},{:.3},{:.3}; {} GameObjects\r\n", cx, cy, cz, st.gos.len());
                    let mut named: Vec<String> = st
                        .gos
                        .values()
                        .filter(|g| {
                            let n = g.path.rsplit('/').next().unwrap_or("").to_lowercase();
                            n.contains("cam") || n.contains("vcam") || n.contains("cinemachine") || n.contains("virtual") || n.contains("rig") || n.contains("photo")
                        })
                        .map(|g| format!("  {} [layer {} active {}/{}]", g.path, g.layer, g.me, g.cached))
                        .collect();
                    named.sort();
                    s += &format!("== camera-like names ({}) ==\r\n", named.len());
                    for l in named.iter().take(80) {
                        s += l;
                        s += "\r\n";
                    }
                    let mut cands = Vec::new();
                    for (&g, gs) in &st.gos {
                        if g == cam_go {
                            continue;
                        }
                        if let Some(e) = uiparts::trs_entry(h, g) {
                            let (x, y, z) = (rf(h, e), rf(h, e + 4), rf(h, e + 8));
                            if (x - cx).abs() < 0.05 && (y - cy).abs() < 0.05 && (z - cz).abs() < 0.05 {
                                cands.push((g, gs.path.clone()));
                            }
                        }
                    }
                    s += &format!("== same position as camera ({}) ==\r\n", cands.len());
                    for (g, path) in cands.iter().take(20) {
                        let e = match uiparts::trs_entry(h, *g) {
                            Some(e) => e,
                            None => continue,
                        };
                        let y0 = rf(h, e + 4);
                        let cam_before = rf(h, ce + 4);
                        mem::write_bytes(h, e + 4, &(y0 + 0.5).to_le_bytes());
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        let ce2 = uiparts::trs_entry(h, cam_go).unwrap_or(ce);
                        let cam_after = rf(h, ce2 + 4);
                        // 仅还原未被游戏改动的
                        if let Some(e2) = uiparts::trs_entry(h, *g) {
                            if (rf(h, e2 + 4) - (y0 + 0.5)).abs() < 1e-4 {
                                mem::write_bytes(h, e2 + 4, &y0.to_le_bytes());
                            }
                        }
                        s += &format!(
                            "  {}  camera y {:.3} -> {:.3}{}\r\n",
                            path,
                            cam_before,
                            cam_after,
                            if (cam_after - cam_before - 0.5).abs() < 0.05 { "   <== CAMERA FOLLOWS THIS" } else { "" }
                        );
                    }
                } else {
                    s += "MainCamera or object table not found\r\n";
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "cam-source.txt".into()), s);
        return;
    }
    // 调试：测试移动主摄像机
    if args.first().map(|a| a == "--cam-test").unwrap_or(false) {
        use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
        let mut s = String::new();
        let f32s = |b: &[u8], i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        if let Some(pid) = mem::find_process("PetitPlanet.exe") {
            let h = mem::open_game(pid);
            if let Some((base, size, _)) = mem::find_module(h, "UnityPlayer.dll") {
                match scene::main_camera(pid, base, size) {
                    Some((cam, go)) => {
                        s += &format!("MainCamera component 0x{:X}, GameObject 0x{:X}\r\n", cam, go);
                        // 父级
                        let mut chain = Vec::new();
                        let mut tr = mem::read_bytes_u64(h, mem::read_bytes_u64(h, go + 0x30).unwrap_or(0) + 8).unwrap_or(0);
                        for _ in 0..12 {
                            let p = mem::read_bytes_u64(h, tr + 0x88).unwrap_or(0);
                            if p == 0 {
                                break;
                            }
                            let pgo = mem::read_bytes_u64(h, p + 0x28).unwrap_or(0);
                            chain.push(scene::go_name(h, pgo).unwrap_or_else(|| "?".into()));
                            tr = p;
                        }
                        s += &format!("parents: {}\r\n", if chain.is_empty() { "(none)".into() } else { chain.join(" < ") });
                        match uiparts::trs_entry(h, go) {
                            Some(e) => {
                                let mut b = [0u8; 48];
                                mem::read_bytes(h, e, &mut b);
                                s += &format!(
                                    "local pos {:.3},{:.3},{:.3}  rot {:.4},{:.4},{:.4},{:.4}  scale {:.2},{:.2},{:.2}\r\n",
                                    f32s(&b, 0), f32s(&b, 1), f32s(&b, 2), f32s(&b, 4), f32s(&b, 5), f32s(&b, 6), f32s(&b, 7), f32s(&b, 8), f32s(&b, 9), f32s(&b, 10)
                                );
                                let y0 = f32s(&b, 1);
                                let target = y0 + 1.0;
                                unsafe {
                                    MessageBeep(0x40);
                                }
                                let (mut writes, mut overwritten, mut samples) = (0, 0, Vec::new());
                                let t0 = std::time::Instant::now();
                                while t0.elapsed() < std::time::Duration::from_secs(6) {
                                    if let Some(e) = uiparts::trs_entry(h, go) {
                                        let y = mem::read_i32(h, e + 4).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
                                        if writes > 0 && (y - target).abs() > 1e-4 {
                                            overwritten += 1;
                                            if samples.len() < 8 {
                                                samples.push(format!("{:.3}", y));
                                            }
                                        }
                                        mem::write_bytes(h, e + 4, &target.to_le_bytes());
                                        writes += 1;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                }
                                s += &format!(
                                    "held y = {:.3} (+1 m) for 6 s: {} writes, game changed it back {} times; values seen: {}\r\n",
                                    target, writes, overwritten, samples.join(", ")
                                );
                                if let Some(e) = uiparts::trs_entry(h, go) {
                                    let y = mem::read_i32(h, e + 4).map(|v| f32::from_bits(v as u32)).unwrap_or(f32::NAN);
                                    if (y - target).abs() < 1e-4 {
                                        mem::write_bytes(h, e + 4, &y0.to_le_bytes());
                                        s += "restored original y\r\n";
                                    } else {
                                        s += "game already moved it; left alone\r\n";
                                    }
                                }
                                unsafe {
                                    MessageBeep(0x40);
                                    std::thread::sleep(std::time::Duration::from_millis(350));
                                    MessageBeep(0x40);
                                }
                            }
                            None => s += "transform entry not valid\r\n",
                        }
                    }
                    None => s += "MainCamera not found\r\n",
                }
            }
            mem::close(h);
        }
        let _ = std::fs::write(args.get(1).cloned().unwrap_or_else(|| "cam-test.txt".into()), s);
        return;
    }
    let resident = args.iter().any(|a| a.eq_ignore_ascii_case("--resident"));

    unsafe {
        // 读写游戏内存需要管理员权限
        let no_elevate = args.iter().any(|a| a == "--no-elevate"); // 调试：跳过提权
        if IsUserAnAdmin() == 0 && !no_elevate {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let params = if resident { "--resident" } else { "" };
            ShellExecuteW(
                null_mut(),
                w("runas").as_ptr(),
                w(&exe).as_ptr(),
                w(params).as_ptr(),
                null(),
                SW_SHOWNORMAL,
            );
            return;
        }

        // 单实例，重复启动时显示已有面板
        let mutex = CreateMutexW(null(), 1, w(&format!("Global\\PetitPlanetFpsUnlock{}", util::dev_suffix())).as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let h = FindWindowW(w(&ui::class_name()).as_ptr(), null());
            if !h.is_null() {
                PostMessageW(h, ui::WM_SHOW_PANEL, 0, 0);
            } else {
                MessageBoxW(
                    null_mut(),
                    w("星布谷地工具箱或旧版帧率解锁正在运行，请先从托盘退出。").as_ptr(),
                    w("星布谷地工具箱").as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            CloseHandle(mutex);
            return;
        }

        let left = ui::run(resident);
        // 先释放互斥量，等待期间允许重新启动
        CloseHandle(mutex);
        if let Some(l) = left {
            l.wait();
        }
    }
}
