import Foundation
import CoreAudio
import AudioToolbox

/// Streams decoded mono PCM audio directly to a target CoreAudio HAL output device
/// (e.g. "BlackHole 2ch") using `kAudioUnitSubType_HALOutput`.
///
/// Unlike `AVAudioEngine`, a direct HALOutput AudioUnit stays strictly bound to
/// `BlackHole 2ch` even when macOS's default input device is switched dynamically,
/// guaranteeing voice audio NEVER leaks to speakers.
public final class AudioOutputEngine: @unchecked Sendable {
    private let targetDeviceName: String
    private let gain: Float

    private let stateLock = NSLock()
    private var audioUnit: AudioComponentInstance?
    private var isStarted = false

    // Ring buffer of mono Float32 samples at device sample rate (e.g. 48000 Hz)
    private let bufferLock = NSLock()
    private var ringBuffer: [Float] = Array(repeating: 0, count: 48000 * 4)
    private var readIndex: Int = 0
    private var writeIndex: Int = 0
    private var availableSamples: Int = 0

    private var inputSampleRate: Double = 16000
    private var outputSampleRate: Double = 48000
    private var outputChannels: Int = 2
    private var lastInputSample: Float = 0

    public init(targetDeviceName: String, gain: Float = 1.2) {
        self.targetDeviceName = targetDeviceName
        self.gain = gain
    }

    deinit {
        stop()
    }

