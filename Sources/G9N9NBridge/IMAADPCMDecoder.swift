import Foundation

/// Standard IMA-ADPCM decoder for Android TV Voice Service (ATVV v1.0 & v0.4).
///
/// ATVV v1.0 sends raw headerless IMA-ADPCM packets on AB5E0003 (e.g. 160 bytes = 320 samples)
/// paired with periodic out-of-band AUDIO_SYNC (0x0A) packets on AB5E0004.
public final class IMAADPCMDecoder: @unchecked Sendable {
    private static let indexTable: [Int] = [
        -1, -1, -1, -1, 2, 4, 6, 8,
        -1, -1, -1, -1, 2, 4, 6, 8
    ]

    private static let stepTable: [Int] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
        19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
        50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
        130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
        337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
        876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
        2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
        5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
        15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767
    ]

    public private(set) var predictor: Int = 0
    public private(set) var stepIndex: Int = 0
    public var highNibbleFirst: Bool = true

    // Gentle DC-blocking high-pass filter (~20 Hz at 16 kHz)
    private var dcPrevIn: Float = 0
    private var dcPrevOut: Float = 0

    public init(highNibbleFirst: Bool = true) {
        self.highNibbleFirst = highNibbleFirst
    }

    public func reset() {
        predictor = 0
        stepIndex = 0
        dcPrevIn = 0
        dcPrevOut = 0
    }

    /// Synchronizes decoder state from an ATVV v1.0 AUDIO_SYNC (0x0A) control packet.
    public func sync(predictor newPredictor: Int16, stepIndex newStepIndex: UInt8) {
        self.predictor = Int(newPredictor)
        self.stepIndex = max(0, min(88, Int(newStepIndex)))
    }

    /// Decodes a headerless ATVV v1.0 IMA-ADPCM packet directly into 16-bit PCM samples.
    public func decodeRaw(_ packet: Data) -> [Int16] {
        let bytes = [UInt8](packet)
        var samples: [Int16] = []
        samples.reserveCapacity(bytes.count * 2)

        for byte in bytes {
            let hi = Int((byte >> 4) & 0x0F)
            let lo = Int(byte & 0x0F)
            if highNibbleFirst {
                samples.append(decodeNibble(hi))
                samples.append(decodeNibble(lo))
            } else {
                samples.append(decodeNibble(lo))
                samples.append(decodeNibble(hi))
            }
        }
        return samples
    }

    @inline(__always)
    private func decodeNibble(_ nibble: Int) -> Int16 {
        let step = Self.stepTable[stepIndex]
        var diff = step >> 3
        if (nibble & 1) != 0 { diff += step >> 2 }
        if (nibble & 2) != 0 { diff += step >> 1 }
        if (nibble & 4) != 0 { diff += step }

        if (nibble & 8) != 0 {
            predictor -= diff
        } else {
            predictor += diff
        }

        if predictor > 32767 { predictor = 32767 }
        else if predictor < -32768 { predictor = -32768 }

        stepIndex += Self.indexTable[nibble]
        if stepIndex < 0 { stepIndex = 0 }
        else if stepIndex > 88 { stepIndex = 88 }

        // Remove DC drift / mic bias via 1st-order high-pass filter
        let x = Float(predictor)
        let y = x - dcPrevIn + 0.992 * dcPrevOut
        dcPrevIn = x
        dcPrevOut = y

        let clamped = max(-32768.0, min(32767.0, y))
        return Int16(clamped)
    }

    /// Builds a standard 16-bit mono WAV Data buffer from PCM samples.
    public static func makeWAVData(samples: [Int16], sampleRate: UInt32) -> Data {
        var data = Data()
        let byteRate = sampleRate * 2
        let blockAlign: UInt16 = 2
        let bitsPerSample: UInt16 = 16
        let dataSize = UInt32(samples.count * 2)
        let chunkSize = 36 + dataSize

        func appendLE<T: FixedWidthInteger>(_ value: T) {
            var v = value.littleEndian
            withUnsafeBytes(of: &v) { data.append(contentsOf: $0) }
        }

        data.append("RIFF".data(using: .ascii)!)
        appendLE(chunkSize)
        data.append("WAVE".data(using: .ascii)!)
        data.append("fmt ".data(using: .ascii)!)
        appendLE(UInt32(16))
        appendLE(UInt16(1)) // PCM
        appendLE(UInt16(1)) // Mono
        appendLE(sampleRate)
        appendLE(byteRate)
        appendLE(blockAlign)
        appendLE(bitsPerSample)
        data.append("data".data(using: .ascii)!)
        appendLE(dataSize)

        samples.withUnsafeBufferPointer { buf in
            let raw = UnsafeRawBufferPointer(buf)
            data.append(contentsOf: raw)
        }
        return data
    }

    public static func writeWAV(samples: [Int16], sampleRate: UInt32, to path: String) throws {
        let data = makeWAVData(samples: samples, sampleRate: sampleRate)
        try data.write(to: URL(fileURLWithPath: path))
    }
}
