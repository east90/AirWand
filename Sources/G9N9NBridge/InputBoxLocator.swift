import Foundation
import AppKit
import ApplicationServices
import CoreGraphics

/// Uses macOS Accessibility (`AXUIElement`) to detect whether the cursor is already
/// inside an editable text field, and if not, locates the primary text input box in
/// the frontmost window (including Electron / Chromium / Antigravity / Chrome / Gemini)
/// and moves focus into it.
public final class InputBoxLocator: Sendable {
    public struct LocateResult: Sendable {
        public let success: Bool
        public let alreadyFocused: Bool
        public let description: String
    }

    public init() {}

    /// Ensures an editable text input box in the frontmost window has keyboard focus.
    public func ensureTextInputFocused() -> LocateResult {
        guard AXIsProcessTrusted() else {
            return LocateResult(success: false, alreadyFocused: false, description: "未开启辅助功能权限")
        }

        guard let frontApp = NSWorkspace.shared.frontmostApplication else {
            return LocateResult(success: false, alreadyFocused: false, description: "未找到前台应用")
        }

        // Never run synchronous AXUIElement IPC against our own process (prevents self-deadlock).
        if frontApp.processIdentifier == ProcessInfo.processInfo.processIdentifier {
            DispatchQueue.main.async {
                if let win = NSApp.keyWindow ?? NSApp.mainWindow {
                    if let current = win.firstResponder, current is NSTextView {
                        return
                    }
                    if let textView = Self.findFirstTextView(in: win.contentView) {
                        win.makeFirstResponder(textView)
                    }
                }
            }
            return LocateResult(success: true, alreadyFocused: true, description: "已聚焦 AirWand 测试输入框")
        }

        let appElement = AXUIElementCreateApplication(frontApp.processIdentifier)
        AXUIElementSetMessagingTimeout(appElement, 0.25)

        // Enable Chromium / Electron accessibility tree (Antigravity, VS Code, Chrome, Gemini, etc.)
        AXUIElementSetAttributeValue(appElement, "AXManualAccessibility" as CFString, kCFBooleanTrue)
        AXUIElementSetAttributeValue(appElement, "AXEnhancedUserInterface" as CFString, kCFBooleanTrue)

        let systemWide = AXUIElementCreateSystemWide()
        AXUIElementSetMessagingTimeout(systemWide, 0.25)

        if let focused = copyElementAttribute(systemWide, attribute: kAXFocusedUIElementAttribute),
           isEditableTextElement(focused) {
            let role = copyStringAttribute(focused, attribute: kAXRoleAttribute) ?? "TextInput"
            return LocateResult(success: true, alreadyFocused: true, description: "已在输入框内 (\(role))")
        }

        let window: AXUIElement? = copyElementAttribute(appElement, attribute: kAXFocusedWindowAttribute)
            ?? copyElementAttribute(appElement, attribute: kAXMainWindowAttribute)

        guard let targetWindow = window else {
            return LocateResult(success: false, alreadyFocused: false, description: "前台应用无活动窗口")
        }

        var best = findBestTextInput(in: targetWindow)
        // Electron/Chromium may take ~60ms to populate its AX tree right after AXManualAccessibility is enabled
        if best == nil {
            usleep(65_000)
            best = findBestTextInput(in: targetWindow)
        }

        guard let target = best else {
            Self.writeDebugLog("app=\(frontApp.localizedName ?? "?") result=NO_CANDIDATE")
            return LocateResult(success: false, alreadyFocused: false, description: "当前窗口未检测到输入框")
        }

        Self.writeDebugLog("app=\(frontApp.localizedName ?? "?") best role=\(target.role) score=\(Int(target.score)) frame=\(String(describing: target.frame))")

        // 1. Try setting AXFocused = true
        let setErr = AXUIElementSetAttributeValue(target.element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        if setErr == .success {
            usleep(30_000)
            if let nowFocused = copyElementAttribute(systemWide, attribute: kAXFocusedUIElementAttribute),
               isEditableTextElement(nowFocused) {
                return LocateResult(success: true, alreadyFocused: false, description: "已自动定位输入框 (\(target.role))")
            }
        }

        // 2. Reliable fallback for Electron / Web contenteditable composers (Lexical / ProseMirror / Monaco):
        // click near the center of the located input box and restore cursor position.
        if let frame = target.frame, frame.width >= 20, frame.height >= 12 {
            let clickPoint = CGPoint(x: frame.midX, y: frame.midY)
            clickAndRestoreCursor(at: clickPoint)
            usleep(55_000)
            return LocateResult(success: true, alreadyFocused: false, description: "已点击定位输入框 (\(target.role))")
        }

        return LocateResult(success: false, alreadyFocused: false, description: "找到输入框但无法聚焦")
    }

    private struct Candidate {
        let element: AXUIElement
        let role: String
        let frame: CGRect?
        let score: Double
    }

    private static let skippedContainerRoles: Set<String> = [
        "AXMenuBar", "AXMenu", "AXMenuItem", "AXToolbar",
        "AXOutline", "AXTable", "AXColumn", "AXRow",
        "AXImage", "AXStaticText", "AXButton", "AXCheckBox",
        "AXRadioButton", "AXScrollBar", "AXSlider", "AXPopUpButton"
    ]

    private func findBestTextInput(in root: AXUIElement) -> Candidate? {
        var queue: [(AXUIElement, Int)] = [(root, 0)]
        var head = 0
        var visited = 0
        let maxNodes = 2500
        let maxDepth = 30
        var candidates: [Candidate] = []

        while head < queue.count && visited < maxNodes {
            let (el, depth) = queue[head]
            head += 1
            visited += 1

            let role = copyStringAttribute(el, attribute: kAXRoleAttribute) ?? ""

            if isEditableTextElement(el, cachedRole: role) {
                let frame = copyFrame(el)
                if let f = frame, (f.width < 24 || f.height < 12) {
                    // Skip hidden or tiny elements
                } else {
                    var score: Double = 0
                    if role == kAXTextAreaRole { score += 140 }
                    else if role == kAXTextFieldRole { score += 90 }
                    else if role == kAXComboBoxRole { score += 70 }
                    else { score += 110 } // contenteditable AXGroup / AXWebArea

                    // Strongly prefer wider & lower-half boxes (chat/AI composers) over top search bars
                    if let f = frame {
                        score += min(140, Double(f.width) * 0.15)
                        score += Double(f.minY) * 0.18
                        if f.height >= 36 { score += 45 }
                    }
                    candidates.append(Candidate(element: el, role: role.isEmpty ? "TextInput" : role, frame: frame, score: score))
                }
                continue
            }

            if Self.skippedContainerRoles.contains(role) {
                continue
            }

            if depth < maxDepth {
                if let children = copyChildren(el) {
                    for child in children {
                        queue.append((child, depth + 1))
                    }
                }
            }
        }

        return candidates.max(by: { $0.score < $1.score })
    }

    private func isEditableTextElement(_ el: AXUIElement, cachedRole: String? = nil) -> Bool {
        let role = cachedRole ?? copyStringAttribute(el, attribute: kAXRoleAttribute) ?? ""
        if role.isEmpty { return false }

        // Check enabled
        var enabledVal: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, kAXEnabledAttribute as CFString, &enabledVal) == .success,
           let enabled = enabledVal as? Bool, !enabled {
            return false
        }

        let subrole = copyStringAttribute(el, attribute: kAXSubroleAttribute)
        if subrole == "AXSecureTextField" {
            return false // Never auto-focus password fields
        }

        // Check explicit AXEditable attribute first (Chromium/Electron contenteditable exposes AXEditable=true
        // even when AXValue is NOT settable via AXUIElementIsAttributeSettable!)
        var editableVal: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, "AXEditable" as CFString, &editableVal) == .success,
           let editable = editableVal as? Bool {
            if editable {
                return true
            }
            // Explicitly non-editable (e.g. read-only text area)
            if role == kAXTextAreaRole || role == kAXTextFieldRole {
                return false
            }
        }

