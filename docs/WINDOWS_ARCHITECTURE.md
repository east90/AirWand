# AirWand Windows 11 架构与技术说明

本文档说明 **AirWand Windows 11 (x64)** 版本为解决 Google Chromecast 语音遥控器（G9N9N）在 Windows 11 下的两个核心系统限制所采用的架构设计。

---

## 核心技术设计

### 1. 捕获 G9N9N 全部 14 个普通物理按键（WUDFHost HOGP Tap）
- **背景**：G9N9N（`VID=18D1 / PID=9450`）所有按键均通过 BLE HID Consumer Control（`0x0C:0x01`）上报，其短报告长度与 HID 描述符声明存在差异，导致 Windows 11 系统驱动 `microsoft.bluetooth.profiles.hidovergatt.dll`（运行在 `WUDFHost.exe` 中）会在驱动层静默丢弃按键。
- **方案**：
  - 使用极简零外部依赖的原生 C DLL（`windows/tap/airwand_hogp_tap.c`，由 `windows/build.rs` 在构建期自动编译为 18 KB DLL 并通过 `include_bytes!` 嵌入 `AirWand.exe`）；
  - 启动时校验 `hidovergatt.dll` 的 SHA-256 与函数入口签名（不匹配时自动旁路，确保系统安全）；
  - 仅针对匹配遥控器 6 字节蓝牙 MAC 的报告通过本机回环 UDP (`127.0.0.1:47545`) 回传，并就地清零原缓冲防止重复触发；
  - 内置 6 秒心跳租约（`127.0.0.1:47546`），`AirWand.exe` 退出后自动旁路无残留。

### 2. 硬件级 USB/IP 虚拟 HID 键盘（兼容豆包等输入法语音热键）
- **背景**：部分输入法（如豆包输入法）会检查低级键盘钩子的 `LLKHF_INJECTED` 标志，丢弃普通用户态 `SendInput` / `keybd_event` 模拟按键。
- **方案**：
  - `windows/src/usbip_kbd.rs` 内置纯 Rust 实现的 **USB/IP v1.1.1 虚拟 HID 键盘服务端**（TCP 3240），配合微软官方签名的 `usbip-win2` 驱动向 Windows 内核注册真实 USB HID 键盘；
  - 发出的按键不带 `LLKHF_INJECTED` 标志，可原生唤起豆包输入法「长按右 Alt / 免按右 Alt + 空格」，并穿透 UAC 管理员窗口（UIPI）。

### 3. 16 kHz ATVV v1.0 语音流与 WASAPI 直连
- `windows/src/ble.rs` 实现完整 ATVV v1.0 握手、DIS 固件/电量读取、`MIC_EXTEND` 8 秒保活与 180 ms 尾音排空；
- `windows/src/audio.rs` 通过 WASAPI 严格绑定 `CABLE Input`（VB-Cable），执行连续相位重采样，支持说话时自动切默认录音麦并在结束时恢复，且绝不漏音到物理扬声器。

### 4. 可视化自定义与免 UAC 静默自启
- `windows/src/app_picker.rs`：扫描开始菜单、桌面快捷方式与 UWP 应用，支持智能切前台唤起与低级钩子录制系统级组合键；
- `windows/src/autostart.rs`：通过 Windows 任务计划程序创建交互式高权限登录任务 `AirWandElevatedAutoStart`（关闭电池与 72 小时限制），以 `--silent` 参数静默驻留托盘。

---

## 构建说明

### Windows 11 本机（Rust + MinGW-w64）
```powershell
cd windows
cargo test --target x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```
`windows/build.rs` 会自动调用 `gcc` 编译 `tap/airwand_hogp_tap.c` 并用 `windres` 嵌入图标与 UAC 清单。

### 适配新版本 Windows Update
若未来 Windows 11 更新了 `hidovergatt.dll`，日志中会出现 `hidovergatt.dll SHA-256 not in KNOWN_LAYOUTS`。只需在 `windows/src/wudf_tap.rs` 的 `KNOWN_LAYOUTS` 中补充对应版本的 SHA-256、RVA 与入口签名即可。
