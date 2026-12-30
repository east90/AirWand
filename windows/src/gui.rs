use std::collections::HashSet;
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};

#[link(name = "hid")]
extern "system" {
    fn HidP_GetUsages(
        report_type: i32,
        usage_page: u16,
        link_collection: u16,
        usage_list: *mut u16,
        usage_length: *mut u32,
        preparsed_data: *const c_void,
        report: *const u8,
        report_length: u32,
    ) -> i32;
}

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse,
    EndPaint, FillRect, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HFONT, OPAQUE,
    PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RIDI_DEVICEINFO, RIDI_DEVICENAME, RIDI_PREPARSEDDATA, RID_DEVICE_INFO, RID_INPUT,
    RIM_TYPEHID, RIM_TYPEKEYBOARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, GetClientRect,
    GetWindowRect, LoadCursorW, LoadIconW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowTextW, ShowWindow, TrackPopupMenu, BM_GETCHECK, BM_SETCHECK, BN_CLICKED,
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING, CB_DELETESTRING, CB_GETCOUNT, CB_GETCURSEL,
    CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CW_USEDEFAULT, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, HICON, IDC_ARROW, IDI_APPLICATION, MF_STRING, SW_HIDE, SW_SHOW, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_TOPALIGN, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_INPUT, WM_PAINT, WM_SETFONT, WM_TIMER, WNDCLASSW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::app_picker;
use crate::audio::WasapiAudioEngine;
use crate::autostart;
use crate::ble::BleBridgeState;
use crate::config::{BridgeConfig, ButtonAction};
use crate::input;
use crate::logger;
use crate::protocol::G9N9NButton;
use crate::usbip_kbd;
use crate::wudf_tap::WudfTapManager;

const ID_TAB_DEMO: i32 = 2001;
const ID_TAB_SETTINGS: i32 = 2002;
const ID_TAB_KEYMAP: i32 = 2003;

const ID_BTN_CLEAR_TEXT: i32 = 2101;
const ID_BTN_CLEAR_LOG: i32 = 2102;

const ID_CHK_ENABLED: i32 = 2201;
const ID_CHK_AUTOSTART: i32 = 2202;
const ID_CHK_TAP_TALK: i32 = 2203;
const ID_CHK_AUTO_MIC: i32 = 2204;
const ID_CMB_VOICE_MODE: i32 = 2205;
const ID_BTN_DL_VBCABLE: i32 = 2206;
const ID_BTN_FIX_SPEAKER: i32 = 2207;

const ID_BTN_RESET_KEYS: i32 = 2301;
const ID_BTN_OPEN_CFG: i32 = 2302;
const ID_KEYMAP_BASE: i32 = 2400;
const ID_KEYMAP_CUSTOM_BASE: i32 = 2500;

const IDX_PICK_APP: usize = ACTION_PRESETS.len();
const IDX_PICK_HOTKEY: usize = ACTION_PRESETS.len() + 1;
const IDX_CUSTOM_CURRENT: usize = ACTION_PRESETS.len() + 2;

const BUTTON_LIST: [(&str, &str); 14] = [
    ("up", "方向键 上"),
    ("down", "方向键 下"),
    ("left", "方向键 左"),
    ("right", "方向键 右"),
    ("ok", "OK 确认键"),
    ("back", "返回键"),
    ("home", "主页键"),
    ("mute", "静音键"),
    ("volume_up", "音量 +"),
    ("volume_down", "音量 -"),
    ("youtube", "YouTube 键"),
    ("netflix", "Netflix 键"),
    ("power", "电源键"),
    ("input", "输入源 键"),
];

struct ActionPreset {
    label: &'static str,
    r#type: &'static str,
    key: Option<&'static str>,
    action: Option<&'static str>,
    target: Option<&'static str>,
}

