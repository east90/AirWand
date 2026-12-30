use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;

use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, ERole, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

use crate::logger;

/// Shared ring buffer between BLE audio decoder and WASAPI render thread
pub struct WasapiAudioEngine {
    target_substring: Mutex<String>,
    gain: Mutex<f32>,
    input_sample_rate: Mutex<f64>,
    output_sample_rate: AtomicU32,
    resample_state: Mutex<(f32, f64)>, // (last_input_sample, phase)
    ring: Arc<Mutex<VecDeque<f32>>>,
    running: Arc<AtomicBool>,
    connected_device_name: Arc<Mutex<Option<String>>>,
}

impl WasapiAudioEngine {
    pub fn new(target_substring: String, gain: f32) -> Arc<Self> {
        let engine = Arc::new(Self {
            target_substring: Mutex::new(target_substring),
            gain: Mutex::new(gain),
            input_sample_rate: Mutex::new(16000.0),
            output_sample_rate: AtomicU32::new(48000),
            resample_state: Mutex::new((0.0, 0.0)),
            ring: Arc::new(Mutex::new(VecDeque::with_capacity(48000 * 4))),
            running: Arc::new(AtomicBool::new(true)),
            connected_device_name: Arc::new(Mutex::new(None)),
        });
        Self::spawn_render_thread(Arc::clone(&engine));
        engine
    }

    pub fn connected_device_label(&self) -> String {
        self.connected_device_name
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "未检测到 VB-Cable (CABLE Input)".into())
    }

    pub fn set_input_sample_rate(&self, rate: f64) {
        if let Ok(mut r) = self.input_sample_rate.lock() {
            *r = rate;
        }
    }

    #[allow(dead_code)]
    pub fn update_config(&self, target_substring: String, gain: f32) {
        if let Ok(mut t) = self.target_substring.lock() {
            *t = target_substring;
        }
        if let Ok(mut g) = self.gain.lock() {
            *g = gain;
        }
    }

    pub fn clear_ring(&self) {
        if let Ok(mut ring) = self.ring.lock() {
            ring.clear();
        }
        if let Ok(mut st) = self.resample_state.lock() {
            *st = (0.0, 0.0);
        }
    }

    /// Push decoded mono Int16 PCM samples into the WASAPI ring buffer (accurate fractional linear resampling)
    pub fn enqueue_pcm(&self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let in_rate = self.input_sample_rate.lock().map(|r| *r).unwrap_or(16000.0).max(1000.0);
        let out_rate = (self.output_sample_rate.load(Ordering::Relaxed) as f64).max(8000.0);
        let gain = self.gain.lock().map(|g| *g).unwrap_or(1.25);
        let step = in_rate / out_rate; // input samples per output sample (e.g., 16000/48000 = 1/3)
        let scale = gain / 32768.0;

        let Ok(mut st) = self.resample_state.lock() else { return };
        let Ok(mut ring) = self.ring.lock() else { return };

        let max_cap = (out_rate as usize) * 3;
        let (mut prev, mut phase) = *st;

        for &raw in samples {
            let cur = (raw as f32 * scale).clamp(-1.0, 1.0);
            while phase < 1.0 {
                let sample = prev + (cur - prev) * (phase as f32);
                if ring.len() >= max_cap {
                    ring.pop_front();
                }
                ring.push_back(sample);
                phase += step;
            }
            phase -= 1.0;
            prev = cur;
        }
        *st = (prev, phase);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn spawn_render_thread(engine: Arc<Self>) {
        thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

            while engine.running.load(Ordering::SeqCst) {
                let target = engine
                    .target_substring
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or_else(|_| "CABLE Input".into());

                match open_wasapi_render_device(&target) {
                    Ok((device_name, audio_client, render_client, channels, is_float, sample_rate, buffer_frames)) => {
                        engine.output_sample_rate.store(sample_rate, Ordering::Relaxed);
                        logger::log_line(&format!(
                            "[Audio] WASAPI bound strictly -> {} ({}Hz, {}ch, float={})",
                            device_name, sample_rate, channels, is_float
                        ));
                        if let Ok(mut name_lock) = engine.connected_device_name.lock() {
                            *name_lock = Some(device_name);
                        }

                        if audio_client.Start().is_ok() {
                            while engine.running.load(Ordering::SeqCst) {
                                let padding = match audio_client.GetCurrentPadding() {
                                    Ok(p) => p,
                                    Err(_) => break,
                                };
                                let available = buffer_frames.saturating_sub(padding);
                                if available > 0 {
                                    if let Ok(buf_ptr) = render_client.GetBuffer(available) {
                                        let mut ring = engine.ring.lock().unwrap();
                                        if is_float {
                                            let slice = std::slice::from_raw_parts_mut(
                                                buf_ptr as *mut f32,
                                                available as usize * channels as usize,
                                            );
                                            for frame in 0..(available as usize) {
                                                let s = ring.pop_front().unwrap_or(0.0);
                                                for ch in 0..(channels as usize) {
                                                    slice[frame * channels as usize + ch] = s;
                                                }
                                            }
                                        } else {
                                            let slice = std::slice::from_raw_parts_mut(
                                                buf_ptr as *mut i16,
                                                available as usize * channels as usize,
                                            );
                                            for frame in 0..(available as usize) {
                                                let s = (ring.pop_front().unwrap_or(0.0) * 32767.0)
                                                    .clamp(-32768.0, 32767.0) as i16;
                                                for ch in 0..(channels as usize) {
                                                    slice[frame * channels as usize + ch] = s;
                                                }
                                            }
                                        }
                                        drop(ring);
                                        if render_client.ReleaseBuffer(available, 0).is_err() {
                                            break;
                                        }
                                    } else {
                                        break;
                                    }
                                }
                                thread::sleep(Duration::from_millis(8));
                            }
                            let _ = audio_client.Stop();
                        }
                    }
                    Err(err) => {
                        if let Ok(mut name_lock) = engine.connected_device_name.lock() {
                            if name_lock.is_some() {
                                *name_lock = None;
                            }
                        }
                        logger::log_line(&format!("[Audio] Waiting for '{}': {}", target, err));
                    }
                }

                // Retry every 3 seconds if VB-Cable isn't installed/enabled yet
                for _ in 0..30 {
                    if !engine.running.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }

            CoUninitialize();
        });
    }
}

