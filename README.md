# AirWand

把闲置的 **Google Chromecast Voice Remote（G9N9N 遥控器）** 变成 **macOS & Windows 11** 通用的无线语音魔杖与 AI 快捷键控制器。

- **无线语音输入**：完整实现 Google ATVV v1.0 协议（16 kHz IMA-ADPCM 实时解码 + `MIC_EXTEND` 长句保活 + 点按免提/按住说话双模式），无缝联动**豆包输入法**、Windows 11 听写等语音输入工具。
- **全 15 键自定义映射**：支持方向键/OK 确认、一键呼出 **Gemini / Muse / ChatGPT / 任意本地或 UWP 应用**、**交互式 `⌘+Tab` / `Alt+Tab` 多应用连按切换**、自定义系统级组合键。
- **无干扰后台常驻**：macOS 顶部菜单栏常驻（无 Dock 图标）、Windows 11 右下角系统托盘常驻（无任务栏占位），双端均支持**开机自动启动**。

---

## 双端能力对比

| 能力 | macOS (`AirWand.app` v1.0) | Windows 11 x64 (`AirWand.exe` v1.0) |
| :--- | :--- | :--- |
| **实现语言** | 原生 Swift + SwiftUI + CoreBluetooth + CoreAudio HAL | 原生 Rust + WinRT BLE + WASAPI + 18 KB C HOGP Tap DLL |
| **虚拟麦克风** | BlackHole 2ch（直连 HALOutput，绝不漏音到音箱） | VB-Cable（WASAPI 直连 `CABLE Input` + 自动切麦） |
| **普通 14 键捕获** | 纯用户态 `BTLEServer` 内存日志恢复（免 Root） | 内嵌 18 KB 原生 WUDFHost HOGP 拦截 DLL（SHA-256 签名校验 + 心跳旁路） |
| **输入法快捷键注入** | `CGEvent`（联动豆包长按 `Fn` 等） | 内置纯 Rust **USB/IP v1.1.1 硬件级虚拟 HID 键盘**（穿透 `LLKHF_INJECTED` 限制，原生唤起豆包「右 Alt」） |
| **AI 助手与自定义键** | 内置 Gemini / Muse 悬浮窗 / ChatGPT / Antigravity / 窗口切换 | 可视化 **APP 选择器**（开始菜单 + UWP + 本地 `.exe`）+ **低级钩子组合键录制** |
| **交互式应用切换** | `⌘ + Tab` 保持连按切换（`◀`/`▶` 挑选，`OK` 确认，`返回` 取消） | `Alt + Tab` 保持连按切换（同款交互） |
| **后台与开机自启** | `LSUIElement` 仅驻留菜单栏 + `SMAppService` 登录项 | 纯系统托盘常驻 + 免 UAC 高权限计划任务（`--silent` 静默自启） |

---

## 项目结构

```text
.
├── Package.swift                        # macOS SwiftPM 工程配置
├── build_app.sh                         # macOS 一键编译、签名并打包 dist/AirWand.app
├── Sources/G9N9NBridge/                 # macOS 原生 Swift 源码
│   ├── main.swift                       # 运行时编排与按键路由
│   ├── ATVVVoiceManager.swift           # CoreBluetooth ATVV v1.0 语音协议 + 免 UUID 多遥控器自动发现
│   ├── AudioOutputEngine.swift          # CoreAudio HALOutput 直连 BlackHole 2ch
│   ├── IMAADPCMDecoder.swift            # 16kHz / 8kHz IMA-ADPCM 解码器
│   ├── BTLEServerLogMonitor.swift       # G9N9N 26.2 / 26.7 批次普通按键捕获（支持多遥控器）
│   ├── KeyInjector.swift                # CGEvent 按键注入 + 交互式 Cmd+Tab 应用切换器
│   ├── VoiceDictationController.swift   # 语音输入法联动 + 自动切麦还原
│   ├── InputBoxLocator.swift            # 辅助功能输入框定位
│   ├── LaunchAtLoginManager.swift       # macOS 开机自启（SMAppService + LaunchAgent）
│   ├── AppUI.swift                      # 顶部菜单栏 + 3 标签 SwiftUI 主界面
│   └── Config.swift                     # 配置读写
├── config/                              # macOS 图标、Info.plist、默认键位与蓝牙日志描述文件
├── scripts/
│   ├── generate_icon.swift              # CoreGraphics 矢量 macOS/Windows 图标渲染脚本
│   └── setup_dev_cert.sh                # 一键生成并信任本机签名证书（重编译免重授 TCC 权限）
├── windows/                             # Windows 11 x64 原生 Rust + C 源码
│   ├── Cargo.toml / build.rs
│   ├── README_WINDOWS.md                # Windows 11 安装与使用指南
│   ├── assets/                          # 应用图标、UAC 清单与内嵌 18 KB airwand_hogp_tap.dll
│   ├── tap/airwand_hogp_tap.c           # WUDFHost HOGP 拦截 DLL 完整 C 源码
│   └── src/                             # Rust 模块（ble / usbip_kbd / wudf_tap / audio / gui / app_picker / ...）
└── docs/
    └── WINDOWS_ARCHITECTURE.md          # Windows 11 架构设计（USB/IP 虚拟键盘 + WUDFHost HOGP 拦截）
```

---

## 快速构建

### macOS (`AirWand.app`)
1. 安装虚拟声卡 [BlackHole 2ch](https://existential.audio/blackhole/)；
2. （针对 `26.2` / `26.7` 等未加密 HOGP 固件批次）双击安装 [config/G9N9N-BluetoothLogging.mobileconfig](config/G9N9N-BluetoothLogging.mobileconfig)；
3. （可选，推荐）首次本地构建前运行一次 `./scripts/setup_dev_cert.sh` 建立受信任的本机签名证书，避免后续重新打包时重置系统辅助功能/蓝牙权限；
4. 编译并打包：
   ```bash
   ./build_app.sh
   open dist/AirWand.app
   ```
5. 首次运行按提示授予「蓝牙」与「辅助功能」权限即可（蓝牙已配对的 G9N9N 遥控器会自动接入，无需手填 UUID，支持多支遥控器热切换）。

### Windows 11 x64 (`AirWand.exe`)
详细安装步骤（含 VB-Cable 与 `usbip-win2` 驱动说明）请见 [windows/README_WINDOWS.md](windows/README_WINDOWS.md) 与 [docs/WINDOWS_ARCHITECTURE.md](docs/WINDOWS_ARCHITECTURE.md)。

在 Windows 11 本机（Rust + MinGW-w64）编译：
```powershell
cd windows
cargo test
cargo build --release
```

在 macOS 上交叉编译 Windows 11 x64（需已安装 `x86_64-pc-windows-gnu` 目标与 `mingw-w64`）：
```bash
cd windows
cargo build --release --target x86_64-pc-windows-gnu
```
