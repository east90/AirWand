import Foundation
import ServiceManagement

/// Manages macOS Launch at Login for AirWand.app.
/// Prefers Apple's native `SMAppService.mainApp` (macOS 13+), with a clean user-level
/// LaunchAgent fallback (`~/Library/LaunchAgents/com.g9n9n.airwand.plist`) if needed.
public enum LaunchAtLoginManager {
    private static let agentLabel = "com.g9n9n.airwand"

    private static var launchAgentURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents/\(agentLabel).plist")
    }

    public static var isEnabled: Bool {
        if SMAppService.mainApp.status == .enabled {
            return true
        }
        return FileManager.default.fileExists(atPath: launchAgentURL.path)
    }

    @discardableResult
    public static func setEnabled(_ enabled: Bool) -> Bool {
        if enabled {
            do {
                try SMAppService.mainApp.register()
                try? FileManager.default.removeItem(at: launchAgentURL)
                return true
            } catch {
                fputs("[LaunchAtLogin] SMAppService.register failed (\(error.localizedDescription)); falling back to LaunchAgent.\n", stderr)
                return writeLaunchAgent()
            }
        } else {
            var ok = true
            if SMAppService.mainApp.status == .enabled || SMAppService.mainApp.status == .requiresApproval {
                do {
                    try SMAppService.mainApp.unregister()
                } catch {
                    fputs("[LaunchAtLogin] SMAppService.unregister failed: \(error.localizedDescription)\n", stderr)
                    ok = false
                }
            }
            if FileManager.default.fileExists(atPath: launchAgentURL.path) {
                try? FileManager.default.removeItem(at: launchAgentURL)
            }
            return ok
        }
    }

    private static func writeLaunchAgent() -> Bool {
        let appPath = Bundle.main.bundlePath
        let plist: [String: Any] = [
            "Label": agentLabel,
            "ProgramArguments": ["/usr/bin/open", "-a", appPath],
            "RunAtLoad": true,
            "KeepAlive": false
        ]
        do {
            let dir = launchAgentURL.deletingLastPathComponent()
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            try data.write(to: launchAgentURL, options: .atomic)
            return true
        } catch {
            fputs("[LaunchAtLogin] Failed to write LaunchAgent plist: \(error.localizedDescription)\n", stderr)
            return false
        }
    }
}
