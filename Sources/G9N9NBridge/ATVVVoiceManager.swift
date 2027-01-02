import Foundation
@preconcurrency import CoreBluetooth

/// Maintains CoreBluetooth connections to ALL connected G9N9N / Android TV Voice remotes
/// automatically (zero UUID configuration required) and handles the ATVV v1.0 voice protocol:
/// GET_CAPS, START_SEARCH, AUDIO_START, AUDIO_SYNC, MIC_OPEN, raw ADPCM streaming, MIC_EXTEND, and MIC_CLOSE.
public final class ATVVVoiceManager: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, @unchecked Sendable {
    private nonisolated(unsafe) static let atvvServiceUUID = CBUUID(string: "AB5E0001-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvTxUUID      = CBUUID(string: "AB5E0002-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvRxAudioUUID = CBUUID(string: "AB5E0003-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvCtlUUID     = CBUUID(string: "AB5E0004-5A21-4F05-BC7D-AF01F617B664")

    private final class RemoteSession {
        let peripheral: CBPeripheral
        var name: String
        var isConnected: Bool = false
        var txChar: CBCharacteristic?
        var rxAudioChar: CBCharacteristic?
        var ctlChar: CBCharacteristic?
        var atvvVersion: UInt16 = 0x0100
        var sampleRate: Double = 16000
        var selectedCodec: UInt8 = 0x02 // 0x01 = 8kHz, 0x02 = 16kHz
        var currentStreamId: UInt8 = 0

        init(peripheral: CBPeripheral, fallbackName: String) {
            self.peripheral = peripheral
            self.name = peripheral.name ?? fallbackName
        }
    }

    private let preferredName: String
    private let voiceConfig: BridgeConfig.VoiceConfig
    private let audioEngine: AudioOutputEngine
    private let decoder = IMAADPCMDecoder(highNibbleFirst: true)

    private var central: CBCentralManager!
    private var sessions: [UUID: RemoteSession] = [:]
    private var discoveryTimer: DispatchSourceTimer?
    private var isScanning = false

    private let queue = DispatchQueue(label: "com.local.g9n9n-bridge.ble")

    // Active voice stream state (whichever connected remote is currently speaking)
    private var activeVoicePeripheralID: UUID?
    private var activeSampleRate: Double = 16000
    private var audioConfiguredRate: Double = 0
    private var isVoiceActive = false
    private var packetCount = 0
    private var recordedSamples: [Int16] = []
    private var sessionStartTime: TimeInterval = 0
    private var tapToTalkMode: Bool = false
    private var tapSessionOpen: Bool = false
    private var extendTimer: DispatchSourceTimer?

    // Optional UI/Runtime callbacks
    public var onConnectionChanged: (@Sendable (Bool, String) -> Void)?
    public var onConnectedRemotesChanged: (@Sendable ([String]) -> Void)?
    public var onVoiceStateChanged: (@Sendable (Bool) -> Void)?
    public var onVoiceLevel: (@Sendable (Float) -> Void)?
    public var onVoiceRecorded: (@Sendable ([Int16], Double, TimeInterval, Int) -> Void)?
    public var alwaysKeepRecordingBuffer: Bool = false

    public init(deviceConfig: BridgeConfig.DeviceConfig, voiceConfig: BridgeConfig.VoiceConfig) {
        self.preferredName = deviceConfig.name.isEmpty ? "Chromecast Remote" : deviceConfig.name
        self.voiceConfig = voiceConfig
        self.tapToTalkMode = voiceConfig.resolvedTapToTalk
        self.audioEngine = AudioOutputEngine(
            targetDeviceName: voiceConfig.outputDeviceName,
            gain: voiceConfig.gain
        )
        super.init()
    }

    public func start() {
        central = CBCentralManager(
            delegate: self,
            queue: queue,
            options: [CBCentralManagerOptionShowPowerAlertKey: false]
        )
    }

    public func stop() {
        queue.sync {
            stopDiscoveryTimer()
            stopExtendTimer()
            if isScanning {
                central?.stopScan()
                isScanning = false
            }
            for session in sessions.values {
                central?.cancelPeripheralConnection(session.peripheral)
            }
            sessions.removeAll()
            audioEngine.stop()
        }
    }

    public func updateTapToTalk(_ enabled: Bool) {
        queue.async { [weak self] in
            guard let self, self.tapToTalkMode != enabled else { return }
            self.tapToTalkMode = enabled
            for session in self.sessions.values where session.isConnected && session.txChar != nil {
                self.sendGetCaps(to: session)
            }
        }
    }

    public func startTapVoiceIfNeeded(preferredUUID: String? = nil) {
        queue.async { [weak self] in
            guard let self else { return }
            guard let session = self.resolveVoiceSession(preferredUUID: preferredUUID) else { return }
            self.tapSessionOpen = true
            if !self.isVoiceActive {
                self.startVoiceSession(for: session)
                self.sendMicOpen(to: session)
            }
        }
    }

    public func stopTapVoice(preferredUUID: String? = nil) {
        queue.async { [weak self] in
            guard let self else { return }
            self.tapSessionOpen = false
            if self.isVoiceActive {
                if let session = self.resolveVoiceSession(preferredUUID: preferredUUID) {
                    self.sendMicClose(to: session)
                }
                self.finishVoiceSession(reason: "tap_stop")
            }
        }
    }

    public func handleVoiceButtonReleased(preferredUUID: String? = nil) {
        queue.async { [weak self] in
            guard let self, self.isVoiceActive else { return }
            let targetSession = self.resolveVoiceSession(preferredUUID: preferredUUID)
            let streamId = targetSession?.currentStreamId ?? 0
            let targetID = targetSession?.peripheral.identifier
            self.queue.asyncAfter(deadline: .now() + 0.15) { [weak self] in
                guard let self, self.isVoiceActive else { return }
                let currentSession = targetID.flatMap { self.sessions[$0] } ?? self.resolveVoiceSession(preferredUUID: nil)
                guard currentSession?.currentStreamId == streamId else { return }
                if let currentSession {
                    self.sendMicClose(to: currentSession)
                }
                self.finishVoiceSession(reason: "button_release")
            }
        }
    }

    private func resolveVoiceSession(preferredUUID: String?) -> RemoteSession? {
        if let preferredUUID, let uuid = UUID(uuidString: preferredUUID), let s = sessions[uuid], s.isConnected {
            return s
        }
        if let activeID = activeVoicePeripheralID, let s = sessions[activeID], s.isConnected {
            return s
        }
        return sessions.values.first(where: { $0.isConnected && $0.txChar != nil })
            ?? sessions.values.first(where: { $0.isConnected })
    }

    private func ensureAudioConfigured(sampleRate: Double) {
        guard voiceConfig.enabled, audioConfiguredRate != sampleRate else { return }
        do {
            try audioEngine.configure(sampleRate: sampleRate)
            audioConfiguredRate = sampleRate
        } catch {
            fputs("[Audio] Configure error: \(error.localizedDescription)\n", stderr)
        }
    }

    private func broadcastConnectionSummary() {
        let connectedSessions = sessions.values
            .filter { $0.isConnected }
            .sorted { $0.peripheral.identifier.uuidString < $1.peripheral.identifier.uuidString }
        let uuids = connectedSessions.map { $0.peripheral.identifier.uuidString }
        onConnectedRemotesChanged?(uuids)

        if connectedSessions.isEmpty {
            onConnectionChanged?(false, "等待遥控器连接（配对后自动接入）...")
        } else if connectedSessions.count == 1 {
            onConnectionChanged?(true, "已连接 \(connectedSessions[0].name)")
        } else {
            onConnectionChanged?(true, "已连接 \(connectedSessions.count) 台遥控器（支持热切换）")
        }
    }

    // MARK: - CBCentralManagerDelegate

    public func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn:
            print("[BLE] Bluetooth powered on. Auto-discovering ATVV remotes...")
            syncConnectedRemotes()
            startDiscoveryTimer()
        case .unauthorized:
            fputs("[BLE] Bluetooth permission denied. Grant access in System Settings -> Privacy & Security -> Bluetooth.\n", stderr)
            stopDiscoveryTimer()
            onConnectionChanged?(false, "蓝牙权限被拒绝")
        case .poweredOff:
            fputs("[BLE] Bluetooth is powered off.\n", stderr)
            stopDiscoveryTimer()
            sessions.removeAll()
            broadcastConnectionSummary()
            onConnectionChanged?(false, "蓝牙未开启")
        default:
            break
        }
    }

