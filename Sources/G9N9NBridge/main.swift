import Foundation
import AppKit

final class BridgeRuntime: @unchecked Sendable {
    private let lock = NSLock()
    private var config: BridgeConfig
    private var isEnabled: Bool = true
    private var isTapVoiceSessionActive: Bool = false
    private var isVoiceDictationActive: Bool = false
    private let keyInjector = KeyInjector()
    private let dictationController: VoiceDictationController
    private var logMonitor: BTLEServerLogMonitor!
    private let voiceManager: ATVVVoiceManager
    private let uiModel: AppViewModel?

    init(config: BridgeConfig, uiModel: AppViewModel?) {
        self.config = config
        self.uiModel = uiModel
        self.dictationController = VoiceDictationController(keyInjector: keyInjector)
        self.voiceManager = ATVVVoiceManager(deviceConfig: config.device, voiceConfig: config.voice)
        self.voiceManager.alwaysKeepRecordingBuffer = (uiModel != nil)

        self.voiceManager.onConnectedRemotesChanged = { [weak self] uuids in
            self?.handleConnectedRemotesChanged(uuids: uuids)
        }
        self.voiceManager.onVoiceStateChanged = { [weak self] active in
            if let uiModel {
                Task { @MainActor in uiModel.updateVoiceActive(active) }
            }
            self?.handleATVVVoiceStateChanged(active: active)
        }

        if let uiModel {
            self.voiceManager.onConnectionChanged = { connected, message in
                Task { @MainActor in uiModel.updateConnection(connected: connected, message: message) }
            }
            self.voiceManager.onVoiceLevel = { level in
                Task { @MainActor in uiModel.pushVoiceLevel(level) }
            }
            self.voiceManager.onVoiceRecorded = { samples, rate, duration, packets in
                Task { @MainActor in
                    uiModel.handleVoiceRecorded(samples: samples, sampleRate: rate, duration: duration, packets: packets)
                }
            }
            self.dictationController.onStatusLog = { msg in
                Task { @MainActor in uiModel.appendLog(msg) }
            }
        }

        self.logMonitor = BTLEServerLogMonitor(
            targetUUIDs: config.device.peripheralUUID.isEmpty ? [] : [config.device.peripheralUUID],
            onButtonEvent: { [weak self] button, pressed, deviceUUID in
                self?.handleButton(button, pressed: pressed, deviceUUID: deviceUUID)
            },
            onRedactedWarning: {
                fputs("[Warning] BTLEServer reports are <private>! Install G9N9N-BluetoothLogging.mobileconfig.\n", stderr)
                if let uiModel {
                    Task { @MainActor in uiModel.isLogRedacted = true }
                }
            }
        )
    }

    func updateConfig(_ newConfig: BridgeConfig) {
        lock.lock()
        self.config = newConfig
        if !newConfig.voice.resolvedTapToTalk {
            self.isTapVoiceSessionActive = false
        }
        lock.unlock()
        voiceManager.updateTapToTalk(newConfig.voice.resolvedTapToTalk)
    }

    func setEnabled(_ enabled: Bool) {
        lock.lock()
        self.isEnabled = enabled
        lock.unlock()
    }

    func start() throws {
        try logMonitor.start()
        voiceManager.start()
    }

    private func handleConnectedRemotesChanged(uuids: [String]) {
        logMonitor.updateTargetUUIDs(uuids)
    }

    /// Fallback & primary voice-dictation trigger for remotes (such as firmware 26.7)
    /// that open ATVV audio directly via AUDIO_START/AUDIO_STOP without emitting HID Report #1 0x09.
    private func handleATVVVoiceStateChanged(active: Bool) {
        lock.lock()
        let currentConfig = self.config
        let enabled = self.isEnabled
        var shouldStartDictation = false
        var shouldEndDictation = false

        if active {
            if enabled && !self.isVoiceDictationActive {
                self.isVoiceDictationActive = true
                if currentConfig.voice.resolvedTapToTalk {
                    self.isTapVoiceSessionActive = true
                }
                shouldStartDictation = true
            }
        } else {
            if self.isVoiceDictationActive {
                self.isVoiceDictationActive = false
                self.isTapVoiceSessionActive = false
                shouldEndDictation = true
            }
        }
        lock.unlock()

        if shouldStartDictation {
            print("[Key] DOWN \(G9N9NButton.voice.displayName) -> voice (ATVV)")
            if let uiModel {
                Task { @MainActor in
                    uiModel.recordButton(.voice, pressed: true, actionDesc: "voice")
                }
            }
            dictationController.handleVoiceKeyDown(config: currentConfig.voice)
        } else if shouldEndDictation {
            print("[Key] UP   \(G9N9NButton.voice.displayName) -> voice (ATVV)")
            if let uiModel {
                Task { @MainActor in
                    uiModel.recordButton(.voice, pressed: false, actionDesc: "voice")
                }
            }
            dictationController.handleVoiceKeyUp(config: currentConfig.voice)
        }
    }

