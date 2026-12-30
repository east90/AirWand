import SwiftUI
import AppKit
import AVFoundation

@MainActor
public final class VoiceMeterModel: ObservableObject {
    @Published public var levels: [Float] = Array(repeating: 0, count: 28)
    private var lastPushTime: CFAbsoluteTime = 0

    public init() {}

    public func push(_ level: Float) {
        let now = CFAbsoluteTimeGetCurrent()
        guard now - lastPushTime >= 0.06 else { return }
        lastPushTime = now
        levels.removeFirst()
        levels.append(level)
    }

    public func reset() {
        levels = Array(repeating: 0, count: 28)
    }
}

@MainActor
public final class AppViewModel: ObservableObject {
    public let voiceMeter = VoiceMeterModel()
    @Published public var config: BridgeConfig
    @Published public var isBridgeEnabled: Bool = true
    @Published public var isLaunchAtLoginEnabled: Bool = LaunchAtLoginManager.isEnabled
    @Published public var connectionStatus: String = "正在连接 Chromecast Remote..."
    @Published public var isConnected: Bool = false
    @Published public var isAccessibilityGranted: Bool = false
    @Published public var isLogRedacted: Bool = false

    // Visual Demo & Voice state
    @Published public var pressedButtons: Set<G9N9NButton> = []
    @Published public var lastButtonText: String = "等待按键..."
    @Published public var isVoiceActive: Bool = false
    @Published public var lastVoiceInfo: String = "按住遥控器「语音键」说一句话试试"
    @Published public var hasLastVoice: Bool = false
    @Published public var autoPlayback: Bool = false
    @Published public var isPlayingBack: Bool = false
    @Published public var eventLogs: [String] = []
    @Published public var clearTestBoxToken: Int = 0

    public var onConfigChanged: ((BridgeConfig) -> Void)?
    public var onStatusIconRefresh: (() -> Void)?

    private var lastWAVData: Data?
    private var audioPlayer: AVAudioPlayer?
    private var permissionTimer: Timer?
    private let keyInjector = KeyInjector()

    private let timeFormatter: DateFormatter = {
        let df = DateFormatter()
        df.dateFormat = "HH:mm:ss"
        return df
    }()

    public init(config: BridgeConfig) {
        self.config = config
        self.isAccessibilityGranted = keyInjector.isAccessibilityTrusted()
        startPermissionPolling()
    }

    private func startPermissionPolling() {
        permissionTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let trusted = self.keyInjector.isAccessibilityTrusted()
                if trusted != self.isAccessibilityGranted {
                    self.isAccessibilityGranted = trusted
                    self.appendLog(trusted ? "✅ 辅助功能权限已开启" : "⚠️ 辅助功能权限未开启")
                }
            }
        }
    }

    public func saveConfig() {
        do {
            try config.save()
            onConfigChanged?(config)
        } catch {
            appendLog("❌ 保存配置失败: \(error.localizedDescription)")
        }
    }

    public func setLaunchAtLogin(_ enabled: Bool) {
        _ = LaunchAtLoginManager.setEnabled(enabled)
        self.isLaunchAtLoginEnabled = LaunchAtLoginManager.isEnabled
        appendLog(self.isLaunchAtLoginEnabled ? "✅ 已开启开机自动启动" : "⏹️ 已关闭开机自动启动")
        onStatusIconRefresh?()
    }

    public func openAccessibilitySettings() {
        _ = keyInjector.checkAccessibility(prompt: true)
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
    }

    public func updateConnection(connected: Bool, message: String) {
        self.isConnected = connected
        self.connectionStatus = message
        appendLog(connected ? "🔗 \(message)" : "⚠️ \(message)")
        onStatusIconRefresh?()
    }

    public func recordButton(_ button: G9N9NButton, pressed: Bool, actionDesc: String) {
        if pressed {
            pressedButtons.insert(button)
            lastButtonText = "\(button.displayName)  →  \(actionDesc)"
            appendLog("⬇️ \(button.displayName) (\(actionDesc))")
        } else {
            pressedButtons.remove(button)
        }
    }

    public func updateVoiceActive(_ active: Bool) {
        isVoiceActive = active
        if active {
            lastVoiceInfo = "🔴 正在接收语音 (16kHz IMA-ADPCM)..."
            appendLog("🎙️ 开始接收语音")
        } else {
            voiceMeter.reset()
        }
        onStatusIconRefresh?()
    }

    public func pushVoiceLevel(_ level: Float) {
        voiceMeter.push(level)
    }

    public func handleVoiceRecorded(samples: [Int16], sampleRate: Double, duration: TimeInterval, packets: Int) {
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let wav = IMAADPCMDecoder.makeWAVData(samples: samples, sampleRate: UInt32(sampleRate))
            var peak = 0
            for s in samples {
                let a = abs(Int(s))
                if a > peak { peak = a }
            }
            let pct = Int(Double(peak) / 327.68)
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.lastWAVData = wav
                self.hasLastVoice = true
                self.lastVoiceInfo = String(format: "✅ 已录制 %.2f 秒（%d 包，峰值 %d%%）", duration, packets, pct)
                self.appendLog(String(format: "🎙️ 语音结束：%.2fs，峰值 %d%%", duration, pct))
            }
        }
    }

    public func playLastVoice() {
        guard let data = lastWAVData else { return }
        do {
            audioPlayer?.stop()
            let player = try AVAudioPlayer(data: data)
            player.volume = 1.0
            player.prepareToPlay()
            player.play()
            self.audioPlayer = player
            self.isPlayingBack = true
            let dur = player.duration
            DispatchQueue.main.asyncAfter(deadline: .now() + dur + 0.1) { [weak self] in
                if self?.audioPlayer === player {
                    self?.isPlayingBack = false
                }
            }
        } catch {
            appendLog("❌ 回放失败: \(error.localizedDescription)")
        }
    }

    public func appendLog(_ text: String) {
        let ts = timeFormatter.string(from: Date())
        eventLogs.insert("[\(ts)] \(text)", at: 0)
        if eventLogs.count > 50 {
            eventLogs.removeLast()
        }
    }

    public func clearLogs() {
        eventLogs.removeAll()
    }
}

