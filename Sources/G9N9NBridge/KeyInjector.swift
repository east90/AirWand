import Foundation
import AppKit
import CoreGraphics
import ApplicationServices

/// Injects macOS keyboard, modifier-only (Fn / Right Option / Right Command),
/// and media key events via CGEvent / NSEvent.
public final class KeyInjector: Sendable {
    private let switcherQueue = DispatchQueue(label: "com.local.airwand.appswitcher")
    private let switcherState = AppSwitcherState()

    public init() {}

    public var isAppSwitcherActive: Bool {
        switcherState.isActive
    }

    public func isAccessibilityTrusted() -> Bool {
        AXIsProcessTrusted()
    }

    public func checkAccessibility(prompt: Bool = true) -> Bool {
        let key = "AXTrustedCheckOptionPrompt" as CFString
        let options = [key: prompt] as CFDictionary
        return AXIsProcessTrustedWithOptions(options)
    }

    public func handle(action: BridgeConfig.ButtonAction, pressed: Bool) {
        switch action.type.lowercased() {
        case "key":
            guard let keyName = action.key, let keyCode = Self.virtualKeyCode(for: keyName) else { return }
            let mods = action.modifiers ?? []
            if !mods.isEmpty {
                guard pressed else { return }
                postModifierCombo(keyCode: keyCode, modifiers: mods)
            } else {
                postKey(keyCode: keyCode, flags: [], keyDown: pressed)
            }

        case "media":
            guard let mediaName = action.action, let nxKey = Self.mediaKeyCode(for: mediaName) else { return }
            postMediaKey(nxKey: nxKey, keyDown: pressed)

        case "app":
            guard pressed, let appPath = action.target, !appPath.isEmpty else { return }
            launchOrActivateApp(at: appPath)

        case "url":
            guard pressed, let urlStr = action.target, let url = URL(string: urlStr) else { return }
            DispatchQueue.main.async {
                NSWorkspace.shared.open(url)
            }

        case "app_switcher":
            guard pressed else { return }
            appSwitcherStep(backward: false)

        case "none", "voice":
            break

        default:
            break
        }
    }

    /// Interactive macOS Cmd+Tab switcher:
    /// Holds Command down so repeated presses (or Left/Right arrows) cycle through all open apps;
    /// OK confirms immediately, Back cancels, or 1.5s idle auto-confirms.
    public func appSwitcherStep(backward: Bool) {
        switcherQueue.async { [weak self] in
            guard let self else { return }
            if !self.switcherState.isActive {
                self.switcherState.isActive = true
                // Hold Command down
                self.postModifierFlags(keyCode: 55, flag: .maskCommand, pressed: true)
                usleep(15_000)
            }
            let flags: CGEventFlags = backward ? [.maskCommand, .maskShift] : [.maskCommand]
            self.postKey(keyCode: 48, flags: flags, keyDown: true)
            usleep(20_000)
            self.postKey(keyCode: 48, flags: flags, keyDown: false)

            self.scheduleSwitcherAutoCommit()
        }
    }

    public func appSwitcherConfirm() {
        switcherQueue.async { [weak self] in
            guard let self, self.switcherState.isActive else { return }
            self.switcherState.cancelTimer()
            self.switcherState.isActive = false
            self.postModifierFlags(keyCode: 55, flag: [], pressed: false)
        }
    }

    public func appSwitcherCancel() {
        switcherQueue.async { [weak self] in
            guard let self, self.switcherState.isActive else { return }
            self.switcherState.cancelTimer()
            self.switcherState.isActive = false
            self.postKey(keyCode: 53, flags: .maskCommand, keyDown: true)
            usleep(20_000)
            self.postKey(keyCode: 53, flags: .maskCommand, keyDown: false)
            usleep(15_000)
            self.postModifierFlags(keyCode: 55, flag: [], pressed: false)
        }
    }

