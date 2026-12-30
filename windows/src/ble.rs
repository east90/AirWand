use std::collections::{HashSet, VecDeque};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{GUID, HSTRING, IInspectable};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCharacteristicProperties,
    GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus,
    GattValueChangedEventArgs, GattWriteOption,
};
use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::audio::{WasapiAudioEngine, WindowsMicSwitcher};
use crate::config::BridgeConfig;
use crate::input;
use crate::logger;
use crate::protocol::{
    build_get_caps, build_mic_close, build_mic_extend, build_mic_open, ImaAdpcmDecoder,
    ATV_CTL_UUID, ATV_RX_UUID, ATV_SERVICE_UUID, ATV_TX_UUID, CMD_AUDIO_START, CMD_AUDIO_STOP,
    CMD_AUDIO_SYNC, CMD_CAPS_RESP, CMD_MIC_OPEN_ERR, CMD_SEARCH,
};

pub struct BleBridgeState {
    pub status_text: Mutex<String>,
    pub is_connected: AtomicBool,
    pub is_streaming_voice: AtomicBool,
    pub is_bridge_enabled: AtomicBool,
    pub tap_caps_dirty: AtomicBool,
    pub pressed_buttons: Mutex<HashSet<&'static str>>,
    pub last_button_text: Mutex<String>,
    pub voice_levels: Mutex<VecDeque<f32>>,
    pub last_voice_info: Mutex<String>,
    pub event_logs: Mutex<VecDeque<String>>,
    pub ui_version: AtomicU64,
}

impl BleBridgeState {
    pub fn new() -> Arc<Self> {
        let mut levels = VecDeque::with_capacity(28);
        for _ in 0..28 {
            levels.push_back(0.0);
        }
        Arc::new(Self {
            status_text: Mutex::new("等待遥控器连接...".into()),
            is_connected: AtomicBool::new(false),
            is_streaming_voice: AtomicBool::new(false),
            is_bridge_enabled: AtomicBool::new(true),
            tap_caps_dirty: AtomicBool::new(false),
            pressed_buttons: Mutex::new(HashSet::new()),
            last_button_text: Mutex::new("等待按键...".into()),
            voice_levels: Mutex::new(levels),
            last_voice_info: Mutex::new("按住遥控器「语音键」说一句话试试".into()),
            event_logs: Mutex::new(VecDeque::with_capacity(64)),
            ui_version: AtomicU64::new(1),
        })
    }

    pub fn bump(&self) {
        self.ui_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_status(&self, text: &str, connected: bool) {
        self.is_connected.store(connected, Ordering::SeqCst);
        if let Ok(mut s) = self.status_text.lock() {
            *s = text.to_string();
        }
        self.push_log(text);
        self.bump();
    }

    pub fn get_status(&self) -> String {
        self.status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "未知状态".into())
    }

    pub fn record_button(&self, key: &'static str, pressed: bool, action_desc: &str) {
        if let Ok(mut set) = self.pressed_buttons.lock() {
            if pressed {
                set.insert(key);
            } else {
                set.remove(key);
            }
        }
        if pressed {
            let line = format!("{}  ->  {}", key, action_desc);
            if let Ok(mut last) = self.last_button_text.lock() {
                *last = line.clone();
            }
            self.push_log(&format!("按键按下: {}", line));
        }
        self.bump();
    }

    pub fn push_voice_level(&self, level: f32) {
        if let Ok(mut q) = self.voice_levels.lock() {
            if q.len() >= 28 {
                q.pop_front();
            }
            q.push_back(level.clamp(0.0, 1.0));
        }
        self.bump();
    }

    pub fn reset_voice_levels(&self) {
        if let Ok(mut q) = self.voice_levels.lock() {
            q.clear();
            for _ in 0..28 {
                q.push_back(0.0);
            }
        }
        self.bump();
    }

    pub fn set_voice_info(&self, info: &str) {
        if let Ok(mut s) = self.last_voice_info.lock() {
            *s = info.to_string();
        }
        self.bump();
    }

