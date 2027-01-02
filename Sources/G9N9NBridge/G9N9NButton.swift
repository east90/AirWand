import Foundation

/// Button codes empirically captured from G9N9N (firmware 26.2 8-byte & firmware 26.7 2-byte payloads)
/// Report ID #1: byte[0] = button index, 0x00 = all released.
public enum G9N9NButton: UInt8, CaseIterable, Sendable {
    case power      = 0x01
    case up         = 0x03
    case down       = 0x04
    case left       = 0x05
    case right      = 0x06
    case ok         = 0x07
    case mute       = 0x08
    case voice      = 0x09
    case home       = 0x0A
    case back       = 0x0B
    case volumeUp   = 0x0C
    case volumeDown = 0x0D
    case youtube    = 0x0E
    case netflix    = 0x0F
    case input      = 0x11

    public var configKey: String {
        switch self {
        case .power:      return "power"
        case .up:         return "up"
        case .down:       return "down"
        case .left:       return "left"
        case .right:      return "right"
        case .ok:         return "ok"
        case .mute:       return "mute"
        case .voice:      return "voice"
        case .home:       return "home"
        case .back:       return "back"
        case .volumeUp:   return "volume_up"
        case .volumeDown: return "volume_down"
        case .youtube:    return "youtube"
        case .netflix:    return "netflix"
        case .input:      return "input"
        }
    }

    public var displayName: String {
        switch self {
        case .power:      return "Power (电源)"
        case .up:         return "Up (上)"
        case .down:       return "Down (下)"
        case .left:       return "Left (左)"
        case .right:      return "Right (右)"
        case .ok:         return "OK (确认)"
        case .mute:       return "Mute (静音)"
        case .voice:      return "Voice (语音)"
        case .home:       return "Home (主页)"
        case .back:       return "Back (返回)"
        case .volumeUp:   return "Volume+ (音量+)"
        case .volumeDown: return "Volume- (音量-)"
        case .youtube:    return "YouTube"
        case .netflix:    return "Netflix"
        case .input:      return "Input (输入源)"
        }
    }
}