    private func handleButton(_ button: G9N9NButton, pressed: Bool, deviceUUID: String?) {
        lock.lock()
        let currentConfig = self.config
        let enabled = self.isEnabled
        lock.unlock()

        let action = currentConfig.buttons[button.configKey]
        let actionDesc = action.map { "\($0.type):\($0.key ?? $0.action ?? $0.target ?? "-")" } ?? "unmapped"
        print("[Key] \(pressed ? "DOWN" : "UP  ") \(button.displayName) -> \(actionDesc)")

        if let uiModel {
            Task { @MainActor in
                uiModel.recordButton(button, pressed: pressed, actionDesc: actionDesc)
            }
        }

        guard enabled else { return }

        // While interactive Cmd+Tab app switcher HUD is open, D-pad & OK/Back control it directly
        if keyInjector.isAppSwitcherActive && pressed {
            switch button {
            case .right:
                keyInjector.appSwitcherStep(backward: false)
                return
            case .left:
                keyInjector.appSwitcherStep(backward: true)
                return
            case .ok:
                keyInjector.appSwitcherConfirm()
                return
            case .back:
                keyInjector.appSwitcherCancel()
                return
            default:
                break
            }
        }

        if button == .voice {
            if currentConfig.voice.resolvedTapToTalk {
                // Tap-to-Talk (Hands-Free): press once to start, press again to stop
                guard pressed else { return }
                lock.lock()
                let shouldStart = !self.isTapVoiceSessionActive
                self.isTapVoiceSessionActive = shouldStart
                var triggerDown = false
                var triggerUp = false
                if shouldStart {
                    if !self.isVoiceDictationActive {
                        self.isVoiceDictationActive = true
                        triggerDown = true
                    }
                } else {
                    if self.isVoiceDictationActive {
                        self.isVoiceDictationActive = false
                        triggerUp = true
                    }
                }
                lock.unlock()

                if shouldStart {
                    voiceManager.startTapVoiceIfNeeded(preferredUUID: deviceUUID)
                    if triggerDown {
                        dictationController.handleVoiceKeyDown(config: currentConfig.voice)
                    }
                } else {
                    voiceManager.stopTapVoice(preferredUUID: deviceUUID)
                    if triggerUp {
                        dictationController.handleVoiceKeyUp(config: currentConfig.voice)
                    }
                }
            } else {
                // Hold-to-Talk (Push-to-Talk): hold while speaking, release to stop
                if pressed {
                    lock.lock()
                    let triggerDown = !self.isVoiceDictationActive
                    self.isVoiceDictationActive = true
                    lock.unlock()
                    if triggerDown {
                        dictationController.handleVoiceKeyDown(config: currentConfig.voice)
                    }
                } else {
                    voiceManager.handleVoiceButtonReleased(preferredUUID: deviceUUID)
                    lock.lock()
                    let triggerUp = self.isVoiceDictationActive
                    self.isVoiceDictationActive = false
                    lock.unlock()
                    if triggerUp {
                        dictationController.handleVoiceKeyUp(config: currentConfig.voice)
                    }
                }
            }
            return
        }

        if let action {
            keyInjector.handle(action: action, pressed: pressed)
        }
    }
}

@MainActor
func runMain() {
    setbuf(stdout, nil)
    var configPath: String? = nil
    var cliOnly = false

    var args = Array(CommandLine.arguments.dropFirst())
    while !args.isEmpty {
        let arg = args.removeFirst()
        switch arg {
        case "--config", "-c":
            if !args.isEmpty { configPath = args.removeFirst() }
        case "--cli":
            cliOnly = true
        case "--help", "-h":
            print("Usage: g9n9n-bridge [--cli] [--config path/to/keymap.json]")
            return
        default:
            break
        }
    }

    do {
        let config = try BridgeConfig.load(from: configPath)
        let uiModel = cliOnly ? nil : AppViewModel(config: config)
        let runtime = BridgeRuntime(config: config, uiModel: uiModel)

        if let uiModel {
            uiModel.onConfigChanged = { newCfg in
                runtime.updateConfig(newCfg)
            }
        }

        try runtime.start()

        signal(SIGINT) { _ in Foundation.exit(0) }
        signal(SIGTERM) { _ in Foundation.exit(0) }

        if let uiModel {
            let controller = AppWindowAndMenuController(viewModel: uiModel)
            controller.setup(showWindowImmediately: false)
            // Keep UI toggle synced with runtime
            let cancellable = uiModel.$isBridgeEnabled.sink { enabled in
                runtime.setEnabled(enabled)
            }
            withExtendedLifetime((runtime, controller, cancellable)) {
                NSApplication.shared.run()
            }
        } else {
            withExtendedLifetime(runtime) {
                RunLoop.main.run()
            }
        }
    } catch {
        fputs("Fatal error: \(error.localizedDescription)\n", stderr)
        Foundation.exit(1)
    }
}

runMain()