        if role == kAXTextFieldRole || role == kAXTextAreaRole || role == kAXComboBoxRole {
            // In Chromium/Electron, contenteditable AXTextArea often reports AXValue as not settable,
            // yet IS editable by typing/clicking. Accept unless explicitly disabled or non-editable above.
            return true
        }

        if let roleDesc = copyStringAttribute(el, attribute: kAXRoleDescriptionAttribute)?.lowercased() {
            if roleDesc.contains("text entry") || roleDesc.contains("文本输入") {
                return true
            }
        }

        return false
    }

    private static func writeDebugLog(_ line: String) {
        let msg = "[\(Date())] \(line)\n"
        if let data = msg.data(using: .utf8) {
            let url = URL(fileURLWithPath: "/tmp/airwand_locator.log")
            if let fh = try? FileHandle(forWritingTo: url) {
                _ = try? fh.seekToEnd()
                try? fh.write(contentsOf: data)
                try? fh.close()
            } else {
                try? data.write(to: url)
            }
        }
    }

    private func copyElementAttribute(_ el: AXUIElement, attribute: String) -> AXUIElement? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attribute as CFString, &value) == .success,
              let v = value, CFGetTypeID(v) == AXUIElementGetTypeID() else {
            return nil
        }
        return (v as! AXUIElement)
    }

    private func copyStringAttribute(_ el: AXUIElement, attribute: String) -> String? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attribute as CFString, &value) == .success else {
            return nil
        }
        return value as? String
    }

    private func copyChildren(_ el: AXUIElement) -> [AXUIElement]? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &value) == .success,
              let array = value as? [AXUIElement] else {
            return nil
        }
        return array
    }

    private func copyFrame(_ el: AXUIElement) -> CGRect? {
        var posVal: CFTypeRef?
        var sizeVal: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXPositionAttribute as CFString, &posVal) == .success,
              AXUIElementCopyAttributeValue(el, kAXSizeAttribute as CFString, &sizeVal) == .success,
              let pv = posVal, let sv = sizeVal,
              CFGetTypeID(pv) == AXValueGetTypeID(), CFGetTypeID(sv) == AXValueGetTypeID() else {
            return nil
        }
        var pt = CGPoint.zero
        var sz = CGSize.zero
        AXValueGetValue(pv as! AXValue, .cgPoint, &pt)
        AXValueGetValue(sv as! AXValue, .cgSize, &sz)
        return CGRect(origin: pt, size: sz)
    }

    private func clickAndRestoreCursor(at point: CGPoint) {
        let originalPos = CGEvent(source: nil)?.location
        if let down = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: point, mouseButton: .left),
           let up = CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: point, mouseButton: .left) {
            down.post(tap: .cghidEventTap)
            usleep(15_000)
            up.post(tap: .cghidEventTap)
        }
        if let orig = originalPos {
            usleep(15_000)
            CGWarpMouseCursorPosition(orig)
        }
    }

    @MainActor
    private static func findFirstTextView(in view: NSView?) -> NSTextView? {
        guard let view else { return nil }
        if let tv = view as? NSTextView, tv.isEditable {
            return tv
        }
        for sub in view.subviews {
            if let found = findFirstTextView(in: sub) {
                return found
            }
        }
        return nil
    }
}
