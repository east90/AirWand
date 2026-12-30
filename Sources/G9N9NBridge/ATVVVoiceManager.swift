import Foundation
@preconcurrency import CoreBluetooth

/// Maintains CoreBluetooth connection to the G9N9N remote and handles the
/// Android TV Voice Service (ATVV v1.0) protocol: GET_CAPS, START_SEARCH,
/// AUDIO_START, AUDIO_SYNC, MIC_OPEN, raw ADPCM streaming, and MIC_CLOSE.
public final class ATVVVoiceManager: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, @unchecked Sendable {
    private nonisolated(unsafe) static let atvvServiceUUID = CBUUID(string: "AB5E0001-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvTxUUID      = CBUUID(string: "AB5E0002-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvRxAudioUUID = CBUUID(string: "AB5E0003-5A21-4F05-BC7D-AF01F617B664")
    private nonisolated(unsafe) static let atvvCtlUUID     = CBUUID(string: "AB5E0004-5A21-4F05-BC7D-AF01F617B664")

    private let targetUUID: UUID?
    private let targetName: String
    private let voiceConfig: BridgeConfig.VoiceConfig
    private let audioEngine: AudioOutputEngine
    private let decoder = IMAADPCMDecoder(highNibbleFirst: true)

    private var central: CBCentralManager!
    private var peripheral: CBPeripheral?
    private var txChar: CBCharacteristic?
    private var rxAudioChar: CBCharacteristic?
    private var ctlChar: CBCharacteristic?

    private let queue = DispatchQueue(label: "com.local.g9n9n-bridge.ble")

    // Negotiated ATVV state
    private var atvvVersion: UInt16 = 0x0100
    private var sampleRate: Double = 16000
    private var selectedCodec: UInt8 = 0x02 // 0x01 = 8kHz, 0x02 = 16kHz
    private var audioConfiguredRate: Double = 0
    private var isVoiceActive = false
    private var currentStreamId: UInt8 = 0
    private var packetCount = 0
    private var recordedSamples: [Int16] = []
    private var sessionStartTime: TimeInterval = 0
    private var tapToTalkMode: Bool = false
    private var tapSessionOpen: Bool = false
    private var extendTimer: DispatchSourceTimer?

    // Optional UI/Demo callbacks
    public var onConnectionChanged: (@Sendable (Bool, String) -> Void)?
    public var onVoiceStateChanged: (@Sendable (Bool) -> Void)?
    public var onVoiceLevel: (@Sendable (Float) -> Void)?
    public var onVoiceRecorded: (@Sendable ([Int16], Double, TimeInterval, Int) -> Void)?
    public var alwaysKeepRecordingBuffer: Bool = false

    public init(deviceConfig: BridgeConfig.DeviceConfig, voiceConfig: BridgeConfig.VoiceConfig) {
        self.targetUUID = UUID(uuidString: deviceConfig.peripheralUUID)
        self.targetName = deviceConfig.name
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
            if let p = peripheral {
                central?.cancelPeripheralConnection(p)
            }
            audioEngine.stop()
        }
    }

    public func updateTapToTalk(_ enabled: Bool) {
        queue.async { [weak self] in
            guard let self, self.tapToTalkMode != enabled else { return }
            self.tapToTalkMode = enabled
            if self.txChar != nil {
                self.sendGetCaps()
            }
        }
    }

    public func startTapVoiceIfNeeded() {
        queue.async { [weak self] in
            guard let self else { return }
            self.tapSessionOpen = true
            if !self.isVoiceActive {
                self.startVoiceSession()
                self.sendMicOpen()
            }
        }
    }

    public func stopTapVoice() {
        queue.async { [weak self] in
            guard let self else { return }
            self.tapSessionOpen = false
            if self.isVoiceActive {
                self.sendMicClose()
                self.finishVoiceSession(reason: "tap_stop")
            }
        }
    }

    public func handleVoiceButtonReleased() {
        queue.async { [weak self] in
            guard let self, self.isVoiceActive else { return }
            let streamId = self.currentStreamId
            self.queue.asyncAfter(deadline: .now() + 0.15) { [weak self] in
                guard let self, self.isVoiceActive, self.currentStreamId == streamId else { return }
                self.sendMicClose()
                self.finishVoiceSession(reason: "button_release")
            }
        }
    }

