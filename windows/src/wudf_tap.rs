use std::ffi::{c_void, OsStr};
use std::fs;
use std::net::UdpSocket;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_DWORD, REG_QWORD,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject,
    PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ,
    PROCESS_VM_WRITE,
};

use crate::ble::BleBridgeState;
use crate::config::BridgeConfig;
use crate::input;
use crate::logger;
use crate::protocol::G9N9NButton;

const TAP_REPORT_PORT: u16 = 47545;
const TAP_CTRL_PORT: u16 = 47546;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Embedded compiled native x64 WUDF HOGP tap DLL (~16 KB, zero external dependencies)
const TAP_DLL_BYTES: &[u8] = include_bytes!("../assets/airwand_hogp_tap.dll");

/// Verified Windows 11 `hidovergatt.dll` layout entries (SHA-256 -> (rva, mac_offset))
const KNOWN_LAYOUTS: &[(&str, u32, u32)] = &[
    // Windows 11 24H2 / 25H2 (10.0.26100.9818) — verified on this machine!
    ("63633289822aa0157adb32e0ec062bf0f3cb31db25bdfc92eb8e39cea0a5475a", 0x18DAC, 8),
    ("8a18571ddfa447bd590354ccdf7800b815a098806359ab195d395158f9d07cc5", 0x12FCC, 24),
    ("de2b7ff2a61d50473cfe1e00ec012e99bda9361d563249ef93dce59f576e9936", 0x1580C, 8),
    ("372c3628e3366c18152199eb8fb554d27bb4f02d1356b1f514f711328df4a8d6", 0x157FC, 8),
];

pub struct WudfTapManager {
    pub active: AtomicBool,
    pub status_text: Mutex<String>,
}

impl WudfTapManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(false),
            status_text: Mutex::new("等待蓝牙遥控器 HOGP 拦截...".into()),
        })
    }

    pub fn set_status(&self, s: &str, active: bool) {
        self.active.store(active, Ordering::SeqCst);
        if let Ok(mut g) = self.status_text.lock() {
            *g = s.to_string();
        }
    }

    pub fn status_label(&self) -> String {
        self.status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "未知".into())
    }
}