    private func scheduleSwitcherAutoCommit() {
        switcherState.cancelTimer()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.switcherState.isActive else { return }
            self.switcherState.isActive = false
            self.postModifierFlags(keyCode: 55, flag: [], pressed: false)
        }
        switcherState.timer = work
        switcherQueue.asyncAfter(deadline: .now() + 1.5, execute: work)
    }

    private func launchOrActivateApp(at path: String) {
        DispatchQueue.main.async {
            let appURL = URL(fileURLWithPath: path)
            guard FileManager.default.fileExists(atPath: path) else {
                fputs("[AppLaunch] App not found at \(path)\n", stderr)
                return
            }
            let cfg = NSWorkspace.OpenConfiguration()
            cfg.activates = true
            NSWorkspace.shared.openApplication(at: appURL, configuration: cfg) { _, error in
                if let error {
                    fputs("[AppLaunch] Failed to open \(path): \(error.localizedDescription)\n", stderr)
                }
            }
        }
    }

    /// Sends a modifier-only key press or release (e.g. Fn=63, RightOption=61, RightCommand=54)
    /// via `flagsChanged` on `.cghidEventTap` so DoubaoIme / macOS Dictation detect hold-to-talk.
    public func postModifierFlags(keyCode: CGKeyCode, flag: CGEventFlags, pressed: Bool) {
        guard let source = CGEventSource(stateID: .hidSystemState),
              let event = CGEvent(keyboardEventSource: source, virtualKey: keyCode, keyDown: pressed) else {
            return
        }
        event.type = .flagsChanged
        event.flags = pressed ? flag : []
        event.post(tap: .cghidEventTap)
    }

    /// Sends a full modifier+key shortcut (e.g. Cmd+Tab, Cmd+`, Ctrl+Up) with explicit modifier flagsChanged
    /// so macOS system shortcuts (App Switcher, Window Cycle, Mission Control) trigger reliably.
    public func postModifierCombo(keyCode: CGKeyCode, modifiers: [String]) {
        let flags = Self.eventFlags(for: modifiers)
        let modKeyCodes = Self.modifierKeyCodes(for: modifiers)

        for (mk, mf) in modKeyCodes {
            postModifierFlags(keyCode: mk, flag: mf, pressed: true)
        }
        usleep(12_000)
        postKey(keyCode: keyCode, flags: flags, keyDown: true)
        usleep(25_000)
        postKey(keyCode: keyCode, flags: flags, keyDown: false)
        usleep(12_000)
        for (mk, _) in modKeyCodes.reversed() {
            postModifierFlags(keyCode: mk, flag: [], pressed: false)
        }
    }

    /// Sends a quick key tap (down + up) with optional modifiers.
    public func postKeyTap(keyCode: CGKeyCode, flags: CGEventFlags) {
        postKey(keyCode: keyCode, flags: flags, keyDown: true)
        usleep(25_000)
        postKey(keyCode: keyCode, flags: flags, keyDown: false)
    }

    public func postKey(keyCode: CGKeyCode, flags: CGEventFlags, keyDown: Bool) {
        guard let source = CGEventSource(stateID: .hidSystemState),
              let event = CGEvent(keyboardEventSource: source, virtualKey: keyCode, keyDown: keyDown) else {
            return
        }
        if !flags.isEmpty {
            event.flags = flags
        }
        event.post(tap: .cghidEventTap)
    }

    private func postMediaKey(nxKey: Int32, keyDown: Bool) {
        let flags = NSEvent.ModifierFlags(rawValue: keyDown ? 0x0A00 : 0x0B00)
        let data1 = Int((nxKey << 16) | (keyDown ? 0x0A00 : 0x0B00))
        guard let event = NSEvent.otherEvent(
            with: .systemDefined,
            location: .zero,
            modifierFlags: flags,
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            subtype: 8,
            data1: data1,
            data2: -1
        ), let cgEvent = event.cgEvent else {
            return
        }
        cgEvent.post(tap: .cghidEventTap)
    }

    private static func eventFlags(for modifiers: [String]) -> CGEventFlags {
        var flags: CGEventFlags = []
        for mod in modifiers {
            switch mod.lowercased() {
            case "cmd", "command": flags.insert(.maskCommand)
            case "shift":          flags.insert(.maskShift)
            case "opt", "option", "alt": flags.insert(.maskAlternate)
            case "ctrl", "control": flags.insert(.maskControl)
            default: break
            }
        }
        return flags
    }

    private static func modifierKeyCodes(for modifiers: [String]) -> [(CGKeyCode, CGEventFlags)] {
        var result: [(CGKeyCode, CGEventFlags)] = []
        for mod in modifiers {
            switch mod.lowercased() {
            case "cmd", "command": result.append((55, .maskCommand))
            case "shift":          result.append((56, .maskShift))
            case "opt", "option", "alt": result.append((58, .maskAlternate))
            case "ctrl", "control": result.append((59, .maskControl))
            default: break
            }
        }
        return result
    }

    private static func mediaKeyCode(for name: String) -> Int32? {
        switch name.lowercased() {
        case "volume_up":   return 0
        case "volume_down": return 1
        case "mute":        return 7
        case "play_pause":  return 16
        case "next":        return 17
        case "previous":    return 18
        default:            return nil
        }
    }

    public static func virtualKeyCode(for name: String) -> CGKeyCode? {
        switch name.lowercased() {
        case "return", "enter": return 36
        case "tab":             return 48
        case "space":           return 49
        case "grave", "backtick": return 50
        case "delete", "backspace": return 51
        case "escape", "esc":   return 53
        case "left":            return 123
        case "right":           return 124
        case "down":            return 125
        case "up":              return 126
        case "page_up":         return 116
        case "page_down":       return 121
        case "home":            return 115
        case "end":             return 119
        case "f3":              return 99
        case "a": return 0;  case "s": return 1;  case "d": return 2;  case "f": return 3
        case "h": return 4;  case "g": return 5;  case "z": return 6;  case "x": return 7
        case "c": return 8;  case "v": return 9;  case "b": return 11; case "q": return 12
        case "w": return 13; case "e": return 14; case "r": return 15; case "y": return 16
        case "t": return 17; case "o": return 31; case "u": return 32; case "i": return 34
        case "p": return 35; case "l": return 37; case "j": return 38; case "k": return 40
        case "n": return 45; case "m": return 46
        default: return nil
        }
    }
}

private final class AppSwitcherState: @unchecked Sendable {
    private let lock = NSLock()
    private var _isActive = false
    var timer: DispatchWorkItem?

    var isActive: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _isActive }
        set { lock.lock(); defer { lock.unlock() }; _isActive = newValue }
    }

    func cancelTimer() {
        timer?.cancel()
        timer = nil
    }
}
