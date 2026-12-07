// 星布谷地工具箱
#![windows_subsystem = "windows"]

mod engine;
mod fov;
mod freecam;
mod gdip;
mod mem;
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
    let resident = args.iter().any(|a| a.eq_ignore_ascii_case("--resident"));

    unsafe {
        // 读写游戏内存需要管理员权限
        if IsUserAnAdmin() == 0 {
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
