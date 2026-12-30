import Foundation
import CoreAudio

/// Temporarily switches the macOS default audio input device to `BlackHole 2ch`
/// while the remote voice button is active, and restores the user's previous
/// microphone once the voice session finishes.
public final class SystemAudioSwitcher: @unchecked Sendable {
    private let lock = NSLock()
    private var savedInputDeviceID: AudioDeviceID?

    public init() {}

    public func switchInputTo(deviceName: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }

        guard let targetID = Self.findInputDeviceID(named: deviceName) else {
            fputs("[MicSwitch] Input device '\(deviceName)' not found.\n", stderr)
            return false
        }

        let currentID = Self.getDefaultInputDeviceID()
        if currentID == targetID {
            return true
        }

        if savedInputDeviceID == nil, let currentID {
            savedInputDeviceID = currentID
        }

        let ok = Self.setDefaultInputDeviceID(targetID)
        if ok {
            print("[MicSwitch] Switched system input -> \(deviceName) (ID=\(targetID))")
        }
        return ok
    }

    public func restorePreviousInput() {
        lock.lock()
        let prev = savedInputDeviceID
        savedInputDeviceID = nil
        lock.unlock()

        guard let prev else { return }
        if Self.setDefaultInputDeviceID(prev) {
            let name = Self.deviceName(for: prev) ?? "ID=\(prev)"
            print("[MicSwitch] Restored system input -> \(name)")
        }
    }

    public static func currentInputDeviceName() -> String {
        guard let id = getDefaultInputDeviceID() else { return "未知" }
        return deviceName(for: id) ?? "ID=\(id)"
    }

    public static func listOutputDeviceNames() -> [String] {
        allDevices(scope: kAudioDevicePropertyScopeOutput).compactMap { deviceName(for: $0) }
    }

    private static func getDefaultInputDeviceID() -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var deviceID: AudioDeviceID = 0
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &deviceID) == noErr else {
            return nil
        }
        return deviceID
    }

    private static func setDefaultInputDeviceID(_ deviceID: AudioDeviceID) -> Bool {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var dev = deviceID
        let status = AudioObjectSetPropertyData(
            AudioObjectID(kAudioObjectSystemObject),
            &address,
            0,
            nil,
            UInt32(MemoryLayout<AudioDeviceID>.size),
            &dev
        )
        return status == noErr
    }

    private static func findInputDeviceID(named target: String) -> AudioDeviceID? {
        for id in allDevices(scope: kAudioDevicePropertyScopeInput) {
            if let name = deviceName(for: id), name.localizedCaseInsensitiveContains(target) {
                return id
            }
        }
        return nil
    }

    private static func allDevices(scope: AudioObjectPropertyScope) -> [AudioDeviceID] {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDevices,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var dataSize: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &dataSize) == noErr else {
            return []
        }
        let count = Int(dataSize) / MemoryLayout<AudioDeviceID>.size
        var ids = [AudioDeviceID](repeating: 0, count: count)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &dataSize, &ids) == noErr else {
            return []
        }
        return ids.filter { id in
            var streamAddr = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyStreams,
                mScope: scope,
                mElement: kAudioObjectPropertyElementMain
            )
            var streamSize: UInt32 = 0
            return AudioObjectGetPropertyDataSize(id, &streamAddr, 0, nil, &streamSize) == noErr && streamSize > 0
        }
    }

    private static func deviceName(for id: AudioDeviceID) -> String? {
        var nameAddress = AudioObjectPropertyAddress(
            mSelector: kAudioObjectPropertyName,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var cfName: Unmanaged<CFString>?
        var nameSize = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        guard AudioObjectGetPropertyData(id, &nameAddress, 0, nil, &nameSize, &cfName) == noErr else {
            return nil
        }
        return cfName?.takeRetainedValue() as String?
    }
}