    private func ensureAudioConfigured() {
        guard voiceConfig.enabled, audioConfiguredRate != sampleRate else { return }
        do {
            try audioEngine.configure(sampleRate: sampleRate)
            audioConfiguredRate = sampleRate
        } catch {
            fputs("[Audio] Configure error: \(error.localizedDescription)\n", stderr)
        }
    }

    // MARK: - CBCentralManagerDelegate

    public func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn:
            print("[BLE] Bluetooth powered on. Looking for \(targetName)...")
            connectOrScan()
        case .unauthorized:
            fputs("[BLE] Bluetooth permission denied. Grant access in System Settings -> Privacy & Security -> Bluetooth.\n", stderr)
            onConnectionChanged?(false, "蓝牙权限被拒绝")
        case .poweredOff:
            fputs("[BLE] Bluetooth is powered off.\n", stderr)
            onConnectionChanged?(false, "蓝牙未开启")
        default:
            break
        }
    }

    private func connectOrScan() {
        if let uuid = targetUUID {
            let known = central.retrievePeripherals(withIdentifiers: [uuid])
            if let p = known.first {
                print("[BLE] Found cached peripheral \(p.name ?? targetName) (\(uuid.uuidString)), connecting...")
                self.peripheral = p
                p.delegate = self
                central.connect(p, options: nil)
                return
            }
        }

        let connected = central.retrieveConnectedPeripherals(withServices: [Self.atvvServiceUUID])
        if let p = connected.first {
            print("[BLE] Found connected ATVV peripheral \(p.name ?? targetName) (\(p.identifier.uuidString)), attaching...")
            self.peripheral = p
            p.delegate = self
            central.connect(p, options: nil)
            return
        }

        print("[BLE] Scanning for \(targetName)...")
        onConnectionChanged?(false, "正在扫描 \(targetName)...")
        central.scanForPeripherals(withServices: nil, options: [CBCentralManagerScanOptionAllowDuplicatesKey: false])
    }

    public func centralManager(
        _ central: CBCentralManager,
        didDiscover peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi RSSI: NSNumber
    ) {
        let nameMatches = (peripheral.name ?? "") == targetName
        let uuidMatches = targetUUID != nil && peripheral.identifier == targetUUID
        guard nameMatches || uuidMatches else { return }

        print("[BLE] Discovered \(peripheral.name ?? targetName) (\(peripheral.identifier.uuidString)), connecting...")
        central.stopScan()
        self.peripheral = peripheral
        peripheral.delegate = self
        central.connect(peripheral, options: nil)
    }

    public func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        print("[BLE] Connected to \(peripheral.name ?? targetName) (\(peripheral.identifier.uuidString))")
        onConnectionChanged?(true, "已连接 \(peripheral.name ?? targetName)")
        peripheral.discoverServices([Self.atvvServiceUUID])
    }

    public func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        let reason = error?.localizedDescription ?? "normal"
        print("[BLE] Disconnected from \(peripheral.name ?? targetName) (\(reason)). Reconnecting...")
        onConnectionChanged?(false, "已断开，正在重连...")
        tapSessionOpen = false
        if isVoiceActive {
            finishVoiceSession(reason: "disconnected")
        }
        txChar = nil
        rxAudioChar = nil
        ctlChar = nil
        queue.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            self?.connectOrScan()
        }
    }

    public func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        fputs("[BLE] Failed to connect: \(error?.localizedDescription ?? "unknown"). Retrying in 2s...\n", stderr)
        onConnectionChanged?(false, "连接失败，重试中...")
        queue.asyncAfter(deadline: .now() + 2.0) { [weak self] in
            self?.connectOrScan()
        }
    }

    // MARK: - CBPeripheralDelegate

    public func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        if let error {
            fputs("[BLE] Discover services error: \(error.localizedDescription)\n", stderr)
            return
        }
        guard let service = peripheral.services?.first(where: { $0.uuid == Self.atvvServiceUUID }) else {
            fputs("[BLE] ATVV voice service (AB5E0001) not found.\n", stderr)
            return
        }
        peripheral.discoverCharacteristics([Self.atvvTxUUID, Self.atvvRxAudioUUID, Self.atvvCtlUUID], for: service)
    }

    public func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        if let error {
            fputs("[BLE] Discover characteristics error: \(error.localizedDescription)\n", stderr)
            return
        }
        for char in service.characteristics ?? [] {
            switch char.uuid {
            case Self.atvvTxUUID:      txChar = char
            case Self.atvvRxAudioUUID: rxAudioChar = char
            case Self.atvvCtlUUID:     ctlChar = char
            default: break
            }
        }

        if let ctl = ctlChar {
            peripheral.setNotifyValue(true, for: ctl)
        }
        if let rx = rxAudioChar {
            peripheral.setNotifyValue(true, for: rx)
        }
    }

    public func peripheral(_ peripheral: CBPeripheral, didUpdateNotificationStateFor characteristic: CBCharacteristic, error: Error?) {
        if let error {
            fputs("[BLE] Notification state error for \(characteristic.uuid): \(error.localizedDescription)\n", stderr)
            return
        }
        if characteristic.uuid == Self.atvvCtlUUID, characteristic.isNotifying, txChar != nil {
            ensureAudioConfigured()
            sendGetCaps()
        }
    }

    public func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        if let error {
            fputs("[BLE] Notify error on \(characteristic.uuid): \(error.localizedDescription)\n", stderr)
            return
        }
        guard let data = characteristic.value, !data.isEmpty else { return }

        if characteristic.uuid == Self.atvvCtlUUID {
            handleControlPacket(data)
        } else if characteristic.uuid == Self.atvvRxAudioUUID {
            handleAudioPacket(data)
        }
    }

    // MARK: - ATVV Protocol

    private func writeTx(_ bytes: [UInt8]) {
        guard let peripheral, let txChar else { return }
        let writeType: CBCharacteristicWriteType = txChar.properties.contains(.writeWithoutResponse) ? .withoutResponse : .withResponse
        peripheral.writeValue(Data(bytes), for: txChar, type: writeType)
    }

    private func sendGetCaps() {
        // ATVV v1.0 GET_CAPS (6 bytes): version 1.0 (01 00), codecs 8k|16k (00 03),
        // interaction mode: 0x01 = PTT/Tap-to-Talk, 0x03 = HTT/Hold-to-Talk
        let interactionMode: UInt8 = tapToTalkMode ? 0x01 : 0x03
        print("[ATVV] Sending GET_CAPS (6-byte v1.0 mode=\(tapToTalkMode ? "Tap-to-Talk" : "Hold-to-Talk"))...")
        writeTx([0x0A, 0x01, 0x00, 0x00, 0x03, interactionMode])
    }

    private func sendMicExtend() {
        // ATVV v1.0 MIC_EXTEND keepalive prevents remote hardware from timing out on long dictation (>15s)
        writeTx([0x0E])
    }

    private func sendMicOpen() {
        // ATVV v1.0 MIC_OPEN payload: [0x0C, 0x00] (mode = standard capture)
        if atvvVersion >= 0x0100 {
            writeTx([0x0C, 0x00])
        } else {
            writeTx([0x0C])
        }
    }

    private func sendMicClose() {
        if atvvVersion >= 0x0100 {
            writeTx([0x0D, currentStreamId])
        } else {
            writeTx([0x0D])
        }
    }

    private func handleControlPacket(_ data: Data) {
        let bytes = [UInt8](data)
        let opcode = bytes[0]
        let hex = bytes.map { String(format: "%02x", $0) }.joined(separator: " ")

        switch opcode {
        case 0x0B: // GET_CAPS_RESP
            if bytes.count >= 9 {
                atvvVersion = (UInt16(bytes[1]) << 8) | UInt16(bytes[2])
                let codecs = (UInt16(bytes[3]) << 8) | UInt16(bytes[4])
                let bytesPerFrame = Int((UInt16(bytes[5]) << 8) | UInt16(bytes[6]))
                let bytesPerChar = Int((UInt16(bytes[7]) << 8) | UInt16(bytes[8]))

                if (codecs & 0x0002) != 0 {
                    selectedCodec = 0x02
                    sampleRate = 16000
                } else {
                    selectedCodec = 0x01
                    sampleRate = 8000
                }
                print("[ATVV] Ready! version=0x\(String(format: "%04x", atvvVersion)) codecs=0x\(String(format: "%04x", codecs)) rate=\(Int(sampleRate))Hz frame=\(bytesPerFrame)B char=\(bytesPerChar)B")
                ensureAudioConfigured()
            } else {
                print("[ATVV] GET_CAPS_RESP raw: \(hex)")
            }

        case 0x08: // START_SEARCH (voice key pressed)
            print("[ATVV] START_SEARCH (\(hex))")
            if !isVoiceActive {
                startVoiceSession()
                sendMicOpen()
            }

        case 0x04: // AUDIO_START [0x04, reason, codec, streamId]
            if bytes.count >= 3 {
                let codec = bytes[2]
                if codec == 0x02 {
                    selectedCodec = 0x02
                    sampleRate = 16000
                } else if codec == 0x01 {
                    selectedCodec = 0x01
                    sampleRate = 8000
                }
            }
            if bytes.count >= 4 {
                currentStreamId = bytes[3]
            }
            ensureAudioConfigured()
            if !isVoiceActive {
                startVoiceSession()
            }
            print("[ATVV] AUDIO_START (\(hex)) rate=\(Int(sampleRate))Hz stream=\(currentStreamId)")

        case 0x0A: // AUDIO_SYNC [0x0A, codec, frameHi, frameLo, predLo, predHi, stepIndex]
            if bytes.count >= 7 {
                let frameNum = (UInt16(bytes[2]) << 8) | UInt16(bytes[3])
                let pred = Int16(bitPattern: UInt16(bytes[4]) | (UInt16(bytes[5]) << 8))
                let stepIdx = bytes[6]
                if frameNum == 16 {
                    print("[ATVV] AUDIO_SYNC #\(frameNum) (pkt=\(packetCount)): decoder(pred=\(decoder.predictor), idx=\(decoder.stepIndex)) vs remote(pred=\(pred), idx=\(stepIdx))")
                }
                // Note: BLE GATT control (AB5E0004) and audio (AB5E0003) notifications arrive
                // asynchronously; overwriting decoder state mid-stream when no packets were
                // dropped causes periodic step-jump clicks every 16 frames. Keep continuous
                // decoding intact unless a true packet loss is detected.
            }

        case 0x00: // AUDIO_STOP
            let stopReason = bytes.count >= 2 ? String(format: "0x%02x", bytes[1]) : "none"
            if tapToTalkMode && tapSessionOpen {
                // Firmware 26.2 may send AUDIO_STOP when physical button is released even in PTT mode;
                // immediately re-open the mic so hands-free Tap-to-Talk stays uninterrupted until 2nd tap.
                print("[ATVV] AUDIO_STOP (\(stopReason)) ignored in Tap-to-Talk -> re-opening mic")
                sendMicOpen()
            } else {
                finishVoiceSession(reason: "remote_stop(\(stopReason))")
            }

        case 0x07: // MIC_OPEN_ERROR
            fputs("[ATVV] MIC_OPEN_ERROR: \(hex)\n", stderr)
            finishVoiceSession(reason: "mic_open_error")

        default:
            print("[ATVV] Control packet: \(hex)")
        }
    }

    private func startVoiceSession() {
        ensureAudioConfigured()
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

    private func handleAudioPacket(_ data: Data) {
        if !isVoiceActive {
            startVoiceSession()
        }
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
            guard let self, self.isVoiceActive else { return }
            self.sendMicExtend()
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
        onVoiceStateChanged?(false)
        onVoiceLevel?(0)

        let elapsed = ProcessInfo.processInfo.systemUptime - sessionStartTime
        print("[ATVV] Voice session ended (\(reason)): \(packetCount) packets, \(recordedSamples.count) samples, \(String(format: "%.2f", elapsed))s")

        if !recordedSamples.isEmpty {
            let samplesCopy = recordedSamples
            let rateCopy = sampleRate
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
