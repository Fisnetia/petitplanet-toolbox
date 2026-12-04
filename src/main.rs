// 星布谷地工具箱
#![windows_subsystem = "windows"]

mod engine;
mod gdip;
mod mem;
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
            Some("icon") => unsafe {
                let p = w(r"E:\Program Files\miHoYo Launcher\games\PetitPlanet Game\PetitPlanet.exe");
                let mut ic = null_mut();
                let mut id = 0u32;
                windows_sys::Win32::UI::WindowsAndMessaging::PrivateExtractIconsW(p.as_ptr(), 0, 50, 50, &mut ic, &mut id, 1, 0);
            },
            _ => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(8));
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
                    w("已经有一个星布谷地工具箱（或旧的帧率解锁）在运行。\n请先在托盘里退出它，再打开这个。").as_ptr(),
                    w("星布谷地工具箱").as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            CloseHandle(mutex);
            return;
        }

        ui::run(resident);
        CloseHandle(mutex);
    }
}
