# AirWand v1.0 — Windows 11 (x64) 完整版

纯 Rust + 原生 C 编写的单文件 Windows 11 遥控器管理程序，**无需安装 Python / .NET / Frida**，原生支持 **豆包输入法右 Alt 语音输入**、**Google G9N9N 全部 15 个物理按键** 以及 **可视化自定义 APP 与任意键盘组合键**。

## 核心能力（v1.0）
1. **硬件级 USB/IP 虚拟键盘（原生支持豆包输入法）**：内置纯 Rust USB/IP v1.1.1 虚拟 HID 键盘服务端，配合微软签名的 `usbip-win2` 驱动发送无 `LLKHF_INJECTED` 标志的真实硬件键盘事件，完美触发豆包输入法「长按右 Alt / 免按右 Alt+空格」与跨管理员窗口快捷键。
2. **18 KB 零依赖原生 WUDFHost HOGP 按键拦截**：内嵌自研原生 DLL，自动校验 `hidovergatt.dll` SHA-256 与函数入口签名，按 MAC 精确捕获 G9N9N 全部 14 个普通键（`Up/Down/Left/Right/OK/Back/Home/Mute/Vol+/Vol-/YouTube/Netflix/Power/Input`）并就地清零防双触发。
3. **16kHz ATVV v1.0 语音流 + WASAPI 直连 VB-Cable**：自动读取遥控器型号/固件/电量，连续相位重采样无损推流到 `CABLE Input`，含 8 秒保活、180ms 尾音排空防吞字与「一键恢复物理默认扬声器」。
4. **14 键可视化自定义（具体 APP + 任意组合键）**：
   - **打开具体 APP（智能唤起）**：自动扫描开始菜单、桌面快捷方式与微软商店 UWP 应用，也支持浏览本地 `.exe` / `.lnk`；若目标软件已在运行则直接还原并切到前台，未运行时以普通桌面用户权限启动；
   - **录制任意键盘组合键**：通过低级键盘钩子录制 `Win + D`、`Alt + F4`、`Win + Shift + S`、`Ctrl + Shift + M` 等系统级组合键，内置 15 个高频快选，并走 USB/IP 硬件虚拟键盘触发。
5. **免 UAC 静默开机自启**：勾选「开机自动启动」会创建无电池限制、无 72 小时超时限制的高权限登录计划任务（`AirWandElevatedAutoStart`），重启登录后零 UAC、零弹窗静默驻留托盘。

## 快速开始（3 步）
1. **安装虚拟麦克风与 USB/IP 虚拟键盘驱动（各需一次）**
   - 虚拟麦克风：[VB-Cable](https://vb-audio.com/Cable/)（安装后确保系统默认扬声器为物理音箱/耳机，非 `CABLE Input`）。
   - 虚拟键盘：运行本目录下 `drivers\USBip-0.9.8.1-x64.exe`（微软官方签名驱动，安装后即可让豆包输入法识别遥控器语音快捷键）。
2. **蓝牙配对遥控器**
   在 Windows 11 蓝牙设置中按住遥控器 **返回键 + Home 键** 配对 `Chromecast Remote`。
3. **双击运行 `AirWand.exe`（允许管理员 UAC）**
   - 在豆包输入法设置中将麦克风选为 `CABLE Output (VB-Audio Virtual Cable)`；
   - 按住遥控器语音键即可直接唤起豆包「右 Alt」实时转写上屏，其他 14 键可在「按键映射 (14键)」页直接点右侧 **「自定义」** 绑定具体 APP 或录制快捷键；
   - 勾选「开机自动启动」后，之后每次开机登录将全程免 UAC 静默驻留托盘。

## 配置文件、日志与架构文档
- 配置文件：`%APPDATA%\AirWand\config.json`
- 运行日志：`%APPDATA%\AirWand\bridge.log`
- 底层架构说明：见 [docs/WINDOWS_ARCHITECTURE.md](../docs/WINDOWS_ARCHITECTURE.md)