    private func startDiscoveryTimer() {
        guard discoveryTimer == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 2.5, repeating: 2.5)
        timer.setEventHandler { [weak self] in
            self?.syncConnectedRemotes()
        }
        discoveryTimer = timer
        timer.resume()
    }

    private func stopDiscoveryTimer() {
        discoveryTimer?.cancel()
        discoveryTimer = nil
    }

    /// Discovers and attaches to ALL ATVV remotes currently connected to macOS Bluetooth.
    /// Zero UUID or name configuration required; works seamlessly for any new or multiple remotes.
    private func syncConnectedRemotes() {
        guard central.state == .poweredOn else { return }

        let osConnected = central.retrieveConnectedPeripherals(withServices: [Self.atvvServiceUUID])
        for p in osConnected {
            if let existing = sessions[p.identifier] {
                if !existing.isConnected && p.state != .connecting {
                    existing.peripheral.delegate = self
                    central.connect(existing.peripheral, options: nil)
                }
            } else {
                let session = RemoteSession(peripheral: p, fallbackName: preferredName)
                sessions[p.identifier] = session
                p.delegate = self
                print("[BLE] Auto-discovered connected ATVV remote: \(session.name) (\(p.identifier.uuidString)), attaching...")
                central.connect(p, options: nil)
            }
        }

        let hasAnyConnected = sessions.values.contains(where: { $0.isConnected })
        if hasAnyConnected {
            if isScanning {
                central.stopScan()
                isScanning = false
            }
        } else if !isScanning {
            print("[BLE] No connected ATVV remotes yet; listening & scanning...")
            onConnectionChanged?(false, "等待遥控器连接（配对后自动接入）...")
            central.scanForPeripherals(withServices: nil, options: [CBCentralManagerScanOptionAllowDuplicatesKey: false])
            isScanning = true
        }
    }

    public func centralManager(
        _ central: CBCentralManager,
        didDiscover peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi RSSI: NSNumber
    ) {
        guard sessions[peripheral.identifier] == nil else { return }

        let advServices = (advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID]) ?? []
        let hasATVV = advServices.contains(Self.atvvServiceUUID)
        let name = peripheral.name ?? (advertisementData[CBAdvertisementDataLocalNameKey] as? String) ?? ""
        let lower = name.lowercased()
        let nameLooksLikeRemote = !name.isEmpty && (
            name == preferredName
            || lower.contains("chromecast")
            || lower.contains("google tv")
            || lower.contains("g9n9n")
        )
        guard hasATVV || nameLooksLikeRemote else { return }

        let session = RemoteSession(peripheral: peripheral, fallbackName: name.isEmpty ? preferredName : name)
        sessions[peripheral.identifier] = session
        peripheral.delegate = self
        print("[BLE] Discovered advertising remote: \(session.name) (\(peripheral.identifier.uuidString)), connecting...")
        central.connect(peripheral, options: nil)
    }

    public func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        let session = sessions[peripheral.identifier] ?? RemoteSession(peripheral: peripheral, fallbackName: preferredName)
        session.name = peripheral.name ?? session.name
        session.isConnected = true
        sessions[peripheral.identifier] = session

        if isScanning {
            central.stopScan()
            isScanning = false
        }

        print("[BLE] Connected to \(session.name) (\(peripheral.identifier.uuidString)) [total=\(sessions.values.filter { $0.isConnected }.count)]")
        broadcastConnectionSummary()
        peripheral.discoverServices([Self.atvvServiceUUID])
    }

    public func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        let reason = error?.localizedDescription ?? "normal"
        let name = sessions[peripheral.identifier]?.name ?? peripheral.name ?? preferredName
        print("[BLE] Disconnected from \(name) (\(peripheral.identifier.uuidString)): \(reason)")

        sessions.removeValue(forKey: peripheral.identifier)
        if activeVoicePeripheralID == peripheral.identifier {
            tapSessionOpen = false
            if isVoiceActive {
                finishVoiceSession(reason: "disconnected")
            }
            activeVoicePeripheralID = nil
        }

        broadcastConnectionSummary()
        queue.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            self?.syncConnectedRemotes()
        }
    }

    public func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        let name = sessions[peripheral.identifier]?.name ?? peripheral.name ?? preferredName
        fputs("[BLE] Failed to connect \(name): \(error?.localizedDescription ?? "unknown")\n", stderr)
        sessions.removeValue(forKey: peripheral.identifier)
        broadcastConnectionSummary()
    }

    // MARK: - CBPeripheralDelegate

    public func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        if let error {
            fputs("[BLE] Discover services error: \(error.localizedDescription)\n", stderr)
            return
        }
        guard let service = peripheral.services?.first(where: { $0.uuid == Self.atvvServiceUUID }) else {
            fputs("[BLE] ATVV voice service (AB5E0001) not found on \(peripheral.name ?? peripheral.identifier.uuidString); disconnecting.\n", stderr)
            central.cancelPeripheralConnection(peripheral)
            return
        }
        peripheral.discoverCharacteristics([Self.atvvTxUUID, Self.atvvRxAudioUUID, Self.atvvCtlUUID], for: service)
    }

    public func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        if let error {
            fputs("[BLE] Discover characteristics error: \(error.localizedDescription)\n", stderr)
            return
        }
        guard let session = sessions[peripheral.identifier] else { return }

        for char in service.characteristics ?? [] {
            switch char.uuid {
            case Self.atvvTxUUID:      session.txChar = char
            case Self.atvvRxAudioUUID: session.rxAudioChar = char
            case Self.atvvCtlUUID:     session.ctlChar = char
            default: break
            }
        }

        if let ctl = session.ctlChar {
            peripheral.setNotifyValue(true, for: ctl)
        }
        if let rx = session.rxAudioChar {
            peripheral.setNotifyValue(true, for: rx)
        }
    }

    public func peripheral(_ peripheral: CBPeripheral, didUpdateNotificationStateFor characteristic: CBCharacteristic, error: Error?) {
        if let error {
            fputs("[BLE] Notification state error for \(characteristic.uuid): \(error.localizedDescription)\n", stderr)
            return
        }
        guard let session = sessions[peripheral.identifier] else { return }
        if characteristic.uuid == Self.atvvCtlUUID, characteristic.isNotifying, session.txChar != nil {
            ensureAudioConfigured(sampleRate: session.sampleRate)
            sendGetCaps(to: session)
        }
    }

    public func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        if let error {
            fputs("[BLE] Notify error on \(characteristic.uuid): \(error.localizedDescription)\n", stderr)
            return
        }
        guard let session = sessions[peripheral.identifier],
              let data = characteristic.value, !data.isEmpty else { return }

        if characteristic.uuid == Self.atvvCtlUUID {
            handleControlPacket(data, from: session)
        } else if characteristic.uuid == Self.atvvRxAudioUUID {
            handleAudioPacket(data, from: session)
        }
    }

    // MARK: - ATVV Protocol

    private func writeTx(_ bytes: [UInt8], to session: RemoteSession) {
        guard let txChar = session.txChar else { return }
        let writeType: CBCharacteristicWriteType = txChar.properties.contains(.writeWithoutResponse) ? .withoutResponse : .withResponse
        session.peripheral.writeValue(Data(bytes), for: txChar, type: writeType)
    }

    private func sendGetCaps(to session: RemoteSession) {
        // ATVV v1.0 GET_CAPS (6 bytes): version 1.0 (01 00), codecs 8k|16k (00 03),
        // interaction mode: 0x01 = PTT/Tap-to-Talk, 0x03 = HTT/Hold-to-Talk
        let interactionMode: UInt8 = tapToTalkMode ? 0x01 : 0x03
        print("[ATVV] Sending GET_CAPS to \(session.name) (\(session.peripheral.identifier.uuidString.prefix(8))) mode=\(tapToTalkMode ? "Tap-to-Talk" : "Hold-to-Talk")...")
        writeTx([0x0A, 0x01, 0x00, 0x00, 0x03, interactionMode], to: session)
    }

    private func sendMicExtend(to session: RemoteSession) {
        // ATVV v1.0 MIC_EXTEND keepalive prevents remote hardware from timing out on long dictation (>15s)
        writeTx([0x0E], to: session)
    }

    private func sendMicOpen(to session: RemoteSession) {
        // ATVV v1.0 MIC_OPEN payload: [0x0C, 0x00] (mode = standard capture)
        if session.atvvVersion >= 0x0100 {
            writeTx([0x0C, 0x00], to: session)
        } else {
            writeTx([0x0C], to: session)
        }
    }

    private func sendMicClose(to session: RemoteSession) {
        if session.atvvVersion >= 0x0100 {
            writeTx([0x0D, session.currentStreamId], to: session)
        } else {
            writeTx([0x0D], to: session)
        }
    }

    private func handleControlPacket(_ data: Data, from session: RemoteSession) {
        let bytes = [UInt8](data)
        let opcode = bytes[0]
        let hex = bytes.map { String(format: "%02x", $0) }.joined(separator: " ")

        switch opcode {
        case 0x0B: // GET_CAPS_RESP
            if bytes.count >= 9 {
                session.atvvVersion = (UInt16(bytes[1]) << 8) | UInt16(bytes[2])
                let codecs = (UInt16(bytes[3]) << 8) | UInt16(bytes[4])
                let bytesPerFrame = Int((UInt16(bytes[5]) << 8) | UInt16(bytes[6]))
                let bytesPerChar = Int((UInt16(bytes[7]) << 8) | UInt16(bytes[8]))

                if (codecs & 0x0002) != 0 {
                    session.selectedCodec = 0x02
                    session.sampleRate = 16000
                } else {
                    session.selectedCodec = 0x01
                    session.sampleRate = 8000
                }
                print("[ATVV] Ready [\(session.peripheral.identifier.uuidString.prefix(8))]! version=0x\(String(format: "%04x", session.atvvVersion)) codecs=0x\(String(format: "%04x", codecs)) rate=\(Int(session.sampleRate))Hz frame=\(bytesPerFrame)B char=\(bytesPerChar)B")
                ensureAudioConfigured(sampleRate: session.sampleRate)
            } else {
                print("[ATVV] GET_CAPS_RESP raw: \(hex)")
            }

        case 0x08: // START_SEARCH (voice key pressed)
            print("[ATVV] START_SEARCH (\(hex)) from \(session.peripheral.identifier.uuidString.prefix(8))")
            if !isVoiceActive {
                if tapToTalkMode {
                    tapSessionOpen = true
                }
                startVoiceSession(for: session)
                sendMicOpen(to: session)
            } else if tapToTalkMode && (ProcessInfo.processInfo.systemUptime - sessionStartTime) > 0.6 {
                // Firmware 26.7 does not emit HID 0x09 for voice key; a 2nd tap sends START_SEARCH again
                tapSessionOpen = false
                sendMicClose(to: session)
                finishVoiceSession(reason: "tap_toggle_stop")
            }

        case 0x04: // AUDIO_START [0x04, reason, codec, streamId]
            if bytes.count >= 3 {
                let codec = bytes[2]
                if codec == 0x02 {
                    session.selectedCodec = 0x02
                    session.sampleRate = 16000
                } else if codec == 0x01 {
                    session.selectedCodec = 0x01
                    session.sampleRate = 8000
                }
            }
            if bytes.count >= 4 {
                session.currentStreamId = bytes[3]
            }
            ensureAudioConfigured(sampleRate: session.sampleRate)
            if !isVoiceActive {
                if tapToTalkMode {
                    tapSessionOpen = true
                }
                startVoiceSession(for: session)
            }
            print("[ATVV] AUDIO_START (\(hex)) rate=\(Int(session.sampleRate))Hz stream=\(session.currentStreamId)")

        case 0x0A: // AUDIO_SYNC [0x0A, codec, frameHi, frameLo, predLo, predHi, stepIndex]
            if bytes.count >= 7 {
                let frameNum = (UInt16(bytes[2]) << 8) | UInt16(bytes[3])
                let pred = Int16(bitPattern: UInt16(bytes[4]) | (UInt16(bytes[5]) << 8))
                let stepIdx = bytes[6]
                if frameNum == 16 {
                    print("[ATVV] AUDIO_SYNC #\(frameNum) (pkt=\(packetCount)): decoder(pred=\(decoder.predictor), idx=\(decoder.stepIndex)) vs remote(pred=\(pred), idx=\(stepIdx))")
                }
            }

        case 0x00: // AUDIO_STOP
            guard activeVoicePeripheralID == nil || activeVoicePeripheralID == session.peripheral.identifier else { return }
            let stopReasonByte: UInt8 = bytes.count >= 2 ? bytes[1] : 0xFF
            let stopReason = bytes.count >= 2 ? String(format: "0x%02x", stopReasonByte) : "none"
            if tapToTalkMode && tapSessionOpen && stopReasonByte != 0x04 {
                // Firmware 26.2/26.7 may send AUDIO_STOP (0x02) when physical button is released even in PTT mode;
                // immediately re-open the mic so hands-free Tap-to-Talk stays uninterrupted until 2nd tap.
                print("[ATVV] AUDIO_STOP (\(stopReason)) ignored in Tap-to-Talk -> re-opening mic")
                sendMicOpen(to: session)
            } else {
                tapSessionOpen = false
                finishVoiceSession(reason: "remote_stop(\(stopReason))")
            }

        case 0x07: // MIC_OPEN_ERROR
            fputs("[ATVV] MIC_OPEN_ERROR: \(hex)\n", stderr)
            finishVoiceSession(reason: "mic_open_error")

        default:
            print("[ATVV] Control packet: \(hex)")
        }
    }

    private func startVoiceSession(for session: RemoteSession) {
        activeVoicePeripheralID = session.peripheral.identifier
        activeSampleRate = session.sampleRate
        ensureAudioConfigured(sampleRate: session.sampleRate)
        decoder.reset()
        isVoiceActive = true
        packetCount = 0
        recordedSamples.removeAll(keepingCapacity: true)
        sessionStartTime = ProcessInfo.processInfo.systemUptime
        let startStamp = sessionStartTime
        onVoiceStateChanged?(true)
        startExtendTimer()

        // Watchdog: if no audio packets arrive within 2.5s, reset UI state so it never gets stuck red
        queue.asyncAfter(deadline: .now() + 2.5) { [weak self] in
            guard let self, self.isVoiceActive, self.sessionStartTime == startStamp, self.packetCount == 0 else { return }
            self.finishVoiceSession(reason: "no_audio_timeout")
        }
    }

    private func handleAudioPacket(_ data: Data, from session: RemoteSession) {
        if !isVoiceActive {
            startVoiceSession(for: session)
        }
        guard activeVoicePeripheralID == session.peripheral.identifier else { return }
        packetCount += 1

        let samples = decoder.decodeRaw(data)
        if !samples.isEmpty {
            if voiceConfig.enabled {
                audioEngine.enqueue(samples: samples)
            }
            if voiceConfig.saveLastWav || alwaysKeepRecordingBuffer {
                recordedSamples.append(contentsOf: samples)
            }
            if let onVoiceLevel {
                var sumSq: Double = 0
                for s in samples {
                    let f = Double(s) / 32768.0
                    sumSq += f * f
                }
                let rms = Float(sqrt(sumSq / Double(samples.count)))
                let normalized = min(1.0, rms * 4.5)
                onVoiceLevel(normalized)
            }
        }
    }

    private func startExtendTimer() {
        stopExtendTimer()
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 8.0, repeating: 8.0)
        timer.setEventHandler { [weak self] in
            guard let self, self.isVoiceActive,
                  let activeID = self.activeVoicePeripheralID,
                  let session = self.sessions[activeID] else { return }
            self.sendMicExtend(to: session)
        }
        extendTimer = timer
        timer.resume()
    }

    private func stopExtendTimer() {
        extendTimer?.cancel()
        extendTimer = nil
    }

    private func finishVoiceSession(reason: String) {
        guard isVoiceActive else { return }
        stopExtendTimer()
        isVoiceActive = false
        activeVoicePeripheralID = nil
        onVoiceStateChanged?(false)
        onVoiceLevel?(0)

        let elapsed = ProcessInfo.processInfo.systemUptime - sessionStartTime
        print("[ATVV] Voice session ended (\(reason)): \(packetCount) packets, \(recordedSamples.count) samples, \(String(format: "%.2f", elapsed))s")

        if !recordedSamples.isEmpty {
            let samplesCopy = recordedSamples
            let rateCopy = activeSampleRate
            let packetsCopy = packetCount
            onVoiceRecorded?(samplesCopy, rateCopy, elapsed, packetsCopy)

            if voiceConfig.saveLastWav {
                let wavPath = (NSTemporaryDirectory() as NSString).appendingPathComponent("airwand_last_voice.wav")
                do {
                    try IMAADPCMDecoder.writeWAV(samples: samplesCopy, sampleRate: UInt32(rateCopy), to: wavPath)
                    let peak = samplesCopy.map { abs(Int($0)) }.max() ?? 0
                    print("[ATVV] Saved diagnostic WAV -> \(wavPath) (peak=\(peak)/32768)")
                } catch {
                    fputs("[ATVV] Failed to save WAV: \(error.localizedDescription)\n", stderr)
                }
            }
        }
        recordedSamples.removeAll(keepingCapacity: false)
    }
}