unsafe fn device_friendly_name(device: &IMMDevice) -> String {
    if let Ok(store) = device.OpenPropertyStore(STGM_READ) {
        if let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) {
            if let Ok(pwstr) = PropVariantToStringAlloc(&prop) {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.0 as *const c_void));
                return s;
            }
        }
    }
    String::new()
}

unsafe fn open_wasapi_render_device(
    substring: &str,
) -> Result<(String, IAudioClient, IAudioRenderClient, u16, bool, u32, u32), String> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        .map_err(|e| format!("CoCreateInstance failed: {e}"))?;
    let collection = enumerator
        .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
        .map_err(|e| format!("EnumAudioEndpoints failed: {e}"))?;
    let count = collection.GetCount().unwrap_or(0);
    let needle = substring.to_lowercase();

    let mut found: Option<(String, IMMDevice)> = None;
    for i in 0..count {
        if let Ok(dev) = collection.Item(i) {
            let name = device_friendly_name(&dev);
            if name.to_lowercase().contains(&needle) {
                found = Some((name, dev));
                break;
            }
        }
    }

    let (name, device) = found.ok_or_else(|| format!("Playback device containing '{}' not found", substring))?;
    let audio_client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("Activate IAudioClient failed: {e}"))?;

    let mix_fmt_ptr = audio_client
        .GetMixFormat()
        .map_err(|e| format!("GetMixFormat failed: {e}"))?;
    let mix_fmt: WAVEFORMATEX = *mix_fmt_ptr;
    let channels = mix_fmt.nChannels;
    let sample_rate = mix_fmt.nSamplesPerSec;

    // Detect IEEE Float (tag 3) or WAVE_FORMAT_EXTENSIBLE with KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    let is_float = if mix_fmt.wFormatTag == 3 {
        true
    } else if mix_fmt.wFormatTag as u32 == WAVE_FORMAT_EXTENSIBLE {
        let ext = *(mix_fmt_ptr as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00aa00389b71}
        sub == GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
    } else {
        false
    };

    // 40ms shared buffer (400,000 * 100ns)
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        0,
        400_000,
        0,
        mix_fmt_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_fmt_ptr as *const c_void));
    init_res.map_err(|e| format!("IAudioClient::Initialize failed: {e}"))?;

    let buffer_frames = audio_client
        .GetBufferSize()
        .map_err(|e| format!("GetBufferSize failed: {e}"))?;
    let render_client: IAudioRenderClient = audio_client
        .GetService()
        .map_err(|e| format!("GetService IAudioRenderClient failed: {e}"))?;

    Ok((name, audio_client, render_client, channels, is_float, sample_rate, buffer_frames))
}

// ---------------------------------------------------------------------------
// Temporary Windows Default Recording Device Switcher (IPolicyConfig COM)
// ---------------------------------------------------------------------------

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870AF99C_171D_4F9E_AF0D_E63DF40C2BC9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xF8679F50_850A_41CF_9C72_430F290290C8);

#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_mix_format: usize,
    get_device_format: usize,
    reset_device_format: usize,
    set_device_format: usize,
    get_processing_period: usize,
    set_processing_period: usize,
    get_share_mode: usize,
    set_share_mode: usize,
    get_property_value: usize,
    set_property_value: usize,
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    set_endpoint_visibility: usize,
}

#[repr(C)]
struct IPolicyConfigRaw {
    vtbl: *const IPolicyConfigVtbl,
}

pub struct WindowsMicSwitcher {
    previous_mic_id: Mutex<Option<String>>,
}

impl WindowsMicSwitcher {
    pub fn new() -> Self {
        Self {
            previous_mic_id: Mutex::new(None),
        }
    }