// MARK: - Isolated Native NSTextView (IME-safe) & Voice Waveform

struct NativeTestTextView: NSViewRepresentable {
    let clearToken: Int

    final class Coordinator {
        var lastClearToken: Int = 0
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.borderType = .noBorder
        scrollView.drawsBackground = true
        scrollView.backgroundColor = .textBackgroundColor

        let textView = NSTextView()
        textView.isEditable = true
        textView.isSelectable = true
        textView.isRichText = false
        textView.allowsUndo = true
        textView.font = NSFont.systemFont(ofSize: 13)
        textView.textColor = .labelColor
        textView.backgroundColor = .textBackgroundColor
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainerInset = NSSize(width: 6, height: 6)
        textView.textContainer?.widthTracksTextView = true

        scrollView.documentView = textView
        return scrollView
    }

    func updateNSView(_ nsView: NSScrollView, context: Context) {
        if context.coordinator.lastClearToken != clearToken {
            context.coordinator.lastClearToken = clearToken
            if let tv = nsView.documentView as? NSTextView {
                tv.string = ""
            }
        }
    }
}

struct VoiceWaveformView: View {
    @ObservedObject var meter: VoiceMeterModel
    let isActive: Bool

    var body: some View {
        HStack(alignment: .center, spacing: 4) {
            ForEach(0..<meter.levels.count, id: \.self) { idx in
                let h = max(4, CGFloat(meter.levels[idx]) * 46)
                Capsule()
                    .fill(isActive ? Color.red : Color.gray.opacity(0.35))
                    .frame(width: 6, height: h)
            }
        }
        .frame(maxWidth: .infinity)
        .frame(height: 52)
        .background(RoundedRectangle(cornerRadius: 8).fill(Color.black.opacity(0.06)))
    }
}

// MARK: - Main Tabbed Window

struct MainContentView: View {
    @ObservedObject var vm: AppViewModel

    var body: some View {
        TabView {
            VoiceSetupTab(vm: vm)
                .tabItem { Label("语音输入", systemImage: "mic.fill") }

            VisualDemoTab(vm: vm)
                .tabItem { Label("实时测试 Demo", systemImage: "appletvremote.gen4.fill") }

            KeymapTab(vm: vm)
                .tabItem { Label("按键映射", systemImage: "keyboard") }
        }
        .padding(14)
        .frame(width: 680, height: 520)
    }
}

// MARK: - Tab 1: Voice Input & Status

