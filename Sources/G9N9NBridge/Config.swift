import Foundation

public enum VoiceTriggerPreset: String, CaseIterable, Codable, Identifiable, Sendable {
    case fnHold            = "fn_hold"
    case rightOptionHold   = "right_option_hold"
    case rightCommandHold  = "right_cmd_hold"
    case optionSpaceToggle = "option_space_toggle"
    case ctrlShiftJToggle  = "ctrl_shift_j_toggle"
    case none              = "none"

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .fnHold:            return "长按 Fn 键（豆包输入法默认）"
        case .rightOptionHold:   return "长按右 Option (⌥) 键"
        case .rightCommandHold:  return "长按右 Command (⌘) 键"
        case .optionSpaceToggle: return "点按 ⌥ + Space 切换"
        case .ctrlShiftJToggle:  return "点按 ⌃ + ⇧ + J 切换"
        case .none:              return "仅输出音频到 BlackHole（不发快捷键）"
        }
    }
}

public struct BridgeConfig: Codable, Sendable {
    public struct DeviceConfig: Codable, Sendable {
        public var peripheralUUID: String
        public var name: String
    }

    public struct VoiceConfig: Codable, Sendable {
        public var enabled: Bool
        public var outputDeviceName: String
        public var gain: Float
        public var saveLastWav: Bool
        public var autoFocusInputBox: Bool?
        public var autoSwitchMic: Bool?
        public var tapToTalk: Bool?
        public var triggerPreset: String?

        public var resolvedAutoFocus: Bool { autoFocusInputBox ?? true }
        public var resolvedAutoSwitchMic: Bool { autoSwitchMic ?? true }
        public var resolvedTapToTalk: Bool { tapToTalk ?? false }
        public var resolvedTriggerPreset: VoiceTriggerPreset {
            VoiceTriggerPreset(rawValue: triggerPreset ?? "") ?? .fnHold
        }
    }

    public struct ButtonAction: Codable, Sendable, Equatable {
        /// "key", "media", "app", "url", "voice", "none"
        public var type: String
        public var key: String?
        public var modifiers: [String]?
        public var action: String?
        public var target: String?
    }

    public var device: DeviceConfig
    public var voice: VoiceConfig
    public var buttons: [String: ButtonAction]

    public static var userConfigURL: URL {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
        return appSupport.appendingPathComponent("G9N9NBridge", isDirectory: true).appendingPathComponent("keymap.json")
    }

    public static func defaultConfig() -> BridgeConfig {
        BridgeConfig(
            device: DeviceConfig(
                peripheralUUID: "",
                name: "Chromecast Remote"
            ),
            voice: VoiceConfig(
                enabled: true,
                outputDeviceName: "BlackHole 2ch",
                gain: 1.2,
                saveLastWav: false,
                autoFocusInputBox: true,
                autoSwitchMic: true,
                triggerPreset: VoiceTriggerPreset.fnHold.rawValue
            ),
            buttons: [
                "up":          ButtonAction(type: "key", key: "up"),
                "down":        ButtonAction(type: "key", key: "down"),
                "left":        ButtonAction(type: "key", key: "left"),
                "right":       ButtonAction(type: "key", key: "right"),
                "ok":          ButtonAction(type: "key", key: "return"),
                "back":        ButtonAction(type: "key", key: "escape"),
                "home":        ButtonAction(type: "media", action: "play_pause"),
                "mute":        ButtonAction(type: "media", action: "mute"),
                "volume_up":   ButtonAction(type: "media", action: "volume_up"),
                "volume_down": ButtonAction(type: "media", action: "volume_down"),
                "youtube":     ButtonAction(type: "app", target: "/Applications/Gemini.app"),
                "netflix":     ButtonAction(type: "app", target: "/Applications/Muse.app"),
                "power":       ButtonAction(type: "none"),
                "input":       ButtonAction(type: "app_switcher"),
                "voice":       ButtonAction(type: "voice")
            ]
        )
    }

    public static func load(from path: String? = nil) throws -> BridgeConfig {
        if let path, FileManager.default.fileExists(atPath: path) {
            let data = try Data(contentsOf: URL(fileURLWithPath: path))
            return try JSONDecoder().decode(BridgeConfig.self, from: data)
        }
        let userURL = userConfigURL
        if FileManager.default.fileExists(atPath: userURL.path) {
            let data = try Data(contentsOf: userURL)
            return try JSONDecoder().decode(BridgeConfig.self, from: data)
        }
        let cfg = defaultConfig()
        try? cfg.save()
        return cfg
    }

    public func save(to url: URL = BridgeConfig.userConfigURL) throws {
        let dir = url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(self)
        try data.write(to: url, options: .atomic)
    }
}