    pub fn switch_to_substring(&self, substring: &str) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: Result<IMMDeviceEnumerator, _> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
            let Ok(enumerator) = enumerator else { return };

            // Save current default capture device ID (skip switching if already using target)
            if let Ok(cur_dev) = enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) {
                let cur_name = device_friendly_name(&cur_dev);
                if cur_name.to_lowercase().contains(&substring.to_lowercase()) {
                    logger::log_line(&format!("[MicSwitch] Already on '{}', no switch needed", cur_name));
                    return;
                }
                if let Ok(pwstr) = cur_dev.GetId() {
                    let cur_id = pwstr.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pwstr.0 as *const c_void));
                    if let Ok(mut prev) = self.previous_mic_id.lock() {
                        if prev.is_none() {
                            *prev = Some(cur_id);
                        }
                    }
                }
            }

            // Find capture endpoint matching substring (e.g. "CABLE Output")
            if let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
                let count = collection.GetCount().unwrap_or(0);
                let needle = substring.to_lowercase();
                let mut matched = false;
                for i in 0..count {
                    if let Ok(dev) = collection.Item(i) {
                        let name = device_friendly_name(&dev);
                        if name.to_lowercase().contains(&needle) {
                            matched = true;
                            if let Ok(pwstr) = dev.GetId() {
                                let target_id = pwstr.to_string().unwrap_or_default();
                                CoTaskMemFree(Some(pwstr.0 as *const c_void));
                                let ok = set_default_endpoint_by_id(&target_id);
                                logger::log_line(&format!("[MicSwitch] Default mic -> {} (ok={})", name, ok));
                            }
                            break;
                        }
                    }
                }
                if !matched {
                    logger::log_line(&format!("[MicSwitch] Capture device containing '{}' not found (count={})", substring, count));
                }
            }
        }
    }

    pub fn restore_previous(&self) {
        let prev_id = self.previous_mic_id.lock().ok().and_then(|mut g| g.take());
        if let Some(id) = prev_id {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                if set_default_endpoint_by_id(&id) {
                    logger::log_line("[MicSwitch] Restored previous default mic");
                }
            }
        }
    }
}

/// Check whether the current Windows default playback device is accidentally set to CABLE Input
/// (a common side-effect of installing VB-Cable), and return its friendly name if so.
pub fn is_default_playback_cable() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let name = device_friendly_name(&dev);
        if name.to_lowercase().contains("cable input") {
            Some(name)
        } else {
            None
        }
    }
}

/// Switch Windows default playback device away from VB-Cable to the first active physical speaker/headphone.
pub fn restore_physical_playback_device() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let collection = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = collection.GetCount().unwrap_or(0);
        let mut fallback: Option<(String, String)> = None;
        for i in 0..count {
            if let Ok(dev) = collection.Item(i) {
                let name = device_friendly_name(&dev);
                let lower = name.to_lowercase();
                if lower.contains("cable") {
                    continue;
                }
                if let Ok(pwstr) = dev.GetId() {
                    let id = pwstr.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pwstr.0 as *const c_void));
                    if !lower.contains("virtual") && !lower.contains("todesk") {
                        if set_default_endpoint_by_id(&id) {
                            logger::log_line(&format!("[Audio] Restored physical default speaker -> {}", name));
                            return Some(name);
                        }
                    } else if fallback.is_none() {
                        fallback = Some((name, id));
                    }
                }
            }
        }
        if let Some((name, id)) = fallback {
            if set_default_endpoint_by_id(&id) {
                logger::log_line(&format!("[Audio] Restored fallback default speaker -> {}", name));
                return Some(name);
            }
        }
        None
    }
}

unsafe fn set_default_endpoint_by_id(device_id: &str) -> bool {
    let mut raw_ptr: *mut c_void = std::ptr::null_mut();
    #[link(name = "ole32")]
    extern "system" {
        fn CoCreateInstance(
            rclsid: *const GUID,
            punkouter: *mut c_void,
            dwclscontext: u32,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT;
    }

    let res = CoCreateInstance(
        &CLSID_POLICY_CONFIG_CLIENT,
        std::ptr::null_mut(),
        CLSCTX_ALL.0,
        &IID_IPOLICY_CONFIG,
        &mut raw_ptr,
    );
    if res.is_err() || raw_ptr.is_null() {
        return false;
    }

    let policy = raw_ptr as *mut IPolicyConfigRaw;
    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    let pcwstr = PCWSTR(wide.as_ptr());

    let set_fn = (*(*policy).vtbl).set_default_endpoint;
    let r1 = set_fn(raw_ptr, pcwstr, eConsole);
    let _ = set_fn(raw_ptr, pcwstr, eMultimedia);
    let _ = set_fn(raw_ptr, pcwstr, eCommunications);

    let release_fn = (*(*policy).vtbl).release;
    release_fn(raw_ptr);

    let _ = PWSTR::null();
    r1.is_ok()
}