struct VoiceSetupTab: View {
    @ObservedObject var vm: AppViewModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                // Status & Permissions Card
                GroupBox("连接与权限状态（纯用户态，无需管理员权限）") {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Circle()
                                .fill(vm.isConnected ? Color.green : Color.orange)
                                .frame(width: 10, height: 10)
                            Text(vm.connectionStatus)
                                .font(.system(size: 13, weight: .semibold))
                            Spacer()
                            Toggle("启用遥控器控制", isOn: $vm.isBridgeEnabled)
                                .toggleStyle(.switch)
                                .controlSize(.small)
                        }

                        HStack {
                            Image(systemName: "power.circle.fill")
                                .foregroundColor(vm.isLaunchAtLoginEnabled ? .blue : .secondary)
                            Text("开机自动启动（登录 Mac 后静默驻留顶部菜单栏）")
                                .font(.system(size: 12))
                            Spacer()
                            Toggle("", isOn: Binding(
                                get: { vm.isLaunchAtLoginEnabled },
                                set: { vm.setLaunchAtLogin($0) }
                            ))
                            .labelsHidden()
                            .toggleStyle(.switch)
                            .controlSize(.small)
                        }

                        Divider()

                        HStack {
                            Image(systemName: vm.isAccessibilityGranted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                                .foregroundColor(vm.isAccessibilityGranted ? .green : .orange)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(vm.isAccessibilityGranted ? "辅助功能权限：已就绪" : "辅助功能权限：未开启")
                                    .font(.system(size: 12, weight: .semibold))
                                Text("用于自动定位输入框、触发豆包输入法快捷键、发送 OK 回车键")
                                    .font(.caption)
                                    .foregroundColor(.secondary)
                            }
                            Spacer()
                            if !vm.isAccessibilityGranted {
                                Button("去系统设置开启") {
                                    vm.openAccessibilitySettings()
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                            }
                        }

                        if vm.isLogRedacted {
                            HStack {
                                Image(systemName: "exclamationmark.octagon.fill").foregroundColor(.red)
                                Text("蓝牙日志被系统隐藏（<private>），请确认已安装 G9N9N-BluetoothLogging.mobileconfig")
                                    .font(.caption)
                                    .foregroundColor(.red)
                            }
                        }
                    }
                    .padding(6)
                }

                // Voice Dictation Card
                GroupBox("豆包 / 第三方输入法语音联动") {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack {
                            Text("触发快捷键：")
                                .frame(width: 96, alignment: .leading)
                            Picker("", selection: Binding(
                                get: { vm.config.voice.resolvedTriggerPreset },
                                set: { newVal in
                                    vm.config.voice.triggerPreset = newVal.rawValue
                                    vm.saveConfig()
                                }
                            )) {
                                ForEach(VoiceTriggerPreset.allCases) { preset in
                                    Text(preset.displayName).tag(preset)
                                }
                            }
                            .labelsHidden()
                        }

                        Toggle("按下语音键时，自动定位并聚焦当前页面的输入框", isOn: Binding(
                            get: { vm.config.voice.resolvedAutoFocus },
                            set: { newVal in
                                vm.config.voice.autoFocusInputBox = newVal
                                vm.saveConfig()
                            }
                        ))

                        Toggle("说话时自动将系统输入麦切到 \(vm.config.voice.outputDeviceName)，松手自动还原", isOn: Binding(
                            get: { vm.config.voice.resolvedAutoSwitchMic },
                            set: { newVal in
                                vm.config.voice.autoSwitchMic = newVal
                                vm.saveConfig()
                            }
                        ))

                        Toggle("点按免提模式（按一下开始说，再按一下结束；关闭则为按住说话）", isOn: Binding(
                            get: { vm.config.voice.resolvedTapToTalk },
                            set: { newVal in
                                vm.config.voice.tapToTalk = newVal
                                vm.saveConfig()
                            }
                        ))

                        HStack {
                            Text("语音状态：")
                                .font(.caption)
                                .foregroundColor(.secondary)
                            Text(vm.lastVoiceInfo)
                                .font(.caption)
                                .foregroundColor(vm.isVoiceActive ? .red : .primary)
                        }
                    }
                    .padding(6)
                }

                // Quick Interactive Test Box
                GroupBox("快速体验区（测试自动定位输入框 + 豆包语音输入 + OK 回车）") {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("提示：无需用鼠标点下面的输入框，直接按住遥控器「语音键」说话，松手文字上屏后按「OK 键」即可回车。")
                            .font(.caption)
                            .foregroundColor(.secondary)

                        NativeTestTextView(clearToken: vm.clearTestBoxToken)
                            .frame(height: 82)
                            .overlay(
                                RoundedRectangle(cornerRadius: 6)
                                    .stroke(Color.gray.opacity(0.35), lineWidth: 1)
                            )

                        HStack {
                            Text("最近日志：\(vm.eventLogs.first ?? "暂无")")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundColor(.secondary)
                                .lineLimit(1)
                            Spacer()
                            Button("清空文本") { vm.clearTestBoxToken &+= 1 }
                                .controlSize(.small)
                        }
                    }
                    .padding(6)
                }
            }
            .padding(4)
        }
    }
}

