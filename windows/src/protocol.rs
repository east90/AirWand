use windows::core::GUID;

/// Google Android TV Remote (G9N9N) BLE GATT UUIDs
pub const ATV_SERVICE_UUID: GUID = GUID::from_u128(0xAB5E0001_5A21_4F05_BC7D_AF01F617B664);
pub const ATV_TX_UUID: GUID = GUID::from_u128(0xAB5E0002_5A21_4F05_BC7D_AF01F617B664);
pub const ATV_RX_UUID: GUID = GUID::from_u128(0xAB5E0003_5A21_4F05_BC7D_AF01F617B664);
pub const ATV_CTL_UUID: GUID = GUID::from_u128(0xAB5E0004_5A21_4F05_BC7D_AF01F617B664);

/// ATV Control Commands (Remote -> Host)
pub const CMD_AUDIO_STOP: u8 = 0x00;
pub const CMD_AUDIO_START: u8 = 0x04;
pub const CMD_MIC_OPEN_ERR: u8 = 0x07;
pub const CMD_SEARCH: u8 = 0x08;
pub const CMD_AUDIO_SYNC: u8 = 0x0A;
pub const CMD_CAPS_RESP: u8 = 0x0B;

/// Host -> Remote ATVV v1.0 command packets (verified identical to macOS AirWand)
pub fn build_get_caps(tap_to_talk: bool) -> Vec<u8> {
    // 6-byte ATVV v1.0 GET_CAPS: version 1.0 (01 00), codecs 8k|16k (00 03),
    // interaction mode: 0x01 = PTT/Tap-to-Talk, 0x03 = HTT/Hold-to-Talk
    let mode: u8 = if tap_to_talk { 0x01 } else { 0x03 };
    vec![0x0A, 0x01, 0x00, 0x00, 0x03, mode]
}

pub fn build_mic_open() -> Vec<u8> {
    // ATVV v1.0 MIC_OPEN payload: [0x0C, 0x00] (standard capture mode)
    vec![0x0C, 0x00]
}

pub fn build_mic_close(stream_id: u8) -> Vec<u8> {
    vec![0x0D, stream_id]
}

pub fn build_mic_extend() -> Vec<u8> {
    vec![0x0E]
}

/// G9N9N physical buttons
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum G9N9NButton {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Voice,
    Back,
    Home,
    Mute,
    VolumeUp,
    VolumeDown,
    YouTube,
    Netflix,
    Power,
    Input,
}

impl G9N9NButton {
    pub fn config_key(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Ok => "ok",
            Self::Voice => "voice",
            Self::Back => "back",
            Self::Home => "home",
            Self::Mute => "mute",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::YouTube => "youtube",
            Self::Netflix => "netflix",
            Self::Power => "power",
            Self::Input => "input",
        }
    }

    pub fn from_hid_usage(usage: u16) -> Option<Self> {
        match usage {
            0x0042 => Some(Self::Up),
            0x0043 => Some(Self::Down),
            0x0044 => Some(Self::Left),
            0x0045 => Some(Self::Right),
            0x0041 => Some(Self::Ok),
            0x0221 => Some(Self::Voice),
            0x0224 => Some(Self::Back),
            0x0223 => Some(Self::Home),
            0x00E2 => Some(Self::Mute),
            0x00E9 => Some(Self::VolumeUp),
            0x00EA => Some(Self::VolumeDown),
            // G9N9N firmware 26.x Consumer Control usages verified via HidP_GetButtonCaps
            0x0077 | 0x0079 => Some(Self::YouTube),
            0x0078 | 0x007A => Some(Self::Netflix),
            0x019E | 0x0030 => Some(Self::Power),
            0x0089 | 0x01BB | 0x006A | 0x01B8 => Some(Self::Input),
            _ => None,
        }
    }

    pub fn from_vkey(vkey: u16) -> Option<Self> {
        match vkey {
            0x26 => Some(Self::Up),       // VK_UP
            0x28 => Some(Self::Down),     // VK_DOWN
            0x25 => Some(Self::Left),     // VK_LEFT
            0x27 => Some(Self::Right),    // VK_RIGHT
            0x0D => Some(Self::Ok),       // VK_RETURN
            0x1B | 0xA6 => Some(Self::Back), // VK_ESCAPE / VK_BROWSER_BACK
            0xAC => Some(Self::Home),     // VK_BROWSER_HOME
            0xAD => Some(Self::Mute),     // VK_VOLUME_MUTE
            0xAF => Some(Self::VolumeUp), // VK_VOLUME_UP
            0xAE => Some(Self::VolumeDown), // VK_VOLUME_DOWN
            _ => None,
        }
    }
}

/// Raw IMA-ADPCM Decoder (high nibble first, continuous stream — exact match to macOS AirWand)
pub struct ImaAdpcmDecoder {
    predictor: i32,
    step_index: i32,
}

const INDEX_TABLE: [i32; 16] = [
    -1, -1, -1, -1, 2, 4, 6, 8,
    -1, -1, -1, -1, 2, 4, 6, 8,
];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
    19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
    50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
    130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
    337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
    5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
    15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

impl ImaAdpcmDecoder {
    pub fn new() -> Self {
        Self {
            predictor: 0,
            step_index: 0,
        }
    }

    pub fn reset(&mut self) {
        self.predictor = 0;
        self.step_index = 0;
    }

    pub fn state(&self) -> (i32, i32) {
        (self.predictor, self.step_index)
    }

    /// Decode raw continuous ATVV v1.0 IMA-ADPCM packet (high nibble first)
    pub fn decode_raw(&mut self, data: &[u8]) -> Vec<i16> {
        let mut out = Vec::with_capacity(data.len() * 2);
        for &byte in data {
            let hi = (byte >> 4) & 0x0F;
            let lo = byte & 0x0F;
            out.push(self.decode_nibble(hi));
            out.push(self.decode_nibble(lo));
        }
        out
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut diff = step >> 3;
        if (nibble & 1) != 0 {
            diff += step >> 2;
        }
        if (nibble & 2) != 0 {
            diff += step >> 1;
        }
        if (nibble & 4) != 0 {
            diff += step;
        }
        if (nibble & 8) != 0 {
            self.predictor -= diff;
        } else {
            self.predictor += diff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        self.predictor as i16
    }
}
