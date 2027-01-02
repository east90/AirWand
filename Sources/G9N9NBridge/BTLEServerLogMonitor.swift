import Foundation

/// Monitors macOS `com.apple.bluetooth` debug logs to recover G9N9N Report ID #1
/// button events (supporting both 8-byte fw 26.2, 2-byte fw 26.7, and other 1..8-byte
/// report layouts) across one or more simultaneously connected ATVV remotes when
/// BTLEServer refuses to create an IOHIDDevice on an unencrypted link.
public final class BTLEServerLogMonitor: @unchecked Sendable {
    private var targetUUIDs: Set<String>
    private let onButtonEvent: @Sendable (G9N9NButton, Bool, String?) -> Void
    private let onRedactedWarning: @Sendable () -> Void

    private let queue = DispatchQueue(label: "com.local.g9n9n-bridge.log-monitor")
    private var process: Process?
    private var stdoutPipe: Pipe?
    private var buffer = Data()
    private var isStarted = false

    // Attribution window (±150 ms) to pair bluetoothd indication with BTLEServer report #1
    private struct PendingIndication {
        let timestamp: TimeInterval
        let deviceUUID: String
    }
    private struct PendingReport {
        let timestamp: TimeInterval
        let buttonByte: UInt8
    }

    private var recentIndications: [PendingIndication] = []
    private var pendingReports: [PendingReport] = []
    private var activeButtonByDevice: [String: G9N9NButton] = [:]
    private var warnedRedacted = false

    private let attributionWindow: TimeInterval = 0.150