// MARK: - Tab 2: Visual Remote Demo

struct RemoteButtonPill: View {
    let label: String
    let active: Bool
    var activeColor: Color = .blue
    var width: CGFloat = 54
    var height: CGFloat = 32
    var cornerRadius: CGFloat = 16

    var body: some View {
        Text(label)
            .font(.system(size: 11, weight: .semibold))
            .foregroundColor(active ? .white : .primary)
            .frame(width: width, height: height)
            .background(
                RoundedRectangle(cornerRadius: cornerRadius)
                    .fill(active ? activeColor : Color(nsColor: .controlBackgroundColor))
            )
            .overlay(
                RoundedRectangle(cornerRadius: cornerRadius)
                    .stroke(active ? activeColor : Color.gray.opacity(0.35), lineWidth: active ? 2 : 1)
            )
            .shadow(color: active ? activeColor.opacity(0.55) : .clear, radius: 6)
            .scaleEffect(active ? 1.06 : 1.0)
            .animation(.easeOut(duration: 0.08), value: active)
    }
}

struct VisualDemoTab: View {
    @ObservedObject var vm: AppViewModel

    var body: some View {
        HStack(spacing: 18) {
            VStack(spacing: 10) {
                Text("AirWand 实时按键面板")
                    .font(.headline)

                HStack(alignment: .center, spacing: 8) {
                    VStack(spacing: 10) {
                        ZStack {
                            Circle()
                                .fill(Color(nsColor: .windowBackgroundColor))
                                .frame(width: 122, height: 122)
                                .overlay(Circle().stroke(Color.gray.opacity(0.3), lineWidth: 1.5))

                            VStack(spacing: 4) {
                                RemoteButtonPill(label: "▲", active: vm.pressedButtons.contains(.up), width: 32, height: 26, cornerRadius: 13)
                                HStack(spacing: 4) {
                                    RemoteButtonPill(label: "◀", active: vm.pressedButtons.contains(.left), width: 26, height: 32, cornerRadius: 13)
                                    RemoteButtonPill(label: "OK", active: vm.pressedButtons.contains(.ok), activeColor: .green, width: 42, height: 42, cornerRadius: 21)
                                    RemoteButtonPill(label: "▶", active: vm.pressedButtons.contains(.right), width: 26, height: 32, cornerRadius: 13)
                                }
                                RemoteButtonPill(label: "▼", active: vm.pressedButtons.contains(.down), width: 32, height: 26, cornerRadius: 13)
                            }
                        }

                        HStack(spacing: 12) {
                            RemoteButtonPill(label: "↩ 返回", active: vm.pressedButtons.contains(.back))
                            RemoteButtonPill(label: "🎙 语音", active: vm.pressedButtons.contains(.voice) || vm.isVoiceActive, activeColor: .red)
                        }
                        HStack(spacing: 12) {
                            RemoteButtonPill(label: "🏠 主页", active: vm.pressedButtons.contains(.home))
                            RemoteButtonPill(label: "🔇 静音", active: vm.pressedButtons.contains(.mute))
                        }
                        HStack(spacing: 12) {
                            RemoteButtonPill(label: "YouTube", active: vm.pressedButtons.contains(.youtube), activeColor: .red)
                            RemoteButtonPill(label: "Netflix", active: vm.pressedButtons.contains(.netflix), activeColor: .red)
                        }
                        HStack(spacing: 12) {
                            RemoteButtonPill(label: "⏻ 电源", active: vm.pressedButtons.contains(.power), activeColor: .orange)
                            RemoteButtonPill(label: "⇄ 输入", active: vm.pressedButtons.contains(.input), activeColor: .purple)
                        }
                    }
                    .padding(.vertical, 16)
                    .padding(.horizontal, 14)
                    .background(RoundedRectangle(cornerRadius: 26).fill(Color.gray.opacity(0.10)))
                    .overlay(RoundedRectangle(cornerRadius: 26).stroke(Color.gray.opacity(0.3), lineWidth: 1.5))

                    VStack(spacing: 6) {
                        RemoteButtonPill(label: "音+", active: vm.pressedButtons.contains(.volumeUp), width: 34, height: 46, cornerRadius: 10)
                        RemoteButtonPill(label: "音-", active: vm.pressedButtons.contains(.volumeDown), width: 34, height: 46, cornerRadius: 10)
                    }
                }

                Text(vm.lastButtonText)
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundColor(.secondary)
                    .lineLimit(1)
            }
            .frame(width: 235)

            Divider()

            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("语音波形与调试回放 (16kHz ADPCM)")
                            .font(.subheadline.bold())
                        Spacer()
                        Text("仅手动点击回放")
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }

                    VoiceWaveformView(meter: vm.voiceMeter, isActive: vm.isVoiceActive)

                    HStack {
                        Text(vm.lastVoiceInfo)
                            .font(.caption)
                            .foregroundColor(vm.isVoiceActive ? .red : .secondary)
                        Spacer()
                        Button(action: { vm.playLastVoice() }) {
                            Label(vm.isPlayingBack ? "播放中..." : "回放录音", systemImage: "speaker.wave.2.fill")
                        }
                        .controlSize(.small)
                        .disabled(!vm.hasLastVoice || vm.isPlayingBack)
                    }
                }
                .padding(10)
                .background(RoundedRectangle(cornerRadius: 10).fill(Color(nsColor: .controlBackgroundColor)))
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.gray.opacity(0.25), lineWidth: 1))

                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text("实时事件日志")
                            .font(.subheadline.bold())
                        Spacer()
                        Button("清空") { vm.clearLogs() }
                            .buttonStyle(.borderless)
                            .font(.caption)
                    }

                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 3) {
                            ForEach(Array(vm.eventLogs.enumerated()), id: \.offset) { _, line in
                                Text(line)
                                    .font(.system(size: 11, design: .monospaced))
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                        .padding(6)
                    }
                    .frame(maxHeight: .infinity)
                    .background(RoundedRectangle(cornerRadius: 8).fill(Color.black.opacity(0.05)))
                }
            }
            .frame(minWidth: 340)
        }
        .padding(6)
    }
}