    pub fn push_log(&self, msg: &str) {
        if let Ok(mut logs) = self.event_logs.lock() {
            if logs.len() >= 60 {
                logs.pop_back();
            }
            logs.push_front(msg.to_string());
        }
        self.bump();
    }

    pub fn clear_logs(&self) {
        if let Ok(mut logs) = self.event_logs.lock() {
            logs.clear();
        }
        self.bump();
    }
}

pub fn start_ble_worker(
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    state: Arc<BleBridgeState>,
    running: Arc<AtomicBool>,
) {
    thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mic_switcher = Arc::new(WindowsMicSwitcher::new());

        while running.load(Ordering::SeqCst) {
            state.set_status("正在查找已配对的 G9N9N 遥控器...", false);
            match find_g9n9n_device_id() {
                Some((id, name)) => {
                    logger::log_line(&format!("[BLE] Found paired remote: {} ({})", name, id));
                    state.set_status(&format!("正在连接 {}...", name), false);
                    run_device_session(
                        &id,
                        &name,
                        Arc::clone(&config),
                        Arc::clone(&audio),
                        Arc::clone(&mic_switcher),
                        Arc::clone(&state),
                        Arc::clone(&running),
                    );
                }
                None => {
                    state.set_status("未找到遥控器（请先在 Windows 蓝牙中配对）", false);
                }
            }

            for _ in 0..30 {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        CoUninitialize();
    });
}

fn find_g9n9n_device_id() -> Option<(String, String)> {
    let selector = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).ok()?;
    let devices = DeviceInformation::FindAllAsyncAqsFilter(&selector).ok()?.get().ok()?;
    let count = devices.Size().unwrap_or(0);

    for i in 0..count {
        if let Ok(info) = devices.GetAt(i) {
            let name = info.Name().map(|s| s.to_string()).unwrap_or_default();
            let lower = name.to_lowercase();
            if lower.contains("chromecast")
                || lower.contains("g9n9n")
                || lower.contains("google")
                || lower.contains("atv")
                || lower.contains("remote")
            {
                if let Ok(id) = info.Id() {
                    return Some((id.to_string(), name));
                }
            }
        }
    }
    None
}

fn read_buffer_bytes(args: &GattValueChangedEventArgs) -> Option<Vec<u8>> {
    let buf = args.CharacteristicValue().ok()?;
    let len = buf.Length().ok()? as usize;
    if len == 0 {
        return None;
    }
    let reader = DataReader::FromBuffer(&buf).ok()?;
    let mut data = vec![0u8; len];
    reader.ReadBytes(&mut data).ok()?;
    Some(data)
}

fn write_gatt(ch: &GattCharacteristic, payload: &[u8]) -> bool {
    let props = ch.CharacteristicProperties().unwrap_or(GattCharacteristicProperties(0));
    let prefer_no_resp = (props.0 & GattCharacteristicProperties::WriteWithoutResponse.0) != 0;
    let first_opt = if prefer_no_resp {
        GattWriteOption::WriteWithoutResponse
    } else {
        GattWriteOption::WriteWithResponse
    };
    let fallback_opt = if prefer_no_resp {
        GattWriteOption::WriteWithResponse
    } else {
        GattWriteOption::WriteWithoutResponse
    };

    for opt in [first_opt, fallback_opt] {
        if let Ok(writer) = DataWriter::new() {
            if writer.WriteBytes(payload).is_ok() {
                if let Ok(buf) = writer.DetachBuffer() {
                    if let Ok(op) = ch.WriteValueWithOptionAsync(&buf, opt) {
                        if let Ok(status) = op.get() {
                            if status == GattCommunicationStatus::Success {
                                return true;
                            }
                            logger::log_line(&format!("[BLE] Write {:?} status={:?}", opt, status));
                        }
                    }
                }
            }
        }
    }
    false
}