const ACTION_PRESETS: [ActionPreset; 21] = [
    ActionPreset { label: "回车 (Enter)", r#type: "key", key: Some("return"), action: None, target: None },
    ActionPreset { label: "空格 (Space)", r#type: "key", key: Some("space"), action: None, target: None },
    ActionPreset { label: "取消 (Esc)", r#type: "key", key: Some("escape"), action: None, target: None },
    ActionPreset { label: "Tab 键", r#type: "key", key: Some("tab"), action: None, target: None },
    ActionPreset { label: "开始菜单 (Win)", r#type: "key", key: Some("win"), action: None, target: None },
    ActionPreset { label: "方向键 上", r#type: "key", key: Some("up"), action: None, target: None },
    ActionPreset { label: "方向键 下", r#type: "key", key: Some("down"), action: None, target: None },
    ActionPreset { label: "方向键 左", r#type: "key", key: Some("left"), action: None, target: None },
    ActionPreset { label: "方向键 右", r#type: "key", key: Some("right"), action: None, target: None },
    ActionPreset { label: "窗口：多应用连按切换 (Alt+Tab)", r#type: "app_switcher", key: None, action: None, target: None },
    ActionPreset { label: "窗口：任务视图 (Win + Tab)", r#type: "key", key: Some("win_tab"), action: None, target: None },
    ActionPreset { label: "媒体：播放 / 暂停", r#type: "media", key: None, action: Some("play_pause"), target: None },
    ActionPreset { label: "系统：音量 +", r#type: "media", key: None, action: Some("volume_up"), target: None },
    ActionPreset { label: "系统：音量 -", r#type: "media", key: None, action: Some("volume_down"), target: None },
    ActionPreset { label: "系统：静音", r#type: "media", key: None, action: Some("mute"), target: None },
    ActionPreset { label: "媒体：下一曲", r#type: "media", key: None, action: Some("next"), target: None },
    ActionPreset { label: "媒体：上一曲", r#type: "media", key: None, action: Some("previous"), target: None },
    ActionPreset { label: "AI 助手：打开 Gemini", r#type: "url", key: None, action: None, target: Some("https://gemini.google.com") },
    ActionPreset { label: "AI 助手：打开 ChatGPT", r#type: "url", key: None, action: None, target: Some("https://chatgpt.com") },
    ActionPreset { label: "AI 助手：打开 豆包", r#type: "url", key: None, action: None, target: Some("https://www.doubao.com") },
    ActionPreset { label: "不触发（停用）", r#type: "none", key: None, action: None, target: None },
];

const VOICE_MODES: [(&str, &str); 7] = [
    ("doubao_ralt", "豆包输入法：长按右 Alt [推荐]"),
    ("doubao_ralt_space", "豆包输入法：免按开关 (右 Alt + 空格)"),
    ("win_h", "Windows 11 系统听写 (Win + H)"),
    ("wetype_ctrl_win", "微信输入法：按住说话 (按住 Ctrl + Win)"),
    ("wetype_ctrl_f5", "微信输入法：语音开关 (Ctrl + F5)"),
    ("alt_space", "Alt + Space 快捷键"),
    ("none", "仅输出音频到 VB-Cable（纯无线麦克风）"),
];

#[derive(Default, Clone)]
struct GuiControls {
    dpi: i32,
    bg_brush: isize,
    white_brush: isize,
    // Tab 0 (Demo)
    edit_test: isize,
    edit_log: isize,
    btn_clear_text: isize,
    btn_clear_log: isize,
    // Tab 1 (Settings)
    chk_enabled: isize,
    chk_autostart: isize,
    chk_tap_talk: isize,
    chk_auto_mic: isize,
    cmb_voice_mode: isize,
    lbl_voice_mode: isize,
    btn_dl_vbcable: isize,
    btn_fix_speaker: isize,
    // Tab 2 (Keymap)
    keymap_labels: Vec<isize>,
    keymap_combos: Vec<isize>,
    keymap_custom_btns: Vec<isize>,
    btn_reset_keys: isize,
    btn_open_cfg: isize,
}

struct GuiState {
    hwnd: Mutex<isize>,
    active_tab: Mutex<usize>,
    last_ui_ver: AtomicU64,
    pressed_usages: Mutex<HashSet<u16>>,
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    ble: Arc<BleBridgeState>,
    wudf_tap: Arc<WudfTapManager>,
    controls: Mutex<GuiControls>,
}

static GUI_STATE: OnceLock<GuiState> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Scale logical 96-DPI pixels to current window DPI
fn sc(px: i32, dpi: i32) -> i32 {
    (px * dpi + 48) / 96
}

unsafe fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    rect: &mut RECT,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut w: Vec<u16> = OsStr::new(text).encode_wide().collect();
    DrawTextW(hdc, &mut w, rect, flags);
}

fn snapshot_controls(st: &GuiState) -> GuiControls {
    st.controls.lock().map(|c| c.clone()).unwrap_or_default()
}

pub fn init_main_window(
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    ble: Arc<BleBridgeState>,
    wudf_tap: Arc<WudfTapManager>,
    show_immediately: bool,
) {
    let _ = GUI_STATE.set(GuiState {
        hwnd: Mutex::new(0),
        active_tab: Mutex::new(0),
        last_ui_ver: AtomicU64::new(0),
        pressed_usages: Mutex::new(HashSet::new()),
        config,
        audio,
        ble,
        wudf_tap,
        controls: Mutex::new(GuiControls::default()),
    });

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("AirWandMainWindowClass");
        let icon: HICON = LoadIconW(hinstance, PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinstance.into(),
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let style = WINDOW_STYLE(
            WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0,
        );
        // Initial size scaled cleanly after DPI is detected inside WM_CREATE
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("AirWand v1.0 — Google G9N9N 无线语音遥控助手").as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            840,
            620,
            HWND(0),
            None,
            hinstance,
            None,
        );

        let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
        let win_w = sc(840, dpi);
        let win_h = sc(620, dpi);
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            hwnd,
            HWND(0),
            0,
            0,
            win_w,
            win_h,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );

        if let Some(st) = GUI_STATE.get() {
            if let Ok(mut h) = st.hwnd.lock() {
                *h = hwnd.0;
            }
            // Register Win32 Raw Input for HID Consumer Control (0x0C / 0x01) so ALL G9N9N remote
            // physical buttons are received even in background, bypassing Windows 11's BLE HID kernel lock!
            register_remote_raw_input(hwnd);
        }

        if show_immediately {
            let _ = ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
    }
}

unsafe fn register_remote_raw_input(hwnd: HWND) {
    // Enumerate all HID / Keyboard Raw Input devices into bridge.log so we see the remote's exact UsagePage/Usage
    let mut num_devs: u32 = 0;
    let item_size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    if GetRawInputDeviceList(None, &mut num_devs, item_size) == 0 && num_devs > 0 {
        let mut list = vec![RAWINPUTDEVICELIST::default(); num_devs as usize];
        if GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut num_devs, item_size) != u32::MAX {
            for dev in list.iter().take(num_devs as usize) {
                let mut nlen: u32 = 0;
                let _ = GetRawInputDeviceInfoW(dev.hDevice, RIDI_DEVICENAME, None, &mut nlen);
                let name = if nlen > 0 && nlen < 512 {
                    let mut nb = vec![0u16; nlen as usize];
                    let _ = GetRawInputDeviceInfoW(dev.hDevice, RIDI_DEVICENAME, Some(nb.as_mut_ptr() as *mut _), &mut nlen);
                    String::from_utf16_lossy(&nb).trim_end_matches('\0').to_string()
                } else {
                    String::new()
                };
                let up = name.to_uppercase();
                if up.contains("BTH") || up.contains("1812") || up.contains("18D1") || up.contains("005D") || dev.dwType == RIM_TYPEHID {
                    let mut info = RID_DEVICE_INFO::default();
                    info.cbSize = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
                    let mut isize = info.cbSize;
                    let _ = GetRawInputDeviceInfoW(dev.hDevice, RIDI_DEVICEINFO, Some(&mut info as *mut _ as *mut _), &mut isize);
                    if dev.dwType == RIM_TYPEHID {
                        let hid = info.Anonymous.hid;
                        logger::log_line(&format!(
                            "[RawDev HID] VID={:04X} PID={:04X} page=0x{:04X} usage=0x{:04X} name={}",
                            hid.dwVendorId, hid.dwProductId, hid.usUsagePage, hid.usUsage, name
                        ));
                    } else {
                        logger::log_line(&format!("[RawDev {:?}] name={}", dev.dwType, name));
                    }
                }
            }
        }
    }

    let devices = [
        // Consumer Control (Back/Home/Vol+/Vol-/Mute/YouTube/Netflix/Input)
        RAWINPUTDEVICE {
            usUsagePage: 0x0C,
            usUsage: 0x01,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        // HID Keyboard (Up/Down/Left/Right/OK/Esc from BLE HID remote)
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        // Generic Desktop System Control (Power)
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x80,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];
    let ok = RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    if ok.is_ok() {
        logger::log_line("[RawInput] Registered background HID Consumer + Keyboard listener");
    } else {
        logger::log_line("[RawInput] Failed to register Raw Input listener");
    }
}

unsafe fn handle_raw_input(st: &GuiState, lparam: LPARAM) {
    let hraw = HRAWINPUT(lparam.0);
    let mut size: u32 = 0;
    let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size) != 0 || size == 0 || size > 4096 {
        return;
    }

    let mut buf = vec![0u8; size as usize];
    if GetRawInputData(hraw, RID_INPUT, Some(buf.as_mut_ptr() as *mut _), &mut size, hdr_size)
        == u32::MAX
    {
        return;
    }

    let raw = &*(buf.as_ptr() as *const RAWINPUT);

    // Check device name: Windows 11 BLE HID paths contain "00001812" (HID Service UUID), "BTH", or Google VID "18D1"
    let mut name_len: u32 = 0;
    let _ = GetRawInputDeviceInfoW(raw.header.hDevice, RIDI_DEVICENAME, None, &mut name_len);
    let dname = if name_len > 0 && name_len < 512 {
        let mut nbuf = vec![0u16; name_len as usize];
        let _ = GetRawInputDeviceInfoW(
            raw.header.hDevice,
            RIDI_DEVICENAME,
            Some(nbuf.as_mut_ptr() as *mut _),
            &mut name_len,
        );
        String::from_utf16_lossy(&nbuf).to_uppercase()
    } else {
        String::new()
    };

    let is_ble_remote = dname.contains("00001812")
        || dname.contains("BTH")
        || dname.contains("18D1")
        || dname.contains("005D")
        || dname.contains("G9N9N");

    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        if !is_ble_remote {
            return;
        }
        let kb = raw.data.keyboard;
        let is_up = (kb.Flags & 1) != 0; // RI_KEY_BREAK
        if let Some(btn) = G9N9NButton::from_vkey(kb.VKey) {
            if !is_up {
                st.ble.record_button(btn.config_key(), true, "hid_key");
                if st.ble.is_bridge_enabled.load(Ordering::SeqCst) && input::is_app_switcher_active() {
                    match btn {
                        G9N9NButton::Right => { input::app_switcher_step(false); }
                        G9N9NButton::Left => { input::app_switcher_step(true); }
                        G9N9NButton::Ok => { input::app_switcher_confirm(); }
                        G9N9NButton::Back => { input::app_switcher_cancel(); }
                        _ => {}
                    }
                }
            } else {
                st.ble.record_button(btn.config_key(), false, "");
            }
        }
        return;
    }

    if raw.header.dwType != RIM_TYPEHID.0 {
        return;
    }
    if !is_ble_remote {
        return;
    }
    // When WUDFHost HOGP tap is active, avoid double-handling via RawInput
    if st.wudf_tap.active.load(Ordering::SeqCst) {
        return;
    }

    let hid = &raw.data.hid;
    let sz = hid.dwSizeHid as usize;
    let count = (hid.dwCount as usize).max(1);
    let data_offset = std::mem::size_of::<RAWINPUTHEADER>() + 8;
    if sz == 0 || buf.len() < data_offset + sz {
        return;
    }

    // Fetch HID PreparsedData so HidP_GetUsages decodes BOTH 1-based HID Usage Arrays
    // (like G9N9N firmware 26.x [01 03 00] -> 0x0042) AND direct 16-bit usages!
    let mut ppd_len: u32 = 0;
    let _ = GetRawInputDeviceInfoW(raw.header.hDevice, RIDI_PREPARSEDDATA, None, &mut ppd_len);
    let mut ppd_buf = if ppd_len > 0 && ppd_len < 65536 {
        let mut b = vec![0u8; ppd_len as usize];
        let got = GetRawInputDeviceInfoW(
            raw.header.hDevice,
            RIDI_PREPARSEDDATA,
            Some(b.as_mut_ptr() as *mut _),
            &mut ppd_len,
        );
        if got != u32::MAX { Some(b) } else { None }
    } else {
        None
    };

    for idx in 0..count {
        let start = data_offset + idx * sz;
        if start + sz > buf.len() {
            break;
        }
        let report = &buf[start..start + sz];
        let rhex: String = report.iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" ");

        let mut current: HashSet<u16> = HashSet::new();
        if let Some(ref mut ppd) = ppd_buf {
            let mut usages = [0u16; 16];
            let mut ulen: u32 = usages.len() as u32;
            let status = HidP_GetUsages(
                0,      // HidP_Input
                0x000C, // Consumer Control usage page
                0,
                usages.as_mut_ptr(),
                &mut ulen,
                ppd.as_ptr() as *const c_void,
                report.as_ptr(),
                report.len() as u32,
            );
            // HIDP_STATUS_SUCCESS == 0x00110000
            if status == 0x00110000 {
                for &u in usages.iter().take(ulen as usize) {
                    if u != 0 {
                        current.insert(u);
                    }
                }
            }
        } else if report.len() >= 3 {
            let u = u16::from_le_bytes([report[1], report[2]]);
            if u != 0 {
                current.insert(u);
            }
        } else if report.len() == 2 {
            let u = u16::from_le_bytes([report[0], report[1]]);
            if u != 0 {
                current.insert(u);
            }
        }

        let uhex: String = current
            .iter()
            .map(|u| format!("0x{:04X}", u))
            .collect::<Vec<_>>()
            .join(",");
        logger::log_line(&format!("[RawHID] len={} hex=[{}] usages=[{}]", report.len(), rhex, uhex));

        let (newly_pressed, newly_released): (Vec<u16>, Vec<u16>) = {
            let mut guard = st.pressed_usages.lock().unwrap();
            let pressed_now: Vec<u16> = current.difference(&guard).copied().collect();
            let released_now: Vec<u16> = guard.difference(&current).copied().collect();
            *guard = current;
            (pressed_now, released_now)
        };

        for usage in newly_pressed {
            handle_hid_usage_edge(st, usage, true);
        }
        for usage in newly_released {
            handle_hid_usage_edge(st, usage, false);
        }
    }
}

fn should_skip_native_hid_action(btn: G9N9NButton, act: &ButtonAction) -> bool {
    // Windows HID Consumer Control driver already natively adjusts volume/mute for 0x00E9/0x00EA/0x00E2.
    // Skip duplicate SendInput ONLY when mapped to its own default media action; if remapped, execute it!
    if act.r#type != "media" {
        return false;
    }
    matches!(
        (btn, act.action.as_deref()),
        (G9N9NButton::VolumeUp, Some("volume_up"))
            | (G9N9NButton::VolumeDown, Some("volume_down"))
            | (G9N9NButton::Mute, Some("mute"))
    )
}

fn handle_hid_usage_edge(st: &GuiState, usage: u16, pressed: bool) {
    let Some(btn) = G9N9NButton::from_hid_usage(usage) else {
        if pressed {
            st.ble.push_log(&format!("收到未知 HID 键码: 0x{:04X}", usage));
        }
        return;
    };

    // Voice key (0x0221) is driven by ATVV BLE control packets; avoid interfering with ATVV state
    if btn == G9N9NButton::Voice {
        return;
    }

    let act_opt = st
        .config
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

    st.ble.record_button(btn.config_key(), pressed, &desc);

    if !st.ble.is_bridge_enabled.load(Ordering::SeqCst) {
        return;
    }

    if pressed && input::is_app_switcher_active() {
        match btn {
            G9N9NButton::Right => { input::app_switcher_step(false); return; }
            G9N9NButton::Left => { input::app_switcher_step(true); return; }
            G9N9NButton::Ok => { input::app_switcher_confirm(); return; }
            G9N9NButton::Back => { input::app_switcher_cancel(); return; }
            _ => {}
        }
    }

    if let Some(act) = act_opt {
        if !should_skip_native_hid_action(btn, &act) {
            input::execute_button_action(&act, pressed);
        }
    }
}

pub fn show_main_window() {
    if let Some(st) = GUI_STATE.get() {
        let h = st.hwnd.lock().map(|g| *g).unwrap_or(0);
        if h != 0 {
            unsafe {
                let hwnd = HWND(h);
                sync_controls_from_config(st);
                let _ = ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
                let _ = InvalidateRect(hwnd, None, true);
            }
        }
    }
}

unsafe fn create_ctrl(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
    font: HFONT,
    dpi: i32,
) -> HWND {
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let cls = to_wide(class);
    let txt = to_wide(text);
    let ctrl = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(cls.as_ptr()),
        PCWSTR(txt.as_ptr()),
        WINDOW_STYLE(WS_CHILD.0 | style),
        sc(x, dpi),
        sc(y, dpi),
        sc(w, dpi),
        sc(h, dpi),
        parent,
        windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize),
        hinst,
        None,
    );
    SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    ctrl
}

unsafe fn switch_tab(hwnd: HWND, st: &GuiState, tab: usize) {
    if let Ok(mut t) = st.active_tab.lock() {
        *t = tab;
    }
    // Copy handles BEFORE calling ShowWindow so st.controls lock is NEVER held during Win32 messages!
    let c = snapshot_controls(st);
    let show = |h: isize, vis: bool| {
        if h != 0 {
            let _ = ShowWindow(HWND(h), if vis { SW_SHOW } else { SW_HIDE });
        }
    };
    let is_demo = tab == 0;
    let is_set = tab == 1;
    let is_map = tab == 2;

    show(c.edit_test, is_demo);
    show(c.edit_log, is_demo);
    show(c.btn_clear_text, is_demo);
    show(c.btn_clear_log, is_demo);

    show(c.chk_enabled, is_set);
    show(c.chk_autostart, is_set);
    show(c.chk_tap_talk, is_set);
    show(c.chk_auto_mic, is_set);
    show(c.lbl_voice_mode, is_set);
    show(c.cmb_voice_mode, is_set);
    show(c.btn_dl_vbcable, is_set);
    show(c.btn_fix_speaker, is_set);

    for &h in &c.keymap_labels { show(h, is_map); }
    for &h in &c.keymap_combos { show(h, is_map); }
    for &h in &c.keymap_custom_btns { show(h, is_map); }
    show(c.btn_reset_keys, is_map);
    show(c.btn_open_cfg, is_map);

    sync_controls_from_config(st);
    let _ = InvalidateRect(hwnd, None, true);
}

unsafe fn sync_controls_from_config(st: &GuiState) {
    // Snapshot handles & config FIRST, drop all locks BEFORE SendMessageW (prevents re-entrant deadlock!)
    let c = snapshot_controls(st);
    let cfg = st.config.lock().map(|g| g.clone()).unwrap_or_default();
    let enabled = st.ble.is_bridge_enabled.load(Ordering::SeqCst);
    let auto_on = autostart::is_enabled();

    let set_chk = |h: isize, checked: bool| {
        if h != 0 {
            SendMessageW(HWND(h), BM_SETCHECK, WPARAM(if checked { 1 } else { 0 }), LPARAM(0));
        }
    };
    set_chk(c.chk_enabled, enabled);
    set_chk(c.chk_autostart, auto_on);
    set_chk(c.chk_tap_talk, cfg.tap_to_talk);
    set_chk(c.chk_auto_mic, cfg.auto_switch_mic);

    let vm_idx = VOICE_MODES
        .iter()
        .position(|(id, _)| *id == cfg.voice_mode)
        .unwrap_or(0);
    if c.cmb_voice_mode != 0 {
        SendMessageW(HWND(c.cmb_voice_mode), CB_SETCURSEL, WPARAM(vm_idx), LPARAM(0));
    }

    for (i, (btn_key, _)) in BUTTON_LIST.iter().enumerate() {
        if let Some(&cmb) = c.keymap_combos.get(i) {
            sync_keymap_combo(HWND(cmb), cfg.buttons.get(*btn_key));
        }
    }
}

fn preset_index_exact(act: Option<&ButtonAction>) -> Option<usize> {
    let a = act?;
    for (i, p) in ACTION_PRESETS.iter().enumerate() {
        if p.r#type == a.r#type
            && p.key.map(|s| s.to_string()) == a.key
            && p.action.map(|s| s.to_string()) == a.action
            && p.target.map(|s| s.to_string()) == a.target
        {
            return Some(i);
        }
    }
    None
}

fn custom_action_label(act: &ButtonAction) -> String {
    match act.r#type.as_str() {
        "app" => format!("APP：{}", act.app_display_name()),
        "key" => {
            let k = act.key.as_deref().unwrap_or("");
            format!("快捷键：{}", input::format_key_combo_display(k))
        }
        "url" => {
            let u = act.target.as_deref().unwrap_or("");
            let short = u
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_start_matches("www.");
            format!("网页：{}", short)
        }
        _ => format!("自定义：{}", act.r#type),
    }
}

unsafe fn sync_keymap_combo(cmb: HWND, act: Option<&ButtonAction>) {
    // Remove any previous dynamic custom entry at index IDX_CUSTOM_CURRENT
    loop {
        let cnt = SendMessageW(cmb, CB_GETCOUNT, WPARAM(0), LPARAM(0)).0 as usize;
        if cnt > IDX_CUSTOM_CURRENT {
            SendMessageW(cmb, CB_DELETESTRING, WPARAM(IDX_CUSTOM_CURRENT), LPARAM(0));
        } else {
            break;
        }
    }

    if let Some(idx) = preset_index_exact(act) {
        SendMessageW(cmb, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    } else if let Some(a) = act {
        let lbl = custom_action_label(a);
        let w = to_wide(&lbl);
        SendMessageW(cmb, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        SendMessageW(cmb, CB_SETCURSEL, WPARAM(IDX_CUSTOM_CURRENT), LPARAM(0));
    } else {
        SendMessageW(cmb, CB_SETCURSEL, WPARAM(ACTION_PRESETS.len() - 1), LPARAM(0));
    }
}

unsafe fn refresh_log_box(st: &GuiState) {
    let edit_log = snapshot_controls(st).edit_log;
    if edit_log == 0 {
        return;
    }
    let joined = st
        .ble
        .event_logs
        .lock()
        .map(|logs| logs.iter().cloned().collect::<Vec<_>>().join("\r\n"))
        .unwrap_or_default();
    let w = to_wide(&joined);
    let _ = SetWindowTextW(HWND(edit_log), PCWSTR(w.as_ptr()));
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            if let Some(st) = GUI_STATE.get() {
                let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
                let font_name = to_wide("Microsoft YaHei UI");
                let font_reg = CreateFontW(
                    -sc(13, dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
                    0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                    PCWSTR(font_name.as_ptr()),
                );
                let font_bold = CreateFontW(
                    -sc(13, dpi), 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
                    0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                    PCWSTR(font_name.as_ptr()),
                );
                let bg_brush = CreateSolidBrush(rgb(245, 247, 250));
                let white_brush = CreateSolidBrush(rgb(255, 255, 255));

                // Store brushes & dpi FIRST so WM_CTLCOLORSTATIC has them ready
                if let Ok(mut c) = st.controls.lock() {
                    c.dpi = dpi;
                    c.bg_brush = bg_brush.0;
                    c.white_brush = white_brush.0;
                }

                // Top navigation tabs
                let _ = create_ctrl(hwnd, "BUTTON", "实时测试 Demo", WS_VISIBLE.0 | BS_PUSHBUTTON as u32 | WS_TABSTOP.0, 20, 14, 148, 32, ID_TAB_DEMO, font_bold, dpi);
                let _ = create_ctrl(hwnd, "BUTTON", "语音与系统设置", WS_VISIBLE.0 | BS_PUSHBUTTON as u32 | WS_TABSTOP.0, 178, 14, 148, 32, ID_TAB_SETTINGS, font_bold, dpi);
                let _ = create_ctrl(hwnd, "BUTTON", "按键映射 (14键)", WS_VISIBLE.0 | BS_PUSHBUTTON as u32 | WS_TABSTOP.0, 336, 14, 148, 32, ID_TAB_KEYMAP, font_bold, dpi);

                // Tab 0: Demo controls
                let edit_test = create_ctrl(
                    hwnd, "EDIT", "",
                    WS_BORDER.0 | WS_VSCROLL.0 | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | WS_TABSTOP.0,
                    306, 246, 488, 96, ID_BTN_CLEAR_TEXT + 50, font_reg, dpi,
                );
                let btn_clear_text = create_ctrl(hwnd, "BUTTON", "清空文本", BS_PUSHBUTTON as u32, 706, 214, 88, 26, ID_BTN_CLEAR_TEXT, font_reg, dpi);
                let btn_clear_log = create_ctrl(hwnd, "BUTTON", "清空日志", BS_PUSHBUTTON as u32, 706, 354, 88, 26, ID_BTN_CLEAR_LOG, font_reg, dpi);
                let edit_log = create_ctrl(
                    hwnd, "EDIT", "",
                    WS_BORDER.0 | WS_VSCROLL.0 | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | ES_READONLY as u32,
                    306, 386, 488, 166, ID_BTN_CLEAR_LOG + 50, font_reg, dpi,
                );

                // Tab 1: Settings controls
                let chk_enabled = create_ctrl(hwnd, "BUTTON", "启用遥控器按键与语音控制", BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 36, 172, 420, 28, ID_CHK_ENABLED, font_reg, dpi);
                let chk_autostart = create_ctrl(hwnd, "BUTTON", "开机自动启动（登录 Windows 后静默驻留托盘）", BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 36, 212, 480, 28, ID_CHK_AUTOSTART, font_reg, dpi);
                let chk_tap_talk = create_ctrl(hwnd, "BUTTON", "点按免提模式（按一下开始说，再按一下结束）", BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 36, 252, 480, 28, ID_CHK_TAP_TALK, font_reg, dpi);
                let chk_auto_mic = create_ctrl(hwnd, "BUTTON", "说话时自动切默认录音麦到 CABLE Output，松手还原", BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 36, 292, 500, 28, ID_CHK_AUTO_MIC, font_reg, dpi);
                let lbl_voice_mode = create_ctrl(hwnd, "STATIC", "语音触发快捷键：", 0, 36, 348, 130, 24, 0, font_reg, dpi);
                let cmb_voice_mode = create_ctrl(hwnd, "COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0, 170, 344, 340, 200, ID_CMB_VOICE_MODE, font_reg, dpi);
                for &(_, label) in &VOICE_MODES {
                    let w = to_wide(label);
                    SendMessageW(cmb_voice_mode, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
                }
                let btn_dl_vbcable = create_ctrl(hwnd, "BUTTON", "下载 VB-Cable 虚拟声卡", BS_PUSHBUTTON as u32, 588, 98, 190, 32, ID_BTN_DL_VBCABLE, font_reg, dpi);
                let btn_fix_speaker = create_ctrl(hwnd, "BUTTON", "一键恢复电脑默认扬声器", BS_PUSHBUTTON as u32, 36, 404, 210, 32, ID_BTN_FIX_SPEAKER, font_reg, dpi);

                // Tab 2: 14-button Keymap Grid
                let mut keymap_labels = Vec::new();
                let mut keymap_combos = Vec::new();
                let mut keymap_custom_btns = Vec::new();
                for (i, &(_, disp)) in BUTTON_LIST.iter().enumerate() {
                    let col = i / 7;
                    let row = i % 7;
                    let x_base = if col == 0 { 22 } else { 418 };
                    let y = 78 + (row as i32) * 56;
                    let lbl = create_ctrl(hwnd, "STATIC", disp, 0, x_base, y + 5, 78, 24, 0, font_reg, dpi);
                    let cmb = create_ctrl(
                        hwnd, "COMBOBOX", "",
                        CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                        x_base + 80, y, 234, 280, ID_KEYMAP_BASE + i as i32, font_reg, dpi,
                    );
                    for p in &ACTION_PRESETS {
                        let w = to_wide(p.label);
                        SendMessageW(cmb, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
                    }
                    let pick_app_w = to_wide("▶ 自定义：选择具体 APP...");
                    SendMessageW(cmb, CB_ADDSTRING, WPARAM(0), LPARAM(pick_app_w.as_ptr() as isize));
                    let pick_hk_w = to_wide("▶ 自定义：录制键盘快捷键...");
                    SendMessageW(cmb, CB_ADDSTRING, WPARAM(0), LPARAM(pick_hk_w.as_ptr() as isize));

                    let btn_custom = create_ctrl(
                        hwnd, "BUTTON", "自定义",
                        BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                        x_base + 320, y, 58, 25, ID_KEYMAP_CUSTOM_BASE + i as i32, font_reg, dpi,
                    );
                    keymap_labels.push(lbl.0);
                    keymap_combos.push(cmb.0);
                    keymap_custom_btns.push(btn_custom.0);
                }
                let btn_reset_keys = create_ctrl(hwnd, "BUTTON", "恢复默认按键映射", BS_PUSHBUTTON as u32, 22, 514, 156, 32, ID_BTN_RESET_KEYS, font_reg, dpi);
                let btn_open_cfg = create_ctrl(hwnd, "BUTTON", "打开 config.json", BS_PUSHBUTTON as u32, 190, 514, 146, 32, ID_BTN_OPEN_CFG, font_reg, dpi);

                if let Ok(mut c) = st.controls.lock() {
                    c.edit_test = edit_test.0;
                    c.edit_log = edit_log.0;
                    c.btn_clear_text = btn_clear_text.0;
                    c.btn_clear_log = btn_clear_log.0;
                    c.chk_enabled = chk_enabled.0;
                    c.chk_autostart = chk_autostart.0;
                    c.chk_tap_talk = chk_tap_talk.0;
                    c.chk_auto_mic = chk_auto_mic.0;
                    c.lbl_voice_mode = lbl_voice_mode.0;
                    c.cmb_voice_mode = cmb_voice_mode.0;
                    c.btn_dl_vbcable = btn_dl_vbcable.0;
                    c.btn_fix_speaker = btn_fix_speaker.0;
                    c.keymap_labels = keymap_labels;
                    c.keymap_combos = keymap_combos;
                    c.keymap_custom_btns = keymap_custom_btns;
                    c.btn_reset_keys = btn_reset_keys.0;
                    c.btn_open_cfg = btn_open_cfg.0;
                }

                switch_tab(hwnd, st, 0);
                let _ = SetTimer(hwnd, 1, 70, None);
            }
            LRESULT(0)
        }
        WM_INPUT => {
            if let Some(st) = GUI_STATE.get() {
                handle_raw_input(st, lparam);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if let Some(st) = GUI_STATE.get() {
                let ver = st.ble.ui_version.load(Ordering::Relaxed);
                if ver != st.last_ui_ver.load(Ordering::Relaxed) {
                    st.last_ui_ver.store(ver, Ordering::Relaxed);
                    refresh_log_box(st);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            if let Some(st) = GUI_STATE.get() {
                let c = snapshot_controls(st);
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as isize);
                // Read-only EDIT (edit_log) also sends WM_CTLCOLORSTATIC — MUST use OPAQUE white background to prevent text ghosting!
                if lparam.0 == c.edit_log && c.white_brush != 0 {
                    SetBkMode(hdc, OPAQUE);
                    SetBkColor(hdc, rgb(255, 255, 255));
                    return LRESULT(c.white_brush);
                }
                if c.bg_brush != 0 {
                    SetBkMode(hdc, TRANSPARENT);
                    return LRESULT(c.bg_brush);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_window(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if let Some(st) = GUI_STATE.get() {
                handle_gui_command(hwnd, st, id, code);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn handle_gui_command(hwnd: HWND, st: &GuiState, id: i32, code: u32) {
    let c = snapshot_controls(st);
    if code == BN_CLICKED {
        match id {
            ID_TAB_DEMO => switch_tab(hwnd, st, 0),
            ID_TAB_SETTINGS => switch_tab(hwnd, st, 1),
            ID_TAB_KEYMAP => switch_tab(hwnd, st, 2),
            ID_BTN_CLEAR_TEXT => {
                let empty = to_wide("");
                let _ = SetWindowTextW(HWND(c.edit_test), PCWSTR(empty.as_ptr()));
            }
            ID_BTN_CLEAR_LOG => {
                st.ble.clear_logs();
                refresh_log_box(st);
            }
            ID_BTN_DL_VBCABLE => {
                input::open_target("https://vb-audio.com/Cable/");
            }
            ID_BTN_FIX_SPEAKER => {
                if let Some(name) = crate::audio::restore_physical_playback_device() {
                    st.ble.push_log(&format!("已将系统默认扬声器恢复为: {}", name));
                } else {
                    st.ble.push_log("未找到其他物理扬声器，请在 Windows 声音设置中手动选择");
                }
                let _ = InvalidateRect(hwnd, None, true);
            }
            ID_BTN_OPEN_CFG => {
                let path = BridgeConfig::file_path();
                input::open_target(&path.to_string_lossy());
            }
            ID_BTN_RESET_KEYS => {
                if let Ok(mut cfg) = st.config.lock() {
                    cfg.buttons = BridgeConfig::default().buttons;
                    cfg.save();
                }
                sync_controls_from_config(st);
            }
            ID_CHK_ENABLED => {
                let on = SendMessageW(HWND(c.chk_enabled), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                st.ble.is_bridge_enabled.store(on, Ordering::SeqCst);
                st.ble.push_log(if on { "已恢复遥控器控制" } else { "已暂停遥控器控制" });
            }
            ID_CHK_AUTOSTART => {
                let on = SendMessageW(HWND(c.chk_autostart), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                autostart::set_enabled(on);
                st.ble.push_log(if on { "已开启开机自动启动" } else { "已关闭开机自动启动" });
            }
            ID_CHK_TAP_TALK => {
                let on = SendMessageW(HWND(c.chk_tap_talk), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                if let Ok(mut cfg) = st.config.lock() {
                    cfg.tap_to_talk = on;
                    cfg.save();
                }
                st.ble.tap_caps_dirty.store(true, Ordering::SeqCst);
            }
            ID_CHK_AUTO_MIC => {
                let on = SendMessageW(HWND(c.chk_auto_mic), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                if let Ok(mut cfg) = st.config.lock() {
                    cfg.auto_switch_mic = on;
                    cfg.save();
                }
            }
            _ if id >= ID_KEYMAP_CUSTOM_BASE && id < ID_KEYMAP_CUSTOM_BASE + BUTTON_LIST.len() as i32 => {
                let btn_idx = (id - ID_KEYMAP_CUSTOM_BASE) as usize;
                open_custom_action_menu(hwnd, st, &c, btn_idx);
            }
            _ => {}
        }
    } else if code == CBN_SELCHANGE {
        if id == ID_CMB_VOICE_MODE {
            let idx = SendMessageW(HWND(c.cmb_voice_mode), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
            if let Some(&(mode_id, _)) = VOICE_MODES.get(idx) {
                if let Ok(mut cfg) = st.config.lock() {
                    cfg.voice_mode = mode_id.into();
                    cfg.save();
                }
            }
        } else if id >= ID_KEYMAP_BASE && id < ID_KEYMAP_BASE + BUTTON_LIST.len() as i32 {
            let btn_idx = (id - ID_KEYMAP_BASE) as usize;
            if let Some(&cmb) = c.keymap_combos.get(btn_idx) {
                let sel = SendMessageW(HWND(cmb), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                if sel < ACTION_PRESETS.len() {
                    let p = &ACTION_PRESETS[sel];
                    let act = ButtonAction {
                        r#type: p.r#type.into(),
                        key: p.key.map(|s| s.into()),
                        action: p.action.map(|s| s.into()),
                        target: p.target.map(|s| s.into()),
                        label: None,
                    };
                    if let Ok(mut cfg) = st.config.lock() {
                        cfg.buttons.insert(BUTTON_LIST[btn_idx].0.into(), act.clone());
                        cfg.save();
                    }
                    sync_keymap_combo(HWND(cmb), Some(&act));
                } else if sel == IDX_PICK_APP {
                    run_app_picker_for_button(hwnd, st, &c, btn_idx);
                } else if sel == IDX_PICK_HOTKEY {
                    run_hotkey_picker_for_button(hwnd, st, &c, btn_idx);
                }
            }
        }
    }
}

unsafe fn open_custom_action_menu(hwnd: HWND, st: &GuiState, c: &GuiControls, btn_idx: usize) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let item1 = to_wide("打开具体 APP（已安装应用 / 浏览 .exe）...");
    let item2 = to_wide("自定义键盘快捷键（录制组合键）...");
    let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(item1.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(item2.as_ptr()));

    let mut rc = RECT::default();
    let (x, y) = if let Some(&btn_h) = c.keymap_custom_btns.get(btn_idx) {
        if GetWindowRect(HWND(btn_h), &mut rc).is_ok() {
            (rc.left, rc.bottom)
        } else {
            (200, 200)
        }
    } else {
        (200, 200)
    };

    SetForegroundWindow(hwnd);
    let chosen = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD,
        x,
        y,
        0,
        hwnd,
        None,
    )
    .0 as usize;
    let _ = DestroyMenu(menu);

    match chosen {
        1 => run_app_picker_for_button(hwnd, st, c, btn_idx),
        2 => run_hotkey_picker_for_button(hwnd, st, c, btn_idx),
        _ => {}
    }
}

unsafe fn run_app_picker_for_button(hwnd: HWND, st: &GuiState, c: &GuiControls, btn_idx: usize) {
    let (btn_key, btn_disp) = BUTTON_LIST[btn_idx];
    let current = st
        .config
        .lock()
        .ok()
        .and_then(|cfg| cfg.buttons.get(btn_key).cloned());

    if let Some((app_name, app_target)) =
        app_picker::show_app_picker_dialog(hwnd, btn_disp, current.as_ref())
    {
        let act = ButtonAction {
            r#type: "app".into(),
            key: None,
            action: None,
            target: Some(app_target.clone()),
            label: Some(app_name.clone()),
        };
        if let Ok(mut cfg) = st.config.lock() {
            cfg.buttons.insert(btn_key.into(), act.clone());
            cfg.save();
        }
        st.ble.push_log(&format!("已将「{}」绑定为应用：{}", btn_disp, app_name));
        if let Some(&cmb) = c.keymap_combos.get(btn_idx) {
            sync_keymap_combo(HWND(cmb), Some(&act));
        }
    } else if let Some(&cmb) = c.keymap_combos.get(btn_idx) {
        sync_keymap_combo(HWND(cmb), current.as_ref());
    }
}

unsafe fn run_hotkey_picker_for_button(hwnd: HWND, st: &GuiState, c: &GuiControls, btn_idx: usize) {
    let (btn_key, btn_disp) = BUTTON_LIST[btn_idx];
    let current = st
        .config
        .lock()
        .ok()
        .and_then(|cfg| cfg.buttons.get(btn_key).cloned());

    if let Some(combo_spec) = app_picker::show_hotkey_dialog(hwnd, btn_disp, current.as_ref()) {
        let act = ButtonAction {
            r#type: "key".into(),
            key: Some(combo_spec.clone()),
            action: None,
            target: None,
            label: None,
        };
        if let Ok(mut cfg) = st.config.lock() {
            cfg.buttons.insert(btn_key.into(), act.clone());
            cfg.save();
        }
        st.ble.push_log(&format!(
            "已将「{}」绑定为快捷键：{}",
            btn_disp,
            input::format_key_combo_display(&combo_spec)
        ));
        if let Some(&cmb) = c.keymap_combos.get(btn_idx) {
            sync_keymap_combo(HWND(cmb), Some(&act));
        }
    } else if let Some(&cmb) = c.keymap_combos.get(btn_idx) {
        sync_keymap_combo(HWND(cmb), current.as_ref());
    }
}

unsafe fn paint_window(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);

    let bg = CreateSolidBrush(rgb(245, 247, 250));
    FillRect(hdc, &rc, bg);
    let _ = DeleteObject(bg);

    if let Some(st) = GUI_STATE.get() {
        let dpi = snapshot_controls(st).dpi.max(96);
        let tab = st.active_tab.lock().map(|t| *t).unwrap_or(0);

        // Clean top header separator + active tab accent bar
        let sep = CreateSolidBrush(rgb(220, 226, 235));
        let sep_rc = RECT { left: 0, top: sc(58, dpi), right: rc.right, bottom: sc(59, dpi) };
        FillRect(hdc, &sep_rc, sep);
        let _ = DeleteObject(sep);

        let accent = CreateSolidBrush(rgb(14, 165, 233));
        let tab_x = match tab {
            0 => 20,
            1 => 178,
            _ => 336,
        };
        let acc_rc = RECT {
            left: sc(tab_x, dpi),
            top: sc(54, dpi),
            right: sc(tab_x + 148, dpi),
            bottom: sc(58, dpi),
        };
        FillRect(hdc, &acc_rc, accent);
        let _ = DeleteObject(accent);

        let font_name = to_wide("Microsoft YaHei UI");
        let f_title = CreateFontW(
            -sc(15, dpi), 0, 0, 0, FW_BOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
            0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );
        let f_small = CreateFontW(
            -sc(12, dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
            0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );
        SetBkMode(hdc, TRANSPARENT);

        if tab == 0 {
            paint_demo_tab(hdc, st, f_title, f_small, dpi);
        } else if tab == 1 {
            paint_settings_tab(hdc, st, f_title, f_small, dpi);
        } else if tab == 2 {
            paint_keymap_tab(hdc, f_small, dpi);
        }

        let _ = DeleteObject(f_title);
        let _ = DeleteObject(f_small);
    }

    EndPaint(hwnd, &ps);
}

unsafe fn draw_pill(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    label: &str,
    active: bool,
    active_color: COLORREF,
    font: HFONT,
    dpi: i32,
) {
    let sx = sc(x, dpi);
    let sy = sc(y, dpi);
    let sw = sc(w, dpi);
    let sh = sc(h, dpi);
    let sr = sc(radius, dpi);

    let fill = CreateSolidBrush(if active { active_color } else { rgb(252, 253, 255) });
    let pen = CreatePen(PS_SOLID, if active { 2 } else { 1 }, if active { active_color } else { rgb(198, 206, 218) });
    let old_b = SelectObject(hdc, fill);
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, sx, sy, sx + sw, sy + sh, sr, sr);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(fill);
    let _ = DeleteObject(pen);

    let old_f = SelectObject(hdc, font);
    SetTextColor(hdc, if active { rgb(255, 255, 255) } else { rgb(30, 41, 59) });
    let mut r = RECT { left: sx, top: sy, right: sx + sw, bottom: sy + sh };
    draw_text(hdc, label, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, old_f);
}

unsafe fn paint_demo_tab(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    st: &GuiState,
    f_title: HFONT,
    f_small: HFONT,
    dpi: i32,
) {
    let pressed = st.ble.pressed_buttons.lock().map(|s| s.clone()).unwrap_or_default();
    let voice_on = st.ble.is_streaming_voice.load(Ordering::SeqCst);
    let blue = rgb(14, 165, 233);
    let green = rgb(34, 197, 94);
    let red = rgb(239, 68, 68);
    let orange = rgb(249, 115, 22);
    let purple = rgb(139, 92, 246);

    // Title above remote
    let old_f = SelectObject(hdc, f_title);
    SetTextColor(hdc, rgb(15, 23, 42));
    let mut r = RECT { left: sc(20, dpi), top: sc(70, dpi), right: sc(282, dpi), bottom: sc(96, dpi) };
    draw_text(hdc, "AirWand 实时按键面板", &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, old_f);

    // Remote pill body
    let body_b = CreateSolidBrush(rgb(232, 237, 244));
    let body_p = CreatePen(PS_SOLID, 2, rgb(196, 205, 218));
    let ob = SelectObject(hdc, body_b);
    let op = SelectObject(hdc, body_p);
    let _ = RoundRect(hdc, sc(42, dpi), sc(104, dpi), sc(222, dpi), sc(510, dpi), sc(60, dpi), sc(60, dpi));
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(body_b);
    let _ = DeleteObject(body_p);

    // Circular D-pad ring
    let ring_b = CreateSolidBrush(rgb(245, 248, 252));
    let ring_p = CreatePen(PS_SOLID, 2, rgb(203, 213, 225));
    let ob2 = SelectObject(hdc, ring_b);
    let op2 = SelectObject(hdc, ring_p);
    let _ = Ellipse(hdc, sc(66, dpi), sc(122, dpi), sc(198, dpi), sc(254, dpi));
    SelectObject(hdc, ob2);
    SelectObject(hdc, op2);
    let _ = DeleteObject(ring_b);
    let _ = DeleteObject(ring_p);

    // D-pad buttons
    draw_pill(hdc, 114, 128, 36, 28, 14, "▲", pressed.contains("up"), blue, f_small, dpi);
    draw_pill(hdc, 72, 170, 28, 36, 14, "◀", pressed.contains("left"), blue, f_small, dpi);
    draw_pill(hdc, 110, 166, 44, 44, 44, "OK", pressed.contains("ok"), green, f_small, dpi);
    draw_pill(hdc, 164, 170, 28, 36, 14, "▶", pressed.contains("right"), blue, f_small, dpi);
    draw_pill(hdc, 114, 218, 36, 28, 14, "▼", pressed.contains("down"), blue, f_small, dpi);

    // Lower 4 rows
    draw_pill(hdc, 58, 272, 68, 36, 18, "返回", pressed.contains("back"), blue, f_small, dpi);
    draw_pill(hdc, 138, 272, 68, 36, 18, "语音", pressed.contains("voice") || voice_on, red, f_small, dpi);

    draw_pill(hdc, 58, 320, 68, 36, 18, "主页", pressed.contains("home"), blue, f_small, dpi);
    draw_pill(hdc, 138, 320, 68, 36, 18, "静音", pressed.contains("mute"), blue, f_small, dpi);

    draw_pill(hdc, 58, 368, 68, 36, 18, "YouTube", pressed.contains("youtube"), red, f_small, dpi);
    draw_pill(hdc, 138, 368, 68, 36, 18, "Netflix", pressed.contains("netflix"), red, f_small, dpi);

    draw_pill(hdc, 58, 416, 68, 36, 18, "电源", pressed.contains("power"), orange, f_small, dpi);
    draw_pill(hdc, 138, 416, 68, 36, 18, "输入", pressed.contains("input"), purple, f_small, dpi);

    // Side volume rocker
    draw_pill(hdc, 232, 168, 42, 54, 14, "音+", pressed.contains("volume_up"), blue, f_small, dpi);
    draw_pill(hdc, 232, 232, 42, 54, 14, "音-", pressed.contains("volume_down"), blue, f_small, dpi);

    // Last pressed button label under remote
    let last_btn = st.ble.last_button_text.lock().map(|s| s.clone()).unwrap_or_default();
    let old_f2 = SelectObject(hdc, f_small);
    SetTextColor(hdc, rgb(71, 85, 105));
    let mut r_last = RECT { left: sc(16, dpi), top: sc(522, dpi), right: sc(286, dpi), bottom: sc(550, dpi) };
    draw_text(hdc, &last_btn, &mut r_last, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, old_f2);

    // Right side top card: Status + Live 28-bar Voice Waveform
    let card_b = CreateSolidBrush(rgb(255, 255, 255));
    let card_p = CreatePen(PS_SOLID, 1, rgb(218, 225, 234));
    let ocb = SelectObject(hdc, card_b);
    let ocp = SelectObject(hdc, card_p);
    let _ = RoundRect(hdc, sc(306, dpi), sc(74, dpi), sc(794, dpi), sc(200, dpi), sc(14, dpi), sc(14, dpi));
    SelectObject(hdc, ocb);
    SelectObject(hdc, ocp);
    let _ = DeleteObject(card_b);
    let _ = DeleteObject(card_p);

    let connected = st.ble.is_connected.load(Ordering::SeqCst);
    let dot_b = CreateSolidBrush(if connected { green } else { orange });
    let od = SelectObject(hdc, dot_b);
    let _ = Ellipse(hdc, sc(320, dpi), sc(86, dpi), sc(332, dpi), sc(98, dpi));
    SelectObject(hdc, od);
    let _ = DeleteObject(dot_b);

    let ble_txt = format!("{}  |  虚拟麦：{}", st.ble.get_status(), st.audio.connected_device_label());
    let of3 = SelectObject(hdc, f_small);
    SetTextColor(hdc, rgb(30, 41, 59));
    let mut r_st = RECT { left: sc(340, dpi), top: sc(82, dpi), right: sc(784, dpi), bottom: sc(102, dpi) };
    draw_text(hdc, &ble_txt, &mut r_st, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Waveform background
    let wf_bg = CreateSolidBrush(rgb(241, 245, 249));
    let wf_rc = RECT { left: sc(320, dpi), top: sc(110, dpi), right: sc(780, dpi), bottom: sc(166, dpi) };
    FillRect(hdc, &wf_rc, wf_bg);
    let _ = DeleteObject(wf_bg);

    // 28 live waveform bars
    let levels: Vec<f32> = st.ble.voice_levels.lock().map(|q| q.iter().copied().collect()).unwrap_or_default();
    let bar_b = CreateSolidBrush(if voice_on { red } else { rgb(148, 163, 184) });
    for (i, &lvl) in levels.iter().take(28).enumerate() {
        let h = ((lvl * 48.0) as i32).max(4);
        let bx = 330 + (i as i32) * 16;
        let mid_y = 138;
        let brc = RECT {
            left: sc(bx, dpi),
            top: sc(mid_y - h / 2, dpi),
            right: sc(bx + 9, dpi),
            bottom: sc(mid_y + h / 2, dpi),
        };
        FillRect(hdc, &brc, bar_b);
    }
    let _ = DeleteObject(bar_b);

    let vinfo = st.ble.last_voice_info.lock().map(|s| s.clone()).unwrap_or_default();
    SetTextColor(hdc, if voice_on { red } else { rgb(71, 85, 105) });
    let mut r_vi = RECT { left: sc(320, dpi), top: sc(172, dpi), right: sc(784, dpi), bottom: sc(194, dpi) };
    draw_text(hdc, &vinfo, &mut r_vi, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Section titles
    SetTextColor(hdc, rgb(15, 23, 42));
    let mut r_tb = RECT { left: sc(306, dpi), top: sc(216, dpi), right: sc(696, dpi), bottom: sc(240, dpi) };
    draw_text(hdc, "快速语音输入测试框（点一下框内按语音键说话）", &mut r_tb, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let mut r_lg = RECT { left: sc(306, dpi), top: sc(356, dpi), right: sc(696, dpi), bottom: sc(380, dpi) };
    draw_text(hdc, "实时事件日志", &mut r_lg, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, of3);
}

unsafe fn paint_settings_tab(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    st: &GuiState,
    f_title: HFONT,
    f_small: HFONT,
    dpi: i32,
) {
    let card_b = CreateSolidBrush(rgb(255, 255, 255));
    let card_p = CreatePen(PS_SOLID, 1, rgb(218, 225, 234));
    let ob = SelectObject(hdc, card_b);
    let op = SelectObject(hdc, card_p);
    let _ = RoundRect(hdc, sc(24, dpi), sc(76, dpi), sc(794, dpi), sc(150, dpi), sc(12, dpi), sc(12, dpi));
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(card_b);
    let _ = DeleteObject(card_p);

    let of1 = SelectObject(hdc, f_title);
    SetTextColor(hdc, rgb(15, 23, 42));
    let mut r1 = RECT { left: sc(40, dpi), top: sc(86, dpi), right: sc(570, dpi), bottom: sc(112, dpi) };
    draw_text(hdc, &format!("遥控器状态：{}", st.ble.get_status()), &mut r1, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, of1);

    let of2 = SelectObject(hdc, f_small);
    SetTextColor(hdc, rgb(71, 85, 105));
    let mut r2 = RECT { left: sc(40, dpi), top: sc(118, dpi), right: sc(570, dpi), bottom: sc(142, dpi) };
    draw_text(hdc, &format!("虚拟麦克风：{}", st.audio.connected_device_label()), &mut r2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let kbd_line = format!(
        "虚拟键盘：{}  |  按键拦截：{}",
        usbip_kbd::global().status_label(),
        st.wudf_tap.status_label()
    );
    SetTextColor(hdc, rgb(30, 64, 175));
    let mut r_drv = RECT { left: sc(36, dpi), top: sc(450, dpi), right: sc(790, dpi), bottom: sc(474, dpi) };
    draw_text(hdc, &kbd_line, &mut r_drv, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let tip = if let Some(cable_name) = crate::audio::is_default_playback_cable() {
        format!("⚠ 提示：系统默认播放设备当前是 {}，请点击上方按钮恢复物理扬声器", cable_name)
    } else {
        "提示：使用豆包输入法时，请在豆包设置中开启「全局唤起语音」并选「长按右 Alt」。".into()
    };
    SetTextColor(hdc, rgb(100, 116, 139));
    let mut r3 = RECT { left: sc(36, dpi), top: sc(478, dpi), right: sc(790, dpi), bottom: sc(502, dpi) };
    draw_text(hdc, &tip, &mut r3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, of2);
}

unsafe fn paint_keymap_tab(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    f_small: HFONT,
    dpi: i32,
) {
    let of = SelectObject(hdc, f_small);
    SetTextColor(hdc, rgb(100, 116, 139));
    let mut r = RECT {
        left: sc(22, dpi),
        top: sc(476, dpi),
        right: sc(800, dpi),
        bottom: sc(500, dpi),
    };
    draw_text(
        hdc,
        "提示：点每行右侧「自定义」或下拉框底部，可绑定具体 APP（已开自动切前台）或录制任意组合键",
        &mut r,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(hdc, of);
}