// MARK: - Tab 3: Button Mapping Editor

struct KeymapTab: View {
    @ObservedObject var vm: AppViewModel

    private struct ActionOption: Identifiable, Hashable {
        let id: String
        let label: String
        let action: BridgeConfig.ButtonAction

        func hash(into hasher: inout Hasher) { hasher.combine(id) }
        static func == (lhs: ActionOption, rhs: ActionOption) -> Bool { lhs.id == rhs.id }
    }

    private let options: [ActionOption] = [
        ActionOption(id: "key:return",        label: "回车 (Return)",     action: .init(type: "key", key: "return")),
        ActionOption(id: "key:space",         label: "空格 (Space)",      action: .init(type: "key", key: "space")),
        ActionOption(id: "key:escape",        label: "取消 (Escape)",     action: .init(type: "key", key: "escape")),
        ActionOption(id: "key:delete",        label: "退格 (Delete)",     action: .init(type: "key", key: "delete")),
        ActionOption(id: "key:up",            label: "方向键 ↑",          action: .init(type: "key", key: "up")),
        ActionOption(id: "key:down",          label: "方向键 ↓",          action: .init(type: "key", key: "down")),
        ActionOption(id: "key:left",          label: "方向键 ←",          action: .init(type: "key", key: "left")),
        ActionOption(id: "key:right",         label: "方向键 →",          action: .init(type: "key", key: "right")),
        ActionOption(id: "key:page_up",       label: "上一页 (PageUp)",   action: .init(type: "key", key: "page_up")),
        ActionOption(id: "key:page_down",     label: "下一页 (PageDown)", action: .init(type: "key", key: "page_down")),
        ActionOption(id: "app_switcher:-",    label: "窗口：多应用连按切换 (⌘+Tab 保持)", action: .init(type: "app_switcher")),
        ActionOption(id: "key:command+tab",   label: "窗口：快速切回上个应用 (⌘ + Tab)", action: .init(type: "key", key: "tab", modifiers: ["command"])),
        ActionOption(id: "key:command+grave", label: "窗口：同应用切换窗口 (⌘ + `)", action: .init(type: "key", key: "grave", modifiers: ["command"])),
        ActionOption(id: "key:control+up",    label: "窗口：调度中心 (⌃ + ↑)",      action: .init(type: "key", key: "up", modifiers: ["control"])),
        ActionOption(id: "key:control+left",  label: "桌面：切换到左侧空间 (⌃ + ←)", action: .init(type: "key", key: "left", modifiers: ["control"])),
        ActionOption(id: "key:control+right", label: "桌面：切换到右侧空间 (⌃ + →)", action: .init(type: "key", key: "right", modifiers: ["control"])),
        ActionOption(id: "media:play_pause",  label: "媒体：播放 / 暂停", action: .init(type: "media", action: "play_pause")),
        ActionOption(id: "media:volume_up",   label: "系统：音量 +",      action: .init(type: "media", action: "volume_up")),
        ActionOption(id: "media:volume_down", label: "系统：音量 -",      action: .init(type: "media", action: "volume_down")),
        ActionOption(id: "media:mute",        label: "系统：静音",        action: .init(type: "media", action: "mute")),
        ActionOption(id: "media:next",        label: "媒体：下一曲",      action: .init(type: "media", action: "next")),
        ActionOption(id: "media:previous",    label: "媒体：上一曲",      action: .init(type: "media", action: "previous")),
        ActionOption(id: "app:/Applications/Gemini.app",      label: "AI 助手：呼出 Gemini",       action: .init(type: "app", target: "/Applications/Gemini.app")),
        ActionOption(id: "app:/Applications/Muse.app",        label: "AI 助手：呼出 Muse 主窗口",   action: .init(type: "app", target: "/Applications/Muse.app")),
        ActionOption(id: "key:option+space",                  label: "AI 助手：Muse 悬浮浮窗 (⌥ + Space)", action: .init(type: "key", key: "space", modifiers: ["option"])),
        ActionOption(id: "key:control+space",                 label: "AI 助手：Muse 悬浮浮窗 (⌃ + Space)", action: .init(type: "key", key: "space", modifiers: ["control"])),
        ActionOption(id: "app:/Applications/ChatGPT.app",     label: "AI 助手：呼出 ChatGPT",      action: .init(type: "app", target: "/Applications/ChatGPT.app")),
        ActionOption(id: "app:/Applications/Antigravity.app", label: "AI 助手：呼出 Antigravity",  action: .init(type: "app", target: "/Applications/Antigravity.app")),
        ActionOption(id: "app:/Applications/豆包浏览器.app",  label: "AI 助手：呼出豆包浏览器",    action: .init(type: "app", target: "/Applications/豆包浏览器.app")),
        ActionOption(id: "url:https://gemini.google.com",     label: "AI 助手：打开 Gemini 网页版", action: .init(type: "url", target: "https://gemini.google.com")),
        ActionOption(id: "none:-",            label: "不触发（停用）",    action: .init(type: "none"))
    ]