fn read_device_info_summary(device: &BluetoothLEDevice) -> String {
    let dis_svc_uuid = GUID::from_u128(0x0000180A_0000_1000_8000_00805F9B34FB);
    let read_ascii = |ch: &GattCharacteristic| -> Option<String> {
        let rr = ch.ReadValueAsync().ok()?.get().ok()?;
        if rr.Status().ok() != Some(GattCommunicationStatus::Success) {
            return None;
        }
        let buf = rr.Value().ok()?;
        let len = buf.Length().ok()? as usize;
        if len == 0 || len > 128 {
            return None;
        }
        let reader = DataReader::FromBuffer(&buf).ok()?;
        let mut data = vec![0u8; len];
        reader.ReadBytes(&mut data).ok()?;
        Some(String::from_utf8_lossy(&data).trim_matches('\0').trim().to_string())
    };
    let Ok(op) = device.GetGattServicesForUuidAsync(dis_svc_uuid) else { return String::new() };
    let Ok(res) = op.get() else { return String::new() };
    let Ok(svcs) = res.Services() else { return String::new() };
    if svcs.Size().unwrap_or(0) == 0 {
        return String::new();
    }
    let Ok(svc) = svcs.GetAt(0) else { return String::new() };
    let mut parts = Vec::new();
    if let Ok(ch_res) = svc.GetCharacteristicsAsync().and_then(|o| o.get()) {
        if let Ok(chars) = ch_res.Characteristics() {
            let uuid_model = GUID::from_u128(0x00002A24_0000_1000_8000_00805F9B34FB);
            let uuid_fw = GUID::from_u128(0x00002A26_0000_1000_8000_00805F9B34FB);
            let uuid_sw = GUID::from_u128(0x00002A28_0000_1000_8000_00805F9B34FB);
            let uuid_mfg = GUID::from_u128(0x00002A29_0000_1000_8000_00805F9B34FB);
            for i in 0..chars.Size().unwrap_or(0) {
                if let Ok(ch) = chars.GetAt(i) {
                    if let Ok(u) = ch.Uuid() {
                        let label = if u == uuid_mfg {
                            Some("mfg")
                        } else if u == uuid_model {
                            Some("model")
                        } else if u == uuid_fw {
                            Some("fw")
                        } else if u == uuid_sw {
                            Some("sw")
                        } else {
                            None
                        };
                        if let Some(k) = label {
                            if let Some(v) = read_ascii(&ch) {
                                parts.push(format!("{}={}", k, v));
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = svc.Close();
    parts.join(", ")
}

fn read_battery_level(device: &BluetoothLEDevice) -> Option<u8> {
    let bat_svc_uuid = GUID::from_u128(0x0000180F_0000_1000_8000_00805F9B34FB);
    let bat_lvl_uuid = GUID::from_u128(0x00002A19_0000_1000_8000_00805F9B34FB);
    let res = device.GetGattServicesForUuidAsync(bat_svc_uuid).ok()?.get().ok()?;
    let svcs = res.Services().ok()?;
    if svcs.Size().unwrap_or(0) == 0 {
        return None;
    }
    let svc = svcs.GetAt(0).ok()?;
    let ch_res = svc.GetCharacteristicsForUuidAsync(bat_lvl_uuid).ok()?.get().ok()?;
    let chars = ch_res.Characteristics().ok()?;
    let mut pct = None;
    if chars.Size().unwrap_or(0) > 0 {
        if let Ok(ch) = chars.GetAt(0) {
            if let Ok(rr) = ch.ReadValueAsync().and_then(|op| op.get()) {
                if rr.Status().ok() == Some(GattCommunicationStatus::Success) {
                    if let Ok(buf) = rr.Value() {
                        if buf.Length().unwrap_or(0) >= 1 {
                            if let Ok(reader) = DataReader::FromBuffer(&buf) {
                                if let Ok(b) = reader.ReadByte() {
                                    pct = Some(b);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = svc.Close();
    pct
}

fn enable_notify(ch: &GattCharacteristic) -> bool {
    if let Ok(op) = ch.WriteClientCharacteristicConfigurationDescriptorAsync(
        GattClientCharacteristicConfigurationDescriptorValue::Notify,
    ) {
        if let Ok(status) = op.get() {
            return status == GattCommunicationStatus::Success;
        }
    }
    false
}

fn run_device_session(
    device_id: &str,
    device_name: &str,
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    mic_switcher: Arc<WindowsMicSwitcher>,
    state: Arc<BleBridgeState>,
    running: Arc<AtomicBool>,
) {
    logger::log_line("[BLE] Opening BluetoothLEDevice...");
    let Ok(op) = BluetoothLEDevice::FromIdAsync(&HSTRING::from(device_id)) else {
        logger::log_line("[BLE] FromIdAsync call failed");
        return;
    };
    let Ok(device) = op.get() else {
        logger::log_line("[BLE] FromIdAsync.get() failed");
        return;
    };

    logger::log_line(&format!(
        "[BLE] Device opened (status={:?}), discovering ATV service...",
        device.ConnectionStatus().ok()
    ));
    let services_res = device
        .GetGattServicesForUuidAsync(ATV_SERVICE_UUID)
        .ok()
        .and_then(|op| op.get().ok());
    let Some(services_res) = services_res else {
        logger::log_line("[BLE] GetGattServicesForUuidAsync failed");
        let _ = device.Close();
        return;
    };
    if services_res.Status().ok() != Some(GattCommunicationStatus::Success) {
        logger::log_line(&format!(
            "[BLE] Failed to discover ATV Voice service: {:?} (device may be asleep)",
            services_res.Status().ok()
        ));
        let _ = device.Close();
        return;
    }
    let Ok(services) = services_res.Services() else {
        let _ = device.Close();
        return;
    };
    if services.Size().unwrap_or(0) == 0 {
        logger::log_line("[BLE] ATV Voice service not found on device");
        let _ = device.Close();
        return;
    }
    let Ok(atv_service) = services.GetAt(0) else {
        let _ = device.Close();
        return;
    };
    let chars_res = atv_service
        .GetCharacteristicsAsync()
        .ok()
        .and_then(|op| op.get().ok());
    let Some(chars_res) = chars_res else {
        logger::log_line("[BLE] GetCharacteristicsAsync failed");
        let _ = atv_service.Close();
        let _ = device.Close();
        return;
    };
    if chars_res.Status().ok() != Some(GattCommunicationStatus::Success) {
        logger::log_line(&format!(
            "[BLE] Failed to read ATV characteristics: {:?} (another AirWand instance may hold the service)",
            chars_res.Status().ok()
        ));
        let _ = atv_service.Close();
        let _ = device.Close();
        return;
    }
    let Ok(chars) = chars_res.Characteristics() else {
        let _ = atv_service.Close();
        let _ = device.Close();
        return;
    };

    let mut tx_char: Option<GattCharacteristic> = None;
    let mut rx_char: Option<GattCharacteristic> = None;
    let mut ctl_char: Option<GattCharacteristic> = None;

    for i in 0..chars.Size().unwrap_or(0) {
        if let Ok(c) = chars.GetAt(i) {
            if let Ok(uuid) = c.Uuid() {
                if uuid == ATV_TX_UUID {
                    tx_char = Some(c);
                } else if uuid == ATV_RX_UUID {
                    rx_char = Some(c);
                } else if uuid == ATV_CTL_UUID {
                    ctl_char = Some(c);
                }
            }
        }
    }

    let (Some(tx), Some(rx), Some(ctl)) = (tx_char, rx_char, ctl_char) else {
        logger::log_line("[BLE] ATV characteristics incomplete");
        let _ = atv_service.Close();
        let _ = device.Close();
        return;
    };

    let disconnected_flag = Arc::new(AtomicBool::new(false));
    let disc_cb = Arc::clone(&disconnected_flag);
    let conn_token = device.ConnectionStatusChanged(
        &TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |sender, _| {
            if let Some(dev) = sender {
                if dev.ConnectionStatus().ok() != Some(BluetoothConnectionStatus::Connected) {
                    disc_cb.store(true, Ordering::SeqCst);
                }
            }
            Ok(())
        }),
    );

    let decoder = Arc::new(Mutex::new(ImaAdpcmDecoder::new()));
    let audio_active = Arc::new(AtomicBool::new(false));
    let stream_id = Arc::new(Mutex::new(0u8));
    let voice_packets = Arc::new(AtomicU64::new(0));
    let voice_peak = Arc::new(Mutex::new(0i32));
    let voice_started_at = Arc::new(Mutex::new(Instant::now()));

    // Subscribe to RX (Raw continuous ATVV v1.0 ADPCM audio packets)
    let dec_rx = Arc::clone(&decoder);
    let audio_rx = Arc::clone(&audio);
    let state_rx = Arc::clone(&state);
    let pkts_rx = Arc::clone(&voice_packets);
    let peak_rx = Arc::clone(&voice_peak);
    let rx_token = rx.ValueChanged(&TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(
        move |_sender, args| {
            if let Some(args) = args {
                if let Some(chunk) = read_buffer_bytes(args) {
                    if let Ok(mut d) = dec_rx.lock() {
                        let pcm = d.decode_raw(&chunk);
                        if !pcm.is_empty() {
                            audio_rx.enqueue_pcm(&pcm);
                            pkts_rx.fetch_add(1, Ordering::Relaxed);
                            let mut sum_sq: f64 = 0.0;
                            let mut local_peak = 0i32;
                            for &s in &pcm {
                                let a = (s as i32).abs();
                                if a > local_peak { local_peak = a; }
                                let f = s as f64 / 32768.0;
                                sum_sq += f * f;
                            }
                            if let Ok(mut p) = peak_rx.lock() {
                                if local_peak > *p { *p = local_peak; }
                            }
                            let rms = (sum_sq / pcm.len() as f64).sqrt() as f32;
                            state_rx.push_voice_level((rms * 4.5).min(1.0));
                        }
                    }
                }
            }
            Ok(())
        },
    ));

    // Subscribe to CTL (ATV Control Commands: CAPS_RESP / START_SEARCH / AUDIO_START / AUDIO_STOP)
    let tx_ctl = tx.clone();
    let cfg_ctl = Arc::clone(&config);
    let audio_ctl = Arc::clone(&audio);
    let mic_ctl = Arc::clone(&mic_switcher);
    let dec_ctl = Arc::clone(&decoder);
    let active_ctl = Arc::clone(&audio_active);
    let sid_ctl = Arc::clone(&stream_id);
    let state_ctl = Arc::clone(&state);
    let pkts_ctl = Arc::clone(&voice_packets);
    let peak_ctl = Arc::clone(&voice_peak);
    let start_ctl = Arc::clone(&voice_started_at);

    let ctl_token = ctl.ValueChanged(&TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(
        move |_sender, args| {
            if let Some(args) = args {
                if let Some(data) = read_buffer_bytes(args) {
                    if data.is_empty() {
                        return Ok(());
                    }
                    let cmd = data[0];
                    let hex: String = data.iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" ");
                    logger::log_line(&format!("[ATV CTL] len={} hex={}", data.len(), hex));
                    match cmd {
                        CMD_CAPS_RESP => {
                            if data.len() >= 5 {
                                let codecs = u16::from_be_bytes([data[3], data[4]]);
                                let rate = if (codecs & 0x0002) != 0 { 16000.0 } else { 8000.0 };
                                audio_ctl.set_input_sample_rate(rate);
                                state_ctl.push_log(&format!("ATVV 握手就绪 ({}Hz)", rate as u32));
                            }
                        }
                        CMD_SEARCH | CMD_AUDIO_START => {
                            if cmd == CMD_AUDIO_START && data.len() >= 4 {
                                if let Ok(mut sid) = sid_ctl.lock() {
                                    *sid = data[3];
                                }
                                let rate = if data[2] == 0x01 { 8000.0 } else { 16000.0 };
                                audio_ctl.set_input_sample_rate(rate);
                            }
                            let is_tap = cfg_ctl.lock().map(|c| c.tap_to_talk).unwrap_or(false);
                            let elapsed_ms = start_ctl
                                .lock()
                                .map(|t| t.elapsed().as_millis())
                                .unwrap_or(0);

                            // On G9N9N firmware 26.x, pressing Voice sends 0x04 (AUDIO_START) first and
                            // 0x08 (CMD_SEARCH) ~10-50ms later on the SAME press. Only treat a second
                            // press (>500ms later) as a Tap-to-Talk stop toggle!
                            if is_tap && active_ctl.load(Ordering::SeqCst) {
                                if elapsed_ms >= 500 {
                                    if active_ctl.swap(false, Ordering::SeqCst) {
                                        logger::log_line("[ATV] Tap-to-Talk 2nd press -> MIC_CLOSE");
                                        let sid = sid_ctl.lock().map(|s| *s).unwrap_or(0);
                                        write_gatt(&tx_ctl, &build_mic_close(sid));
                                        finish_voice_session(&state_ctl, &cfg_ctl, &mic_ctl, &pkts_ctl, &peak_ctl, &start_ctl);
                                    }
                                }
                            } else if !active_ctl.swap(true, Ordering::SeqCst) {
                                logger::log_line("[ATV] Voice START");
                                state_ctl.is_streaming_voice.store(true, Ordering::SeqCst);
                                state_ctl.record_button("voice", true, "voice");
                                state_ctl.set_voice_info("正在接收语音 (16kHz IMA-ADPCM)...");
                                pkts_ctl.store(0, Ordering::Relaxed);
                                if let Ok(mut p) = peak_ctl.lock() { *p = 0; }
                                if let Ok(mut t) = start_ctl.lock() { *t = Instant::now(); }
                                audio_ctl.clear_ring();
                                if let Ok(mut d) = dec_ctl.lock() {
                                    d.reset();
                                }
                                if cmd == CMD_SEARCH {
                                    write_gatt(&tx_ctl, &build_mic_open());
                                }

                                // Spawn MIC_EXTEND keepalive + 3s no-audio watchdog + 60s max-session safety watchdog
                                let tx_ext = tx_ctl.clone();
                                let active_ext = Arc::clone(&active_ctl);
                                let pkts_wd = Arc::clone(&pkts_ctl);
                                let state_wd = Arc::clone(&state_ctl);
                                let cfg_wd = Arc::clone(&cfg_ctl);
                                let mic_wd = Arc::clone(&mic_ctl);
                                let peak_wd = Arc::clone(&peak_ctl);
                                let start_wd = Arc::clone(&start_ctl);
                                thread::spawn(move || {
                                    let session_start = Instant::now();
                                    // 3.0s watchdog: if remote sent 0 audio packets, auto-cancel cleanly
                                    for _ in 0..30 {
                                        if !active_ext.load(Ordering::SeqCst) { return; }
                                        thread::sleep(Duration::from_millis(100));
                                    }
                                    if active_ext.load(Ordering::SeqCst) && pkts_wd.load(Ordering::Relaxed) == 0 {
                                        logger::log_line("[ATV] Watchdog: 0 audio packets in 3s -> auto-stop");
                                        if active_ext.swap(false, Ordering::SeqCst) {
                                            finish_voice_session(&state_wd, &cfg_wd, &mic_wd, &pkts_wd, &peak_wd, &start_wd);
                                        }
                                        return;
                                    }
                                    // Keepalive MIC_EXTEND every 8s while speaking (max 60s safety cap)
                                    while active_ext.load(Ordering::SeqCst) {
                                        for _ in 0..80 {
                                            if !active_ext.load(Ordering::SeqCst) { return; }
                                            if session_start.elapsed() >= Duration::from_secs(60) {
                                                logger::log_line("[ATV] Safety cap 60s reached -> auto-stop");
                                                if active_ext.swap(false, Ordering::SeqCst) {
                                                    finish_voice_session(&state_wd, &cfg_wd, &mic_wd, &pkts_wd, &peak_wd, &start_wd);
                                                }
                                                return;
                                            }
                                            thread::sleep(Duration::from_millis(100));
                                        }
                                        if active_ext.load(Ordering::SeqCst) {
                                            write_gatt(&tx_ext, &build_mic_extend());
                                        }
                                    }
                                });

                                let (auto_switch, virt_mic, voice_mode) = cfg_ctl
                                    .lock()
                                    .map(|c| (c.auto_switch_mic, c.virtual_mic_device.clone(), c.voice_mode.clone()))
                                    .unwrap_or((true, "CABLE Output".into(), "win_h".into()));

                                let mic_sw = Arc::clone(&mic_ctl);
                                thread::spawn(move || {
                                    if auto_switch {
                                        mic_sw.switch_to_substring(&virt_mic);
                                        thread::sleep(Duration::from_millis(60));
                                    }
                                    input::trigger_voice_dictation(&voice_mode, true);
                                });
                            }
                        }
                        CMD_AUDIO_STOP | CMD_MIC_OPEN_ERR => {
                            let is_tap = cfg_ctl.lock().map(|c| c.tap_to_talk).unwrap_or(false);
                            if cmd == CMD_MIC_OPEN_ERR {
                                logger::log_line("[ATV] MIC_OPEN_ERROR: remote firmware rejected host-initiated mic open");
                                state_ctl.push_log("固件拒绝免提开麦，请关闭「点按免提模式」改为按住说话");
                            }
                            if cmd == CMD_AUDIO_STOP && is_tap && active_ctl.load(Ordering::SeqCst) {
                                logger::log_line("[ATV] AUDIO_STOP ignored in Tap-to-Talk -> re-opening mic");
                                write_gatt(&tx_ctl, &build_mic_open());
                            } else if active_ctl.swap(false, Ordering::SeqCst) {
                                logger::log_line("[ATV] Voice STOP");
                                finish_voice_session(&state_ctl, &cfg_ctl, &mic_ctl, &pkts_ctl, &peak_ctl, &start_ctl);
                            }
                        }
                        CMD_AUDIO_SYNC => {
                            if data.len() >= 7 {
                                let frame_num = u16::from_be_bytes([data[2], data[3]]);
                                if frame_num == 16 {
                                    let r_pred = i16::from_le_bytes([data[4], data[5]]);
                                    let r_idx = data[6];
                                    let (d_pred, d_idx) = dec_ctl
                                        .lock()
                                        .map(|d| d.state())
                                        .unwrap_or((0, 0));
                                    logger::log_line(&format!(
                                        "[ATV] AUDIO_SYNC #16 (pkt={}): decoder=({},{}) vs remote=({},{})",
                                        pkts_ctl.load(Ordering::Relaxed),
                                        d_pred,
                                        d_idx,
                                        r_pred,
                                        r_idx
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        },
    ));

    logger::log_line("[BLE] Subscribing to ATV RX/CTL notifications...");
    let rx_ok = enable_notify(&rx);
    let ctl_ok = enable_notify(&ctl);
    if !rx_ok || !ctl_ok {
        logger::log_line(&format!(
            "[BLE] Failed to subscribe to ATV RX/CTL notifications (rx={}, ctl={})",
            rx_ok, ctl_ok
        ));
        if let Ok(t) = rx_token {
            let _ = rx.RemoveValueChanged(t);
        }
        if let Ok(t) = ctl_token {
            let _ = ctl.RemoveValueChanged(t);
        }
        if let Ok(t) = conn_token {
            let _ = device.RemoveConnectionStatusChanged(t);
        }
        let _ = atv_service.Close();
        let _ = device.Close();
        return;
    }

    // Send 6-byte ATVV v1.0 GET_CAPS handshake (exact match to macOS!)
    state.tap_caps_dirty.store(false, Ordering::SeqCst);
    let is_tap = config.lock().map(|c| c.tap_to_talk).unwrap_or(false);
    let caps_ok = write_gatt(&tx, &build_get_caps(is_tap));
    let battery_str = read_battery_level(&device)
        .map(|b| format!(" (电量 {}%)", b))
        .unwrap_or_default();
    let dis_info = read_device_info_summary(&device);
    if !dis_info.is_empty() {
        logger::log_line(&format!("[BLE] Device Info: {}", dis_info));
    }
    logger::log_line(&format!(
        "[BLE] Connected & GET_CAPS (tap={}) ok={} -> {}{}",
        is_tap, caps_ok, device_name, battery_str
    ));
    state.set_status(&format!("已连接 {}{}", device_name, battery_str), true);
    state.push_log(if caps_ok { "已发送 ATVV GET_CAPS 握手" } else { "发送 GET_CAPS 失败（请检查蓝牙连接）" });

    while running.load(Ordering::SeqCst) {
        if disconnected_flag.load(Ordering::SeqCst)
            || device.ConnectionStatus().unwrap_or(BluetoothConnectionStatus::Disconnected)
                != BluetoothConnectionStatus::Connected
        {
            logger::log_line("[BLE] Remote disconnected or entered sleep; will auto-reconnect");
            break;
        }
        // Re-send GET_CAPS live whenever user toggles Tap-to-Talk in GUI or Tray
        if state.tap_caps_dirty.swap(false, Ordering::SeqCst) {
            let next_tap = config.lock().map(|c| c.tap_to_talk).unwrap_or(false);
            let ok = write_gatt(&tx, &build_get_caps(next_tap));
            logger::log_line(&format!("[BLE] Re-sent GET_CAPS (tap={}) ok={}", next_tap, ok));
            state.push_log(if next_tap { "已切换为点按免提模式 (PTT)" } else { "已切换为按住说话模式 (HTT)" });
        }
        thread::sleep(Duration::from_millis(250));
    }

    if audio_active.swap(false, Ordering::SeqCst) {
        finish_voice_session(&state, &config, &mic_switcher, &voice_packets, &voice_peak, &voice_started_at);
    }
    input::release_all_modifiers();
    if let Ok(t) = rx_token {
        let _ = rx.RemoveValueChanged(t);
    }
    if let Ok(t) = ctl_token {
        let _ = ctl.RemoveValueChanged(t);
    }
    if let Ok(t) = conn_token {
        let _ = device.RemoveConnectionStatusChanged(t);
    }
    let _ = atv_service.Close();
    let _ = device.Close();
    state.set_status("遥控器已休眠/断开，等待重连...", false);
}

fn finish_voice_session(
    state: &Arc<BleBridgeState>,
    config: &Arc<Mutex<BridgeConfig>>,
    mic_switcher: &Arc<WindowsMicSwitcher>,
    pkts: &Arc<AtomicU64>,
    peak: &Arc<Mutex<i32>>,
    started: &Arc<Mutex<Instant>>,
) {
    state.is_streaming_voice.store(false, Ordering::SeqCst);
    state.record_button("voice", false, "voice");
    state.reset_voice_levels();
    let p_count = pkts.load(Ordering::Relaxed);
    let peak_pct = peak.lock().map(|p| (*p as f32 / 327.68) as i32).unwrap_or(0);
    let dur = started.lock().map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
    let summary = format!("已录制 {:.2} 秒（{} 包，峰值 {}%）", dur, p_count, peak_pct);
    logger::log_line(&format!("[ATV] Session summary: {}", summary));
    state.set_voice_info(&summary);
    state.push_log(&format!("语音结束: {}", summary));

    let (auto_switch, voice_mode) = config
        .lock()
        .map(|c| (c.auto_switch_mic, c.voice_mode.clone()))
        .unwrap_or((true, "win_h".into()));

    let mic_sw = Arc::clone(mic_switcher);
    thread::spawn(move || {
        // Wait ~180ms so the decoded PCM tail still in the WASAPI ring buffer finishes playing into CABLE Input
        thread::sleep(Duration::from_millis(180));
        input::trigger_voice_dictation(&voice_mode, false);
        if auto_switch {
            thread::sleep(Duration::from_millis(550));
            mic_sw.restore_previous();
        }
    });
}