    public init(
        targetUUIDs: [String] = [],
        onButtonEvent: @escaping @Sendable (G9N9NButton, Bool, String?) -> Void,
        onRedactedWarning: @escaping @Sendable () -> Void
    ) {
        self.targetUUIDs = Set(
            targetUUIDs
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() }
                .filter { !$0.isEmpty }
        )
        self.onButtonEvent = onButtonEvent
        self.onRedactedWarning = onRedactedWarning
    }

    public func start() throws {
        try queue.sync {
            isStarted = true
            try restartStreamLocked()
        }
    }

    public func updateTargetUUIDs(_ newUUIDs: [String]) {
        let normalized = Set(
            newUUIDs
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() }
                .filter { !$0.isEmpty }
        )
        queue.async { [weak self] in
            guard let self else { return }
            let changed = (self.targetUUIDs != normalized)
            guard changed || (self.isStarted && !normalized.isEmpty && self.process == nil) else { return }

            // Release any held buttons on remotes that disconnected
            for removedUUID in self.targetUUIDs.subtracting(normalized) {
                if let held = self.activeButtonByDevice.removeValue(forKey: removedUUID) {
                    self.onButtonEvent(held, false, removedUUID)
                }
            }

            self.targetUUIDs = normalized
            self.recentIndications.removeAll()
            self.pendingReports.removeAll()

            if normalized.isEmpty {
                print("[LogMonitor] No connected remotes; pausing log stream until a remote connects.")
                self.stopLocked()
                return
            }

            print("[LogMonitor] Monitoring \(normalized.count) remote UUID(s): \(normalized.sorted().joined(separator: ", "))")
            if self.isStarted {
                do {
                    try self.restartStreamLocked()
                } catch {
                    fputs("[LogMonitor] Failed to restart log stream: \(error.localizedDescription)\n", stderr)
                }
            }
        }
    }

    private func restartStreamLocked() throws {
        stopLocked()

        let sortedUUIDs = targetUUIDs.sorted()
        guard !sortedUUIDs.isEmpty else {
            print("[LogMonitor] Waiting for BLE auto-discovery to connect a remote...")
            return
        }

        let uuidClauses = sortedUUIDs
            .map { "eventMessage CONTAINS \"\($0)\"" }
            .joined(separator: " OR ")
        let predicate = "subsystem == \"com.apple.bluetooth\" AND (process == \"BTLEServer\" OR (process == \"bluetoothd\" AND eventMessage CONTAINS \"com.apple.BTLEServer\" AND (\(uuidClauses))))"

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/log")
        proc.arguments = [
            "stream",
            "--level", "debug",
            "--style", "ndjson",
            "--predicate", predicate
        ]

        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = FileHandle.nullDevice

        pipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            guard !chunk.isEmpty, let monitor = self else { return }
            monitor.queue.async {
                monitor.consumeChunk(chunk)
            }
        }

        proc.terminationHandler = { [weak self] terminated in
            if terminated.terminationStatus != 0 && terminated.terminationReason != .uncaughtSignal {
                fputs("[LogMonitor] /usr/bin/log stream exited with status \(terminated.terminationStatus)\n", stderr)
            }
            guard let monitor = self else { return }
            monitor.queue.async {
                if monitor.process === terminated {
                    monitor.stdoutPipe?.fileHandleForReading.readabilityHandler = nil
                    monitor.process = nil
                    monitor.stdoutPipe = nil
                }
            }
        }

        try proc.run()
        self.process = proc
        self.stdoutPipe = pipe
    }

    public func stop() {
        queue.sync {
            isStarted = false
            stopLocked()
        }
    }

    private func stopLocked() {
        stdoutPipe?.fileHandleForReading.readabilityHandler = nil
        if let proc = process, proc.isRunning {
            proc.terminate()
        }
        process = nil
        stdoutPipe = nil
        buffer.removeAll(keepingCapacity: false)
    }

    private func consumeChunk(_ chunk: Data) {
        buffer.append(chunk)
        let newline: UInt8 = 0x0A
        while let range = buffer.firstRange(of: Data([newline])) {
            let lineData = buffer.subdata(in: 0..<range.lowerBound)
            buffer.removeSubrange(0..<range.upperBound)
            if !lineData.isEmpty {
                processNDJSONLine(lineData)
            }
        }
    }

    private struct LogEntry: Decodable {
        let eventMessage: String?
        let processImagePath: String?
        let machTimestamp: UInt64?
    }

    private func processNDJSONLine(_ lineData: Data) {
        // Ignore non-JSON header lines (e.g., "Filtering the log data...")
        guard lineData.first == UInt8(ascii: "{") else { return }
        guard let entry = try? JSONDecoder().decode(LogEntry.self, from: lineData),
              let message = entry.eventMessage,
              let procPath = entry.processImagePath else {
            return
        }

        let now = ProcessInfo.processInfo.systemUptime
        pruneExpired(now: now)

        if procPath.hasSuffix("/bluetoothd") {
            guard message.contains("Dispatching GATT indication for device"),
                  message.contains("com.apple.BTLEServer") else {
                return
            }
            let upper = message.uppercased()
            if let matchedUUID = targetUUIDs.first(where: { upper.contains($0) }) {
                recentIndications.append(PendingIndication(timestamp: now, deviceUUID: matchedUUID))
                flushMatchingReports(now: now)
            }
            return
        }

        if procPath.hasSuffix("/BTLEServer") {
            guard message.contains("Updated input report for ID #1:") else { return }

            if message.contains("<private>") {
                if !warnedRedacted {
                    warnedRedacted = true
                    onRedactedWarning()
                }
                return
            }

            guard let buttonByte = parseReport1ButtonByte(from: message) else { return }
            pendingReports.append(PendingReport(timestamp: now, buttonByte: buttonByte))
            flushMatchingReports(now: now)
        }
    }

    private func pruneExpired(now: TimeInterval) {
        recentIndications.removeAll { now - $0.timestamp > attributionWindow }
        pendingReports.removeAll { now - $0.timestamp > attributionWindow }
    }

    private func flushMatchingReports(now: TimeInterval) {
        while !pendingReports.isEmpty && !recentIndications.isEmpty {
            let report = pendingReports[0]
            if let matchIdx = recentIndications.firstIndex(where: { abs($0.timestamp - report.timestamp) <= attributionWindow }) {
                pendingReports.removeFirst()
                let indication = recentIndications.remove(at: matchIdx)
                handleAttributedReport(buttonByte: report.buttonByte, deviceUUID: indication.deviceUUID)
            } else {
                break
            }
        }
    }

    /// Parses Report ID #1 payload from BTLEServer debug log:
    /// - Firmware 26.2: `Updated input report for ID #1: {length = 8, bytes = 0x0300000000000000}`
    /// - Firmware 26.7: `Updated input report for ID #1: {length = 2, bytes = 0x0300}`
    /// Accepts any 1..8 byte Report ID #1 payload attributed to a connected ATVV remote.
    private func parseReport1ButtonByte(from message: String) -> UInt8? {
        guard let lenRange = message.range(of: "length = "),
              let bytesRange = message.range(of: "bytes = 0x") else {
            return nil
        }
        let lenDigits = message[lenRange.upperBound...].prefix(while: { $0.isNumber })
        guard let payloadLen = Int(lenDigits), (1...8).contains(payloadLen) else {
            return nil
        }
        let remaining = message[bytesRange.upperBound...]
        guard remaining.count >= 2 else { return nil }
        let firstByteHex = String(remaining.prefix(2))
        return UInt8(firstByteHex, radix: 16)
    }

    private func handleAttributedReport(buttonByte: UInt8, deviceUUID: String) {
        if buttonByte == 0x00 {
            if let current = activeButtonByDevice.removeValue(forKey: deviceUUID) {
                onButtonEvent(current, false, deviceUUID)
            }
            return
        }

        if let button = G9N9NButton(rawValue: buttonByte) {
            if let previous = activeButtonByDevice[deviceUUID], previous != button {
                onButtonEvent(previous, false, deviceUUID)
            }
            if activeButtonByDevice[deviceUUID] != button {
                activeButtonByDevice[deviceUUID] = button
                onButtonEvent(button, true, deviceUUID)
            }
        } else {
            fputs("[LogMonitor] Unknown G9N9N button byte: 0x\(String(format: "%02x", buttonByte))\n", stderr)
        }
    }
}