    private func optionID(for action: BridgeConfig.ButtonAction?) -> String {
        guard let a = action else { return "none:-" }
        switch a.type {
        case "key":
            let mods = (a.modifiers ?? []).map { $0.lowercased() }.sorted().joined(separator: "+")
            if mods.isEmpty {
                return "key:\(a.key ?? "")"
            }
            return "key:\(mods)+\(a.key ?? "")"
        case "media": return "media:\(a.action ?? "")"
        case "app":   return "app:\(a.target ?? "")"
        case "url":   return "url:\(a.target ?? "")"
        case "app_switcher": return "app_switcher:-"
        default:      return "none:-"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("自定义遥控器各按键对应的 Mac 动作（修改后立即生效）")
                    .font(.caption)
                    .foregroundColor(.secondary)
                Spacer()
                Button("恢复默认") {
                    vm.config.buttons = BridgeConfig.defaultConfig().buttons
                    vm.saveConfig()
                }
                .controlSize(.small)
            }

            List(G9N9NButton.allCases, id: \.self) { button in
                HStack {
                    Text(button.displayName)
                        .frame(width: 150, alignment: .leading)
                        .font(.system(size: 13, weight: .medium))

                    Spacer()

                    if button == .voice {
                        Text("语音输入（在「语音输入」页设置）")
                            .font(.caption)
                            .foregroundColor(.secondary)
                    } else {
                        Picker("", selection: Binding(
                            get: { optionID(for: vm.config.buttons[button.configKey]) },
                            set: { newID in
                                if let opt = options.first(where: { $0.id == newID }) {
                                    vm.config.buttons[button.configKey] = opt.action
                                    vm.saveConfig()
                                }
                            }
                        )) {
                            ForEach(options) { opt in
                                Text(opt.label).tag(opt.id)
                            }
                        }
                        .labelsHidden()
                        .frame(width: 220)
                    }
                }
            }
            .listStyle(.inset)
        }
        .padding(4)
    }
}

