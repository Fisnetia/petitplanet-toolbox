# 星布谷地工具箱

给《星布谷地》（PetitPlanet.exe）用的小工具箱，托盘运行，带面板：

- **帧率**：解锁 60 帧以上，可选 60 / 90 / 120 / 144 / 165 / 不限帧。
- **拍照**：在游戏里按 F10 隐藏 / 恢复游戏界面，方便截图（快捷键只在游戏窗口在前台时生效）。

- **原理**：只用 `ReadProcessMemory` / `WriteProcessMemory` 改两个数：UnityPlayer.dll 里 Unity 的 `targetFrameRate`，和画界面的 UICamera 的 `cullingMask`。不注入、不在游戏里建线程，也不绕过反作弊。
- **用法**：从 [Releases](../../releases) 下载 exe 直接运行（需要管理员权限）。先开工具或先开游戏都行，关游戏后自动退出。
- **构建**：Rust + Windows 10/11 SDK（要用到 rc.exe），`cargo build --release`。

> 非官方工具，与米哈游无关。修改游戏内存可能违反用户协议，有封号风险，后果自负。

许可证：[GPL-3.0](LICENSE)