    public func configure(sampleRate: Double) throws {
        stateLock.lock()
        defer { stateLock.unlock() }

        stopLocked()
        self.inputSampleRate = sampleRate

        guard let deviceID = Self.findOutputDeviceID(named: targetDeviceName) else {
            fputs("[Audio] Error: output device '\(targetDeviceName)' not found; refusing to route to speakers.\n", stderr)
            return
        }

        let hwRate = Self.nominalSampleRate(for: deviceID) ?? 48000.0
        self.outputSampleRate = hwRate
        self.outputChannels = 2

        var desc = AudioComponentDescription(
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_HALOutput,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0
        )

        guard let comp = AudioComponentFindNext(nil, &desc) else {
            throw NSError(domain: "AudioOutputEngine", code: 1, userInfo: [NSLocalizedDescriptionKey: "HALOutput component not found"])
        }

        var unit: AudioComponentInstance?
        var status = AudioComponentInstanceNew(comp, &unit)
        guard status == noErr, let au = unit else {
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "AudioComponentInstanceNew failed (\(status))"])
        }

        // Bind strictly to BlackHole 2ch
        var devID = deviceID
        status = AudioUnitSetProperty(
            au,
            kAudioOutputUnitProperty_CurrentDevice,
            kAudioUnitScope_Global,
            0,
            &devID,
            UInt32(MemoryLayout<AudioDeviceID>.size)
        )
        guard status == noErr else {
            AudioComponentInstanceDispose(au)
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "Failed to set HALOutput device to \(targetDeviceName) (\(status))"])
        }

        // Request non-interleaved Float32 stereo at hardware nominal rate
        var streamFormat = AudioStreamBasicDescription(
            mSampleRate: hwRate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4,
            mChannelsPerFrame: UInt32(outputChannels),
            mBitsPerChannel: 32,
            mReserved: 0
        )
        status = AudioUnitSetProperty(
            au,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Input,
            0,
            &streamFormat,
            UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        )
        guard status == noErr else {
            AudioComponentInstanceDispose(au)
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "Failed to set stream format (\(status))"])
        }

        var callbackStruct = AURenderCallbackStruct(
            inputProc: Self.renderCallback,
            inputProcRefCon: Unmanaged.passUnretained(self).toOpaque()
        )
        status = AudioUnitSetProperty(
            au,
            kAudioUnitProperty_SetRenderCallback,
            kAudioUnitScope_Input,
            0,
            &callbackStruct,
            UInt32(MemoryLayout<AURenderCallbackStruct>.size)
        )
        guard status == noErr else {
            AudioComponentInstanceDispose(au)
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "Failed to set render callback (\(status))"])
        }

        status = AudioUnitInitialize(au)
        guard status == noErr else {
            AudioComponentInstanceDispose(au)
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "AudioUnitInitialize failed (\(status))"])
        }

        status = AudioOutputUnitStart(au)
        guard status == noErr else {
            AudioUnitUninitialize(au)
            AudioComponentInstanceDispose(au)
            throw NSError(domain: "AudioOutputEngine", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "AudioOutputUnitStart failed (\(status))"])
        }

        // Reset ring buffer
        bufferLock.lock()
        readIndex = 0
        writeIndex = 0
        availableSamples = 0
        lastInputSample = 0
        bufferLock.unlock()

        self.audioUnit = au
        self.isStarted = true
        print("[Audio] Direct HALOutput bound strictly -> \(targetDeviceName) (AudioDeviceID=\(deviceID), in=\(Int(sampleRate))Hz -> out=\(Int(hwRate))Hz)")
    }

    public func enqueue(samples: [Int16]) {
        guard !samples.isEmpty else { return }

        let ratio = outputSampleRate / max(1.0, inputSampleRate)
        let scale = gain / 32768.0

        bufferLock.lock()
        defer { bufferLock.unlock() }

        let cap = ringBuffer.count
        var prev = lastInputSample

        for raw in samples {
            let cur = max(-1.0, min(1.0, Float(raw) * scale))
            let steps = max(1, Int(round(ratio)))
            for s in 0..<steps {
                let t = Float(s + 1) / Float(steps)
                let interp = prev + (cur - prev) * t
                ringBuffer[writeIndex] = interp
                writeIndex = (writeIndex + 1) % cap
                if availableSamples < cap {
                    availableSamples += 1
                } else {
                    readIndex = (readIndex + 1) % cap
                }
            }
            prev = cur
        }
        lastInputSample = prev
    }

    public func stop() {
        stateLock.lock()
        stopLocked()
        stateLock.unlock()
    }

    private func stopLocked() {
        if let au = audioUnit {
            AudioOutputUnitStop(au)
            AudioUnitUninitialize(au)
            AudioComponentInstanceDispose(au)
            audioUnit = nil
        }
        isStarted = false
    }

    private static let renderCallback: AURenderCallback = {
        (inRefCon, _, _, _, inNumberFrames, ioData) -> OSStatus in
        guard let ioData else { return noErr }
        let engine = Unmanaged<AudioOutputEngine>.fromOpaque(inRefCon).takeUnretainedValue()
        let buffers = UnsafeMutableAudioBufferListPointer(ioData)
        let frameCount = Int(inNumberFrames)

        engine.bufferLock.lock()
        let cap = engine.ringBuffer.count
        var readIdx = engine.readIndex
        var avail = engine.availableSamples

        if buffers.count == 1, let ptr = buffers[0].mData?.assumingMemoryBound(to: Float.self) {
            for i in 0..<frameCount {
                if avail > 0 {
                    ptr[i] = engine.ringBuffer[readIdx]
                    readIdx = (readIdx + 1) % cap
                    avail -= 1
                } else {
                    ptr[i] = 0
                }
            }
        } else if buffers.count >= 2,
                  let left = buffers[0].mData?.assumingMemoryBound(to: Float.self),
                  let right = buffers[1].mData?.assumingMemoryBound(to: Float.self) {
            for i in 0..<frameCount {
                let sample: Float
                if avail > 0 {
                    sample = engine.ringBuffer[readIdx]
                    readIdx = (readIdx + 1) % cap
                    avail -= 1
                } else {
                    sample = 0
                }
                left[i] = sample
                right[i] = sample
            }
        }

        engine.readIndex = readIdx
        engine.availableSamples = avail
        engine.bufferLock.unlock()
        return noErr
    }

    private static func nominalSampleRate(for deviceID: AudioDeviceID) -> Double? {
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyNominalSampleRate,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var rate: Double = 0
        var size = UInt32(MemoryLayout<Double>.size)
        guard AudioObjectGetPropertyData(deviceID, &addr, 0, nil, &size, &rate) == noErr, rate > 0 else {
            return nil
        }
        return rate
    }

    private static func findOutputDeviceID(named target: String) -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDevices,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var dataSize: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &dataSize) == noErr else {
            return nil
        }
        let deviceCount = Int(dataSize) / MemoryLayout<AudioDeviceID>.size
        var deviceIDs = [AudioDeviceID](repeating: 0, count: deviceCount)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &dataSize, &deviceIDs) == noErr else {
            return nil
        }

        for id in deviceIDs {
            var streamAddress = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyStreams,
                mScope: kAudioDevicePropertyScopeOutput,
                mElement: kAudioObjectPropertyElementMain
            )
            var streamSize: UInt32 = 0
            guard AudioObjectGetPropertyDataSize(id, &streamAddress, 0, nil, &streamSize) == noErr, streamSize > 0 else {
                continue
            }

            var nameAddress = AudioObjectPropertyAddress(
                mSelector: kAudioObjectPropertyName,
                mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain
            )
            var cfName: Unmanaged<CFString>?
            var nameSize = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
            if AudioObjectGetPropertyData(id, &nameAddress, 0, nil, &nameSize, &cfName) == noErr,
               let name = cfName?.takeRetainedValue() as String? {
                if name.localizedCaseInsensitiveContains(target) {
                    return id
                }
            }
        }
        return nil
    }
}