// MARK: - Menu Bar + Window Controller

@MainActor
public final class AppWindowAndMenuController: NSObject, NSWindowDelegate {
    private let viewModel: AppViewModel
    private var window: NSWindow?
    private var statusItem: NSStatusItem?
    private var toggleMenuItem: NSMenuItem?
    private var launchAtLoginMenuItem: NSMenuItem?
    private var statusMenuItem: NSMenuItem?

    public init(viewModel: AppViewModel) {
        self.viewModel = viewModel
        super.init()
    }

    public func setup(showWindowImmediately: Bool = false) {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)

        setupMenuBar()
        createMainWindow()

        viewModel.onStatusIconRefresh = { [weak self] in
            self?.refreshMenuBarIcon()
        }
        refreshMenuBarIcon()

        if showWindowImmediately {
            showMainWindow()
        }
    }

    private func setupMenuBar() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        let menu = NSMenu()

        let statusLine = NSMenuItem(title: viewModel.connectionStatus, action: nil, keyEquivalent: "")
        statusLine.isEnabled = false
        menu.addItem(statusLine)
        self.statusMenuItem = statusLine

        menu.addItem(.separator())

        let toggleItem = NSMenuItem(title: "暂停遥控器控制", action: #selector(toggleEnabled), keyEquivalent: "")
        toggleItem.target = self
        menu.addItem(toggleItem)
        self.toggleMenuItem = toggleItem

        let loginItem = NSMenuItem(title: "开机自动启动", action: #selector(toggleLaunchAtLogin), keyEquivalent: "")
        loginItem.target = self
        loginItem.state = viewModel.isLaunchAtLoginEnabled ? .on : .off
        menu.addItem(loginItem)
        self.launchAtLoginMenuItem = loginItem

        let openItem = NSMenuItem(title: "打开主界面...", action: #selector(showMainWindow), keyEquivalent: ",")
        openItem.target = self
        menu.addItem(openItem)

        menu.addItem(.separator())

        let quitItem = NSMenuItem(title: "退出 AirWand", action: #selector(quitApp), keyEquivalent: "q")
        quitItem.target = self
        menu.addItem(quitItem)

        item.menu = menu
        self.statusItem = item
    }

    private func createMainWindow() {
        let rootView = MainContentView(vm: viewModel)
        let hosting = NSHostingController(rootView: rootView)

        let win = NSWindow(contentViewController: hosting)
        win.title = "AirWand — 无线语音遥控助手"
        win.styleMask = [.titled, .closable, .miniaturizable]
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.center()
        self.window = win
    }

    public func refreshMenuBarIcon() {
        guard let button = statusItem?.button else { return }
        let symbolName: String
        if viewModel.isVoiceActive {
            symbolName = "mic.circle.fill"
        } else if viewModel.isConnected {
            symbolName = "appletvremote.gen4.fill"
        } else {
            symbolName = "appletvremote.gen4"
        }
        button.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: "AirWand")
        statusMenuItem?.title = viewModel.connectionStatus
        toggleMenuItem?.title = viewModel.isBridgeEnabled ? "暂停遥控器控制" : "恢复遥控器控制"
        launchAtLoginMenuItem?.state = viewModel.isLaunchAtLoginEnabled ? .on : .off
    }

    @objc private func toggleLaunchAtLogin() {
        viewModel.setLaunchAtLogin(!viewModel.isLaunchAtLoginEnabled)
    }

    @objc public func showMainWindow() {
        window?.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate(ignoringOtherApps: true)
    }

    @objc private func toggleEnabled() {
        viewModel.isBridgeEnabled.toggle()
        refreshMenuBarIcon()
    }

    @objc private func quitApp() {
        NSApplication.shared.terminate(nil)
    }

    public func windowShouldClose(_ sender: NSWindow) -> Bool {
        // Closing window hides to menu bar instead of quitting
        sender.orderOut(nil)
        return false
    }
}
