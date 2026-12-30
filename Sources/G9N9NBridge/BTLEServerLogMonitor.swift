import Foundation

/// Monitors macOS `com.apple.bluetooth` debug logs to recover G9N9N Report ID #1
/// button events when BTLEServer refuses to create an IOHIDDevice on an unencrypted link.
public final class BTLEServerLogMonitor: @unchecked Sendable {
    private let targetUUID: String
    private let onButtonEvent: @Sendable (G9N9NButton, Bool) -> Void
    private let onRedactedWarning: @Sendable () -> Void

    private let queue = DispatchQueue(label: "com.local.g9n9n-bridge.log-monitor")
    private var process: Process?
    private var stdoutPipe: Pipe?
    private var buffer = Data()

    // Attribution window (±150 ms) to pair bluetoothd indication with BTLEServer report #1
    private struct PendingIndication {
        let timestamp: TimeInterval
    }
    private struct PendingReport {
        let timestamp: TimeInterval
        let buttonByte: UInt8
    }

    private var recentIndications: [PendingIndication] = []
    private var pendingReports: [PendingReport] = []
    private var activeButton: G9N9NButton?
    private var warnedRedacted = false

    private let attributionWindow: TimeInterval = 0.150

    public init(
        targetUUID: String,
        onButtonEvent: @escaping @Sendable (G9N9NButton, Bool) -> Void,
        onRedactedWarning: @escaping @Sendable () -> Void
    ) {
        self.targetUUID = targetUUID.uppercased()
        self.onButtonEvent = onButtonEvent
        self.onRedactedWarning = onRedactedWarning
    }

    public func start() throws {
        stop()

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/log")
        let predicate = "subsystem == \"com.apple.bluetooth\" AND (process == \"BTLEServer\" OR (process == \"bluetoothd\" AND category == \"Server.GATT\" AND eventMessage CONTAINS \"\(targetUUID)\"))"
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
            self?.stdoutPipe?.fileHandleForReading.readabilityHandler = nil
        }

        try proc.run()
        self.process = proc
        self.stdoutPipe = pipe
    }

    public func stop() {
        stdoutPipe?.fileHandleForReading.readabilityHandler = nil
        if let proc = process, proc.isRunning {
            proc.terminate()
        }
        process = nil
        stdoutPipe = nil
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
            if message.contains("Dispatching indication for device") && message.uppercased().contains(targetUUID) {
                recentIndications.append(PendingIndication(timestamp: now))
                // Try matching any buffered BTLEServer report that arrived slightly earlier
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
                recentIndications.remove(at: matchIdx)
                handleAttributedReport(buttonByte: report.buttonByte)
            } else {
                break
            }
        }
    }

    /// Parses: `Updated input report for ID #1: {length = 8, bytes = 0x0300000000000000}`
    private func parseReport1ButtonByte(from message: String) -> UInt8? {
        guard message.contains("length = 8"),
              let range = message.range(of: "bytes = 0x") else {
            return nil
        }
        let hexStart = range.upperBound
        let remaining = message[hexStart...]
        guard remaining.count >= 2 else { return nil }
        let firstByteHex = String(remaining.prefix(2))
        return UInt8(firstByteHex, radix: 16)
    }

    private func handleAttributedReport(buttonByte: UInt8) {
        if buttonByte == 0x00 {
            if let current = activeButton {
                activeButton = nil
                onButtonEvent(current, false)
            }
            return
        }

        if let button = G9N9NButton(rawValue: buttonByte) {
            if let previous = activeButton, previous != button {
                onButtonEvent(previous, false)
            }
            if activeButton != button {
                activeButton = button
                onButtonEvent(button, true)
            }
        } else {
            fputs("[LogMonitor] Unknown G9N9N button byte: 0x\(String(format: "%02x", buttonByte))\n", stderr)
        }
    }
}
