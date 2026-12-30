import Foundation
import CoreGraphics

/// Orchestrates the complete voice-to-dictation flow when the G9N9N Voice key is pressed/released:
/// 1. Locate & focus the active page's text input box (via AXUIElement)
/// 2. Temporarily switch macOS default input mic to BlackHole 2ch
/// 3. Trigger DoubaoIme / third-party IME voice shortcut (hold or toggle)
/// 4. On release, allow tail audio to drain, end the IME shortcut, and restore the original mic
public final class VoiceDictationController: @unchecked Sendable {
    private let locator = InputBoxLocator()
    private let audioSwitcher = SystemAudioSwitcher()
    private let keyInjector: KeyInjector
    private let queue = DispatchQueue(label: "com.local.g9n9n-bridge.dictation")

    private var activePreset: VoiceTriggerPreset?
    private var sessionToken: UInt64 = 0

    public var onStatusLog: (@Sendable (String) -> Void)?

    public init(keyInjector: KeyInjector) {
        self.keyInjector = keyInjector
    }

    public func handleVoiceKeyDown(config: BridgeConfig.VoiceConfig) {
        queue.async { [weak self] in
            guard let self else { return }
            self.sessionToken &+= 1
            let preset = config.resolvedTriggerPreset

            // 1. Auto-locate & focus input box
            if config.resolvedAutoFocus {
                let res = self.locator.ensureTextInputFocused()
                self.onStatusLog?("🎯 \(res.description)")
            }

            // 2. Auto-switch default mic to BlackHole 2ch
            if config.resolvedAutoSwitchMic {
                let ok = self.audioSwitcher.switchInputTo(deviceName: config.outputDeviceName)
                if ok {
                    self.onStatusLog?("🎤 已临时切换系统输入到 \(config.outputDeviceName)")
                } else {
                    self.onStatusLog?("⚠️ 未找到输入设备 \(config.outputDeviceName)")
                }
            }

            // 3. Trigger voice input method shortcut
            guard preset != .none else { return }
            if !self.keyInjector.isAccessibilityTrusted() {
                self.onStatusLog?("⚠️ 未开启辅助功能权限，无法触发输入法语音快捷键")
                return
            }

            self.activePreset = preset
            self.sendTriggerStart(preset)
            self.onStatusLog?("⌨️ 已触发语音输入：\(preset.displayName)")
        }
    }

    public func handleVoiceKeyUp(config: BridgeConfig.VoiceConfig) {
        queue.async { [weak self] in
            guard let self else { return }
            let token = self.sessionToken
            let preset = self.activePreset
            self.activePreset = nil

            // Allow 280ms for the last spoken syllable to finish playing through BlackHole 2ch
            self.queue.asyncAfter(deadline: .now() + 0.28) { [weak self] in
                guard let self, self.sessionToken == token else { return }

                if let preset {
                    self.sendTriggerEnd(preset)
                    self.onStatusLog?("⌨️ 已结束语音输入")
                }

                if config.resolvedAutoSwitchMic {
                    self.queue.asyncAfter(deadline: .now() + 0.15) { [weak self] in
                        guard let self, self.sessionToken == token else { return }
                        self.audioSwitcher.restorePreviousInput()
                        self.onStatusLog?("🎤 已还原系统默认麦克风")
                    }
                }
            }
        }
    }

    private func sendTriggerStart(_ preset: VoiceTriggerPreset) {
        switch preset {
        case .fnHold:
            keyInjector.postModifierFlags(keyCode: 63, flag: .maskSecondaryFn, pressed: true)
        case .rightOptionHold:
            keyInjector.postModifierFlags(keyCode: 61, flag: .maskAlternate, pressed: true)
        case .rightCommandHold:
            keyInjector.postModifierFlags(keyCode: 54, flag: .maskCommand, pressed: true)
        case .optionSpaceToggle:
            keyInjector.postKeyTap(keyCode: 49, flags: .maskAlternate)
        case .ctrlShiftJToggle:
            keyInjector.postKeyTap(keyCode: 38, flags: [.maskControl, .maskShift])
        case .none:
            break
        }
    }

    private func sendTriggerEnd(_ preset: VoiceTriggerPreset) {
        switch preset {
        case .fnHold:
            keyInjector.postModifierFlags(keyCode: 63, flag: .maskSecondaryFn, pressed: false)
        case .rightOptionHold:
            keyInjector.postModifierFlags(keyCode: 61, flag: .maskAlternate, pressed: false)
        case .rightCommandHold:
            keyInjector.postModifierFlags(keyCode: 54, flag: .maskCommand, pressed: false)
        case .optionSpaceToggle:
            keyInjector.postKeyTap(keyCode: 49, flags: .maskAlternate)
        case .ctrlShiftJToggle:
            keyInjector.postKeyTap(keyCode: 38, flags: [.maskControl, .maskShift])
        case .none:
            break
        }
    }
}