pub fn start_wudf_tap_worker(
    tap: Arc<WudfTapManager>,
    config: Arc<Mutex<BridgeConfig>>,
    ble_state: Arc<BleBridgeState>,
    running: Arc<AtomicBool>,
) {
    // 1. UDP listener thread: receives raw HOGP button reports from WUDFHost.exe
    let tap_rx = Arc::clone(&tap);
    let cfg_rx = Arc::clone(&config);
    let ble_rx = Arc::clone(&ble_state);
    let run_rx = Arc::clone(&running);
    thread::spawn(move || {
        let sock = match UdpSocket::bind(("127.0.0.1", TAP_REPORT_PORT)) {
            Ok(s) => s,
            Err(e) => {
                logger::log_line(&format!("[WudfTap] UDP bind {} failed: {}", TAP_REPORT_PORT, e));
                return;
            }
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
        let mut buf = [0u8; 128];
        let mut held_btn: Option<G9N9NButton> = None;

        while run_rx.load(Ordering::SeqCst) {
            match sock.recv(&mut buf) {
                Ok(n) if n >= 2 => {
                    if buf[0] == 0xFE && n >= 4 {
                        match buf[1] {
                            0x01 => {
                                logger::log_line("[WudfTap] Hook installed & READY inside WUDFHost.exe!");
                                tap_rx.set_status("14 键 HOGP 拦截已就绪 (WUDFHost)", true);
                                ble_rx.push_log("14 键 HOGP 拦截已就绪 (WUDFHost)");
                            }
                            0x02 => {
                                if buf[2] == 1 {
                                    tap_rx.set_status("14 键 HOGP 拦截已就绪 (WUDFHost)", true);
                                }
                            }
                            0x10 => logger::log_line("[WudfTap] DLL error: hidovergatt.dll not found in host"),
                            0x11 => logger::log_line(&format!(
                                "[WudfTap] DLL error: prologue mismatch ({:02x} {:02x})",
                                buf[2], buf[3]
                            )),
                            code => logger::log_line(&format!("[WudfTap] DLL status 0x{:02x}", code)),
                        }
                    } else if buf[0] == 0xA5 {
                        let rlen = (buf[1] as usize).min(n - 2);
                        let report = &buf[2..2 + rlen];
                        let hex: String = report
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<Vec<_>>()
                            .join(" ");
                        logger::log_line(&format!("[WudfTap] HOGP report len={} hex=[{}]", rlen, hex));

                        let parsed = decode_g9n9n_hogp_report(report);
                        handle_tap_button_transition(&cfg_rx, &ble_rx, &mut held_btn, parsed);
                    }
                }
                _ => {}
            }
        }
    });

    // 2. Locator + injector + lease heartbeat thread
    let tap_ctrl = Arc::clone(&tap);
    let run_ctrl = Arc::clone(&running);
    thread::spawn(move || {
        let Some((rva, addr_off, dll_hash)) = detect_hidovergatt_layout() else {
            logger::log_line("[WudfTap] hidovergatt.dll hash not in verified layout table; skipping tap");
            tap_ctrl.set_status("当前系统 hidovergatt.dll 版本未在白名单中", false);
            return;
        };
        logger::log_line(&format!(
            "[WudfTap] Matched hidovergatt.dll sha256={} -> rva=0x{:X}, addr_off={}",
            &dll_hash[..16],
            rva,
            addr_off
        ));

        let ctrl_sock = UdpSocket::bind("127.0.0.1:0").ok();
        let mut injected_pid: Option<u32> = None;

        while run_ctrl.load(Ordering::SeqCst) {
            if let Some((host_pid, mac12)) = locate_g9n9n_wudf_host() {
                if injected_pid != Some(host_pid) {
                    logger::log_line(&format!(
                        "[WudfTap] Found Chromecast Remote WUDFHost PID={} MAC={}",
                        host_pid, mac12
                    ));
                    match stage_and_inject(host_pid, &mac12, rva, addr_off) {
                        Ok(msg) => {
                            logger::log_line(&format!("[WudfTap] Inject result: {}", msg));
                            injected_pid = Some(host_pid);
                            tap_ctrl.set_status(&format!("14 键 HOGP 拦截已连接 (PID {})", host_pid), true);
                        }
                        Err(e) => {
                            logger::log_line(&format!("[WudfTap] Inject failed: {}", e));
                            tap_ctrl.set_status(&format!("HOGP 拦截未就绪: {}", e), false);
                        }
                    }
                }
                // Renew 6s lease every 2s
                if let Some(ref s) = ctrl_sock {
                    let ping = format!("PING:{}", mac12);
                    let _ = s.send_to(ping.as_bytes(), ("127.0.0.1", TAP_CTRL_PORT));
                }
            } else {
                tap_ctrl.set_status("未找到 G9N9N 蓝牙 HID 宿主进程", false);
            }

            for _ in 0..20 {
                if !run_ctrl.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        // Disarm lease cleanly on exit
        if let Some(ref s) = ctrl_sock {
            let _ = s.send_to(b"STOP", ("127.0.0.1", TAP_CTRL_PORT));
        }
    });
}

/// Decode all verified G9N9N HOGP report variants:
/// - Indexed1Byte: [idx] (0x01..0x11) / [0x00] release
/// - Indexed2Byte: [idx1, idx2] (idx1 in 0x01..0x11) / [0x00, 0x00] release
/// - Indexed8Byte: [idx, 0..0] / [0; 8] release
/// - ConsumerUsage2Byte/3Byte: LE u16 usage (>= 0x0021) / all-zero release
/// - ReportId3Byte: [0x01, idx1, idx2] or [0x02, lo, hi]
fn decode_g9n9n_hogp_report(report: &[u8]) -> Option<G9N9NButton> {
    if report.is_empty() || report.iter().all(|&b| b == 0) {
        return None;
    }

    // 3-byte report with explicit Report ID 1 or 2
    if report.len() == 3 && report[0] == 0x01 {
        let idx = if report[1] != 0 { report[1] } else { report[2] };
        return index_to_button(idx);
    }
    if report.len() == 3 && report[0] == 0x02 {
        let usage = u16::from_le_bytes([report[1], report[2]]);
        return G9N9NButton::from_hid_usage(usage);
    }

    // 1-byte / 2-byte / 8-byte 1-based index (0x01..0x11) — disjoint from Consumer Usages (>= 0x21)
    if matches!(report.len(), 1 | 2 | 8) && (1..=17).contains(&report[0]) {
        return index_to_button(report[0]);
    }

    // 2-byte or 3-byte LE Consumer Usage
    if report.len() >= 2 {
        let usage = u16::from_le_bytes([report[0], report[1]]);
        if usage >= 0x0021 {
            return G9N9NButton::from_hid_usage(usage);
        }
    }
    None
}

fn index_to_button(idx: u8) -> Option<G9N9NButton> {
    match idx {
        0x01 => Some(G9N9NButton::Power),
        0x02 => Some(G9N9NButton::Ok), // Play/Pause reserved slot
        0x03 => Some(G9N9NButton::Up),
        0x04 => Some(G9N9NButton::Down),
        0x05 => Some(G9N9NButton::Left),
        0x06 => Some(G9N9NButton::Right),
        0x07 => Some(G9N9NButton::Ok),
        0x08 => Some(G9N9NButton::Mute),
        0x09 => Some(G9N9NButton::Voice),
        0x0A => Some(G9N9NButton::Home),
        0x0B => Some(G9N9NButton::Back),
        0x0C => Some(G9N9NButton::VolumeUp),
        0x0D => Some(G9N9NButton::VolumeDown),
        0x0E => Some(G9N9NButton::YouTube),
        0x0F => Some(G9N9NButton::Netflix),
        0x10 => Some(G9N9NButton::YouTube),
        0x11 => Some(G9N9NButton::Input),
        _ => None,
    }
}

fn handle_tap_button_transition(
    config: &Arc<Mutex<BridgeConfig>>,
    ble: &Arc<BleBridgeState>,
    held: &mut Option<G9N9NButton>,
    current: Option<G9N9NButton>,
) {
    if *held == current {
        return;
    }

    // Release previous button if any
    if let Some(prev) = held.take() {
        if prev != G9N9NButton::Voice {
            ble.record_button(prev.config_key(), false, "");
            if ble.is_bridge_enabled.load(Ordering::SeqCst) {
                if let Some(act) = config.lock().ok().and_then(|c| c.buttons.get(prev.config_key()).cloned()) {
                    input::execute_button_action(&act, false);
                }
            }
        }
    }

    // Press new button if any
    if let Some(btn) = current {
        *held = Some(btn);
        if btn == G9N9NButton::Voice {
            return; // Handled by ATVV BLE
        }
        let act_opt = config
            .lock()
            .ok()
            .and_then(|c| c.buttons.get(btn.config_key()).cloned());
        let desc = act_opt
            .as_ref()
            .map(|a| {
                if a.r#type == "app" {
                    format!("app:{}", a.app_display_name())
                } else {
                    format!(
                        "{}:{}",
                        a.r#type,
                        a.key
                            .as_deref()
                            .or(a.action.as_deref())
                            .or(a.target.as_deref())
                            .unwrap_or("-")
                    )
                }
            })
            .unwrap_or_else(|| "none".into());
        ble.record_button(btn.config_key(), true, &desc);

        if !ble.is_bridge_enabled.load(Ordering::SeqCst) {
            return;
        }
        if input::is_app_switcher_active() {
            match btn {
                G9N9NButton::Right => { input::app_switcher_step(false); return; }
                G9N9NButton::Left => { input::app_switcher_step(true); return; }
                G9N9NButton::Ok => { input::app_switcher_confirm(); return; }
                G9N9NButton::Back => { input::app_switcher_cancel(); return; }
                _ => {}
            }
        }
        // Because WUDFHost buffer was zeroed in-place, AirWand is the SOLE executor for ALL 14 keys
        // (including Volume+, Volume-, Mute, Up/Down/Left/Right/OK/Back/Home/YouTube/Netflix/Input/Power)!
        if let Some(act) = act_opt {
            input::execute_button_action(&act, true);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Compute SHA-256 of hidovergatt.dll using built-in Windows certutil (zero extra crate needed!)
fn detect_hidovergatt_layout() -> Option<(u32, u32, String)> {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let dll_path = Path::new(&sysroot)
        .join("System32")
        .join("drivers")
        .join("umdf")
        .join("microsoft.bluetooth.profiles.hidovergatt.dll");
    let out = Command::new("certutil.exe")
        .args(["-hashfile", &dll_path.to_string_lossy(), "SHA256"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let hash = text
        .lines()
        .map(|l| l.trim().replace(' ', "").to_lowercase())
        .find(|l| l.len() == 64 && l.chars().all(|c| c.is_ascii_hexdigit()))?;
    for &(known_hash, rva, offset) in KNOWN_LAYOUTS {
        if hash == known_hash {
            return Some((rva, offset, hash));
        }
    }
    logger::log_line(&format!("[WudfTap] Unknown hidovergatt.dll SHA256={}", hash));
    None
}

/// Locate the WUDFHost.exe PID & 12-hex MAC for our paired Google G9N9N (VID 18D1, PID 9450)
fn locate_g9n9n_wudf_host() -> Option<(u32, String)> {
    unsafe {
        let root_path = to_wide(r"SYSTEM\CurrentControlSet\Enum\BTHLEDevice");
        let mut hroot = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(root_path.as_ptr()), 0, KEY_READ, &mut hroot).is_err() {
            return None;
        }
        let mut idx = 0u32;
        let mut result = None;
        loop {
            let mut name_buf = [0u16; 256];
            let mut name_len = name_buf.len() as u32;
            if RegEnumKeyExW(hroot, idx, windows::core::PWSTR(name_buf.as_mut_ptr()), &mut name_len, None, windows::core::PWSTR::null(), None, None).is_err() {
                break;
            }
            idx += 1;
            let svc_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let lower = svc_name.to_lowercase();
            if !lower.starts_with("{00001812-0000-1000-8000-00805f9b34fb}") {
                continue;
            }
            if !lower.contains("18d1") || !lower.contains("9450") {
                continue;
            }
            let mac12: String = lower.chars().rev().take(12).collect::<String>().chars().rev().collect();
            if mac12.len() != 12 || !mac12.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }

            let svc_w = to_wide(&svc_name);
            let mut hsvc = HKEY::default();
            if RegOpenKeyExW(hroot, PCWSTR(svc_w.as_ptr()), 0, KEY_READ, &mut hsvc).is_ok() {
                let mut i2 = 0u32;
                loop {
                    let mut inst_buf = [0u16; 256];
                    let mut inst_len = inst_buf.len() as u32;
                    if RegEnumKeyExW(hsvc, i2, windows::core::PWSTR(inst_buf.as_mut_ptr()), &mut inst_len, None, windows::core::PWSTR::null(), None, None).is_err() {
                        break;
                    }
                    i2 += 1;
                    let inst = String::from_utf16_lossy(&inst_buf[..inst_len as usize]);
                    let diag_sub = to_wide(&format!(r"{}\Device Parameters\WUDFDiagnosticInfo", inst));
                    let mut hdiag = HKEY::default();
                    if RegOpenKeyExW(hsvc, PCWSTR(diag_sub.as_ptr()), 0, KEY_READ, &mut hdiag).is_ok() {
                        let val_name = to_wide("HostPid");
                        let mut val_type = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
                        let mut data = [0u8; 8];
                        let mut data_len = 8u32;
                        if RegQueryValueExW(
                            hdiag,
                            PCWSTR(val_name.as_ptr()),
                            None,
                            Some(&mut val_type),
                            Some(data.as_mut_ptr()),
                            Some(&mut data_len),
                        )
                        .is_ok()
                        {
                            let pid = if val_type == REG_QWORD && data_len >= 8 {
                                u64::from_le_bytes(data) as u32
                            } else if val_type == REG_DWORD && data_len >= 4 {
                                u32::from_le_bytes([data[0], data[1], data[2], data[3]])
                            } else {
                                0
                            };
                            if pid > 0 {
                                result = Some((pid, mac12.clone()));
                            }
                        }
                        let _ = RegCloseKey(hdiag);
                    }
                    if result.is_some() {
                        break;
                    }
                }
                let _ = RegCloseKey(hsvc);
            }
            if result.is_some() {
                break;
            }
        }
        let _ = RegCloseKey(hroot);
        result
    }
}

fn stage_and_inject(host_pid: u32, mac12: &str, rva: u32, addr_off: u32) -> Result<String, String> {
    let prog_data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let tap_dir = PathBuf::from(prog_data).join("AirWand").join("tap");
    fs::create_dir_all(&tap_dir).map_err(|e| format!("mkdir failed: {}", e))?;

    let dll_path = tap_dir.join("airwand_hogp_tap.dll");
    let cfg_path = tap_dir.join("airwand_hogp_tap.cfg");

    // Write config first
    let cfg_body = format!(
        "port={}\nctrl_port={}\nrva={:x}\naddr_off={}\nmac={}\n",
        TAP_REPORT_PORT, TAP_CTRL_PORT, rva, addr_off, mac12
    );
    fs::write(&cfg_path, cfg_body).map_err(|e| format!("write cfg failed: {}", e))?;

    // Check if already loaded in WUDFHost.exe before trying to overwrite DLL
    let already_loaded = is_module_loaded(host_pid, "airwand_hogp_tap.dll");
    if !already_loaded {
        let _ = fs::write(&dll_path, TAP_DLL_BYTES);
    } else if !dll_path.exists() {
        let _ = fs::write(&dll_path, TAP_DLL_BYTES);
    }

    // Grant LOCAL SERVICE Read+Execute so WUDFHost.exe can load the DLL & read the cfg
    let _ = Command::new("icacls.exe")
        .args([
            &tap_dir.to_string_lossy(),
            "/grant",
            "NT AUTHORITY\\LOCAL SERVICE:(OI)(CI)RX",
            "/T",
            "/Q",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if already_loaded {
        return Ok("already_loaded (lease renewed)".into());
    }

    unsafe {
        enable_debug_privilege()?;
        inject_dll(host_pid, &dll_path)?;
    }
    Ok("injected".into())
}

unsafe fn enable_debug_privilege() -> Result<(), String> {
    let mut token = HANDLE::default();
    OpenProcessToken(
        GetCurrentProcess(),
        TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
        &mut token,
    )
    .map_err(|e| format!("OpenProcessToken: {}", e))?;

    let mut luid = windows::Win32::Foundation::LUID::default();
    let priv_name = to_wide("SeDebugPrivilege");
    let ok = LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(priv_name.as_ptr()), &mut luid);
    if ok.is_err() {
        let _ = CloseHandle(token);
        return Err("LookupPrivilegeValueW(SeDebugPrivilege) failed (need Admin)".into());
    }

    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    let res = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
    let _ = CloseHandle(token);
    res.map_err(|e| format!("AdjustTokenPrivileges failed (need Admin): {}", e))
}

fn is_module_loaded(pid: u32, module_name: &str) -> bool {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) else {
            return false;
        };
        let mut entry = MODULEENTRY32W {
            dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        if Module32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szModule
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szModule.len());
                let name = String::from_utf16_lossy(&entry.szModule[..len]);
                if name.eq_ignore_ascii_case(module_name) {
                    found = true;
                    break;
                }
                if Module32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

unsafe fn inject_dll(pid: u32, dll_path: &Path) -> Result<(), String> {
    let rights = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    let proc = OpenProcess(rights, false, pid)
        .map_err(|e| format!("OpenProcess({}) failed (run as Admin!): {}", pid, e))?;

    let wide = to_wide(&dll_path.to_string_lossy());
    let byte_len = wide.len() * 2;
    let remote = VirtualAllocEx(proc, None, byte_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if remote.is_null() {
        let _ = CloseHandle(proc);
        return Err("VirtualAllocEx failed".into());
    }

    let mut written = 0usize;
    if WriteProcessMemory(proc, remote, wide.as_ptr() as *const c_void, byte_len, Some(&mut written)).is_err() {
        let _ = VirtualFreeEx(proc, remote, 0, MEM_RELEASE);
        let _ = CloseHandle(proc);
        return Err("WriteProcessMemory failed".into());
    }

    let k32_name = to_wide("kernel32.dll");
    let k32: HMODULE = GetModuleHandleW(PCWSTR(k32_name.as_ptr()))
        .map_err(|e| format!("GetModuleHandleW(kernel32): {}", e))?;
    let load_lib = GetProcAddress(k32, windows::core::s!("LoadLibraryW"))
        .ok_or_else(|| "GetProcAddress(LoadLibraryW) failed".to_string())?;
    let start_fn: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(load_lib);

    let thread = CreateRemoteThread(proc, None, 0, Some(start_fn), Some(remote), 0, None);
    match thread {
        Ok(th) => {
            let _ = WaitForSingleObject(th, 8000);
            let _ = CloseHandle(th);
            let _ = VirtualFreeEx(proc, remote, 0, MEM_RELEASE);
            let _ = CloseHandle(proc);
            Ok(())
        }
        Err(e) => {
            let _ = VirtualFreeEx(proc, remote, 0, MEM_RELEASE);
            let _ = CloseHandle(proc);
            Err(format!("CreateRemoteThread failed: {}", e))
        }
    }
}
