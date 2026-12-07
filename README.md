# 星布谷地工具箱

《星布谷地》（PetitPlanet.exe）的 PC 端小工具，在托盘运行，带设置面板。

| 页面 | 功能 | 快捷键 |
| --- | --- | --- |
| 帧率 | 解锁 60 帧以上：60 / 90 / 120 / 144 / 165 / 不限 | |
| 拍照 | 隐藏全部界面；单独隐藏 UID、延迟、导航栏、任务导览、左下按钮 | F10（全部） |
| 镜头 | 自由视角：鼠标转动，方向键移动，PageUp / PageDown 升降，按住 Shift 加速，Home / End 变焦；视野（FOV）5°–100° | F9（自由视角） |

快捷键只在游戏窗口位于前台时生效。

- **原理**：用 `ReadProcessMemory` / `WriteProcessMemory` 从外部修改少量数据：Unity 的 `targetFrameRate`、界面摄像机的 `cullingMask`、界面元素的缩放、Cinemachine 镜头的跟随目标、轨道参数和视野。关闭功能或退出工具时恢复原值。不注入 DLL，不修改游戏代码和文件，不绕过反作弊。
- **用法**：从 [Releases](../../releases) 下载 exe 直接运行（需要管理员权限）。与游戏的启动顺序不限，游戏退出时自动退出。
- **构建**：Rust + Windows 10/11 SDK（要用到 rc.exe），`cargo build --release`。

> 非官方工具，与米哈游无关。修改游戏内存可能违反用户协议，有封号风险，后果自负。

许可证：[GPL-3.0](LICENSE)
