use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_ADD, VK_BACK,
    VK_CAPITAL, VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5,
    VK_H, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MULTIPLY, VK_NEXT,
    VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RCONTROL, VK_RETURN,
    VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SNAPSHOT, VK_SPACE, VK_SUBTRACT, VK_TAB,
    VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, ASFW_ANY, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, WS_EX_TOOLWINDOW,
};

use crate::config::ButtonAction;
use crate::logger;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_UP
            | VK_DOWN
            | VK_LEFT
            | VK_RIGHT
            | VK_LWIN
            | VK_RWIN
            | VK_RMENU
            | VK_RCONTROL
            | VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_SNAPSHOT
            | VK_DIVIDE
            | VK_VOLUME_UP
            | VK_VOLUME_DOWN
            | VK_VOLUME_MUTE
            | VK_MEDIA_PLAY_PAUSE
            | VK_MEDIA_NEXT_TRACK
            | VK_MEDIA_PREV_TRACK
    )
}

fn send_vk(vk: VIRTUAL_KEY, key_up: bool) {
    // Prefer hardware-level USB/IP HID keyboard (LLKHF_INJECTED = 0 -> works with DoubaoIME & admin apps!)
    if crate::usbip_kbd::global().send_vk(vk.0, key_up) {
        return;
    }
    send_vk_win32(vk, key_up);
}

fn send_vk_win32(vk: VIRTUAL_KEY, key_up: bool) {
    unsafe {
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if is_extended_vk(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        let scan = MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16;
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn tap_combo(keys: &[VIRTUAL_KEY]) {
    for &vk in keys {
        send_vk(vk, false);
        thread::sleep(Duration::from_millis(12));
    }
    thread::sleep(Duration::from_millis(50));
    for &vk in keys.iter().rev() {
        send_vk(vk, true);
        thread::sleep(Duration::from_millis(12));
    }
}

/// Explicitly release all modifier keys on BOTH USB/IP virtual keyboard and Win32 SendInput.
pub fn release_all_modifiers() {
    crate::usbip_kbd::global().release_all();
    send_vk_win32(VK_LWIN, true);
    send_vk_win32(VK_RWIN, true);
    send_vk_win32(VK_LCONTROL, true);
    send_vk_win32(VK_RCONTROL, true);
    send_vk_win32(VK_CONTROL, true);
    send_vk_win32(VK_LMENU, true);
    send_vk_win32(VK_RMENU, true);
    send_vk_win32(VK_LSHIFT, true);
    send_vk_win32(VK_RSHIFT, true);
}

static HOLDING_MODIFIERS: AtomicBool = AtomicBool::new(false);

/// Start or stop Windows voice dictation based on configured voice_mode.
pub fn trigger_voice_dictation(mode: &str, start: bool) {
    let via = if crate::usbip_kbd::global().is_ready() {
        "USB/IP"
    } else {
        "SendInput"
    };
    logger::log_line(&format!("[VoiceTrigger] via={} mode={} start={}", via, mode, start));
    match mode {
        // DoubaoIME Hold-to-Talk: hold Right Alt (VK_RMENU, HID mod 0x40) — works natively via USB/IP!
        "doubao_ralt" | "ralt_hold" => {
            if start {
                HOLDING_MODIFIERS.store(true, Ordering::SeqCst);
                send_vk(VK_RMENU, false);
            } else {
                if HOLDING_MODIFIERS.swap(false, Ordering::SeqCst) {
                    send_vk(VK_RMENU, true);
                }
                release_all_modifiers();
            }
        }
        // DoubaoIME Hands-Free Toggle: tap Right Alt + Space — works natively via USB/IP!
        "doubao_ralt_space" | "doubao_ctrl_win_space" => {
            tap_combo(&[VK_RMENU, VK_SPACE]);
            if !start {
                release_all_modifiers();
            }
        }
        // Windows 11 built-in Voice Typing (Win + H toggles on/off)
        "win_h" => {
            tap_combo(&[VK_LWIN, VK_H]);
            if !start {
                release_all_modifiers();
            }
        }
        // WeType (微信输入法) Hold-to-Talk: hold Left Ctrl + Left Win while speaking
        "wetype_ctrl_win" | "doubao_ctrl_win" => {
            if start {
                HOLDING_MODIFIERS.store(true, Ordering::SeqCst);
                send_vk(VK_LCONTROL, false);
                thread::sleep(Duration::from_millis(15));
                send_vk(VK_LWIN, false);
            } else {
                if HOLDING_MODIFIERS.swap(false, Ordering::SeqCst) {
                    send_vk(VK_LWIN, true);
                    thread::sleep(Duration::from_millis(15));
                    send_vk(VK_LCONTROL, true);
                }
                release_all_modifiers();
            }
        }
        // WeType (微信输入法) Ctrl + F5 toggle
        "wetype_ctrl_f5" => {
            tap_combo(&[VK_LCONTROL, VK_F5]);
            if !start {
                release_all_modifiers();
            }
        }
        // Alt + Space shortcut
        "alt_space" => {
            if start {
                tap_combo(&[VK_LMENU, VK_SPACE]);
            } else {
                release_all_modifiers();
            }
        }
        _ => {
            if !start {
                release_all_modifiers();
            }
        }
    }
}

pub fn open_target(target: &str) {
    unsafe {
        let op = to_wide("open");
        let file = to_wide(target);
        ShellExecuteW(
            HWND(0),
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Smart app launcher:
/// - For Win32 `.exe` / `.lnk` apps: if an existing visible window for this app is already running,
///   bring it straight to the foreground (restoring if minimized) instead of spawning a duplicate!
/// - Otherwise (closed, minimized to tray, or UWP `shell:AppsFolder\...`), launch via Explorer so
///   the app starts cleanly as the normal (non-elevated) desktop user even though AirWand runs as Admin.
pub fn launch_or_focus_app(target: &str, label: Option<&str>) {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return;
    }

    let lower = trimmed.to_lowercase();
    let is_uwp = lower.starts_with("shell:appsfolder\\");

    // Try focusing an already-running top-level window for desktop apps (.exe / .lnk)
    if !is_uwp {
        if let Some(hwnd) = find_existing_app_window(trimmed, label) {
            logger::log_line(&format!(
                "[Action] Focusing existing window 0x{:X} for app: {}",
                hwnd.0, trimmed
            ));
            bring_window_to_front(hwnd);
            return;
        }
    }

    logger::log_line(&format!("[Action] Launching app: {}", trimmed));

    unsafe {
        let op = to_wide("open");
        if is_uwp {
            // `explorer.exe shell:AppsFolder\...` works reliably from elevated processes and
            // natively focuses existing UWP/Store app windows.
            let explorer = to_wide("explorer.exe");
            let params = to_wide(trimmed);
            ShellExecuteW(
                HWND(0),
                PCWSTR(op.as_ptr()),
                PCWSTR(explorer.as_ptr()),
                PCWSTR(params.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            return;
        }

        // Launch .exe / .lnk through Explorer so the child app does not inherit Admin elevation
        // (preserving drag-and-drop, browser profiles, and UWP links). Fallback to direct ShellExecuteW.
        let explorer = to_wide("explorer.exe");
        let quoted = format!("\"{}\"", trimmed);
        let params = to_wide(&quoted);
        let res = ShellExecuteW(
            HWND(0),
            PCWSTR(op.as_ptr()),
            PCWSTR(explorer.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            let file = to_wide(trimmed);
            let dir_w = Path::new(trimmed)
                .parent()
                .and_then(|p| p.to_str())
                .map(to_wide);
            let dir_ptr = dir_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null());
            ShellExecuteW(
                HWND(0),
                PCWSTR(op.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                dir_ptr,
                SW_SHOWNORMAL,
            );
        }
    }
}

struct WindowSearchCtx {
    self_pid: u32,
    target_path_lower: String,
    target_exe_name: Option<String>,
    label_lower: Option<String>,
    exact_match: Option<HWND>,
    proc_match: Option<HWND>,
    title_match: Option<HWND>,
}

fn is_generic_host_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "explorer.exe"
            | "applicationframehost.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "conhost.exe"
            | "windowsterminal.exe"
            | "rundll32.exe"
            | "mshta.exe"
    )
}

unsafe fn query_process_image_path(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
    let _ = CloseHandle(h);
    if ok.is_ok() && len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

unsafe extern "system" fn enum_app_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut WindowSearchCtx);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    if GetWindow(hwnd, GW_OWNER).0 != 0 {
        return BOOL(1);
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }

    let mut tbuf = [0u16; 256];
    let tlen = GetWindowTextW(hwnd, &mut tbuf);
    if tlen <= 0 {
        return BOOL(1);
    }
    let title_lower = String::from_utf16_lossy(&tbuf[..tlen as usize]).to_lowercase();

    if let Some(proc_path) = query_process_image_path(pid) {
        let proc_lower = proc_path.to_lowercase();
        let proc_exe = Path::new(&proc_lower)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let proc_stem = Path::new(&proc_lower)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");

        // 1. Direct .exe path match or non-generic exe filename match
        if let Some(ref target_exe) = ctx.target_exe_name {
            if proc_lower == ctx.target_path_lower {
                ctx.exact_match = Some(hwnd);
                return BOOL(0);
            }
            if !is_generic_host_exe(target_exe) && proc_exe == target_exe {
                if ctx.exact_match.is_none() {
                    ctx.exact_match = Some(hwnd);
                }
            }
        }

        // 2. For .lnk shortcuts (or fallback), match by app label against process stem (preferred) or window title
        if let Some(ref lbl) = ctx.label_lower {
            if lbl.chars().count() >= 2 {
                if ctx.proc_match.is_none() && !is_generic_host_exe(proc_exe) && proc_stem == lbl {
                    ctx.proc_match = Some(hwnd);
                } else if ctx.title_match.is_none() && title_lower.contains(lbl.as_str()) {
                    ctx.title_match = Some(hwnd);
                }
            }
        }
    }

    BOOL(1)
}

fn find_existing_app_window(target: &str, label: Option<&str>) -> Option<HWND> {
    let target_lower = target.to_lowercase();
    let target_exe_name = if target_lower.ends_with(".exe") {
        Path::new(&target_lower)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
    } else {
        None
    };

    let derived_label = label
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Path::new(&target_lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        });

    let mut ctx = WindowSearchCtx {
        self_pid: unsafe { GetCurrentProcessId() },
        target_path_lower: target_lower,
        target_exe_name,
        label_lower: derived_label,
        exact_match: None,
        proc_match: None,
        title_match: None,
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_app_window_proc),
            LPARAM(&mut ctx as *mut WindowSearchCtx as isize),
        );
    }

    ctx.exact_match.or(ctx.proc_match).or(ctx.title_match)
}

fn bring_window_to_front(hwnd: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == hwnd && !IsIconic(hwnd).as_bool() {
            return;
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let cur_tid = GetCurrentThreadId();
        let fg_tid = if fg.0 != 0 {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_tgt = target_tid != 0 && target_tid != cur_tid && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_tgt {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

pub fn execute_button_action(action: &ButtonAction, pressed: bool) {
    match action.r#type.as_str() {
        "key" => {
            if let Some(ref k) = action.key {
                let keys = parse_key_combo(k);
                if keys.len() >= 2 {
                    if pressed {
                        tap_combo(&keys);
                    }
                } else if let Some(&vk) = keys.first() {
                    send_vk(vk, !pressed);
                }
            }
        }
        "media" => {
            if let Some(ref m) = action.action {
                if let Some(vk) = media_name_to_vk(m) {
                    send_vk(vk, !pressed);
                }
            }
        }
        "app" => {
            if pressed {
                if let Some(ref target) = action.target {
                    launch_or_focus_app(target, action.label.as_deref());
                }
            }
        }
        "url" => {
            if pressed {
                if let Some(ref target) = action.target {
                    logger::log_line(&format!("[Action] Opening URL: {}", target));
                    open_target(target);
                }
            }
        }
        "app_switcher" => {
            if pressed {
                app_switcher_step(false);
            }
        }
        _ => {}
    }
}

static SWITCHER_ACTIVE: AtomicBool = AtomicBool::new(false);
static SWITCHER_GEN: AtomicU64 = AtomicU64::new(0);

pub fn is_app_switcher_active() -> bool {
    SWITCHER_ACTIVE.load(Ordering::SeqCst)
}

pub fn app_switcher_step(backward: bool) {
    if !SWITCHER_ACTIVE.swap(true, Ordering::SeqCst) {
        send_vk(VK_LMENU, false); // Hold Alt down
        thread::sleep(Duration::from_millis(15));
    }
    if backward {
        send_vk(VK_LSHIFT, false);
        send_vk(VK_TAB, false);
        thread::sleep(Duration::from_millis(20));
        send_vk(VK_TAB, true);
        send_vk(VK_LSHIFT, true);
    } else {
        send_vk(VK_TAB, false);
        thread::sleep(Duration::from_millis(20));
        send_vk(VK_TAB, true);
    }

    let gen = SWITCHER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        if SWITCHER_GEN.load(Ordering::SeqCst) == gen && SWITCHER_ACTIVE.swap(false, Ordering::SeqCst) {
            send_vk(VK_LMENU, true);
        }
    });
}

pub fn app_switcher_confirm() {
    SWITCHER_GEN.fetch_add(1, Ordering::SeqCst);
    if SWITCHER_ACTIVE.swap(false, Ordering::SeqCst) {
        send_vk(VK_LMENU, true);
    }
}

pub fn app_switcher_cancel() {
    SWITCHER_GEN.fetch_add(1, Ordering::SeqCst);
    if SWITCHER_ACTIVE.swap(false, Ordering::SeqCst) {
        send_vk(VK_ESCAPE, false);
        thread::sleep(Duration::from_millis(20));
        send_vk(VK_ESCAPE, true);
        thread::sleep(Duration::from_millis(15));
        send_vk(VK_LMENU, true);
    }
}

pub fn parse_key_combo(spec: &str) -> Vec<VIRTUAL_KEY> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match trimmed.to_lowercase().as_str() {
        "alt_tab" => return vec![VK_LMENU, VK_TAB],
        "win_tab" => return vec![VK_LWIN, VK_TAB],
        _ => {}
    }
    let mut keys = Vec::new();
    for part in trimmed.split('+') {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(vk) = key_name_to_vk(tok) {
            keys.push(vk);
        }
    }
    keys
}

pub fn format_key_combo_display(spec: &str) -> String {
    let keys = parse_key_combo(spec);
    if keys.is_empty() {
        return spec.to_string();
    }
    keys.iter()
        .map(|vk| vk_to_display_name(vk.0).unwrap_or_else(|| format!("VK(0x{:02X})", vk.0)))
        .collect::<Vec<_>>()
        .join(" + ")
}

pub fn vk_to_config_name(vk: u16) -> Option<String> {
    match vk {
        0x11 | 0xA2 => Some("ctrl".into()),
        0xA3 => Some("rctrl".into()),
        0x10 | 0xA0 => Some("shift".into()),
        0xA1 => Some("rshift".into()),
        0x12 | 0xA4 => Some("alt".into()),
        0xA5 => Some("ralt".into()),
        0x5B => Some("win".into()),
        0x5C => Some("rwin".into()),
        0x41..=0x5A => Some(((vk as u8 as char).to_ascii_lowercase()).to_string()),
        0x30..=0x39 => Some((vk as u8 as char).to_string()),
        0x70..=0x7B => Some(format!("f{}", vk - 0x70 + 1)),
        0x26 => Some("up".into()),
        0x28 => Some("down".into()),
        0x25 => Some("left".into()),
        0x27 => Some("right".into()),
        0x0D => Some("return".into()),
        0x1B => Some("escape".into()),
        0x20 => Some("space".into()),
        0x09 => Some("tab".into()),
        0x08 => Some("backspace".into()),
        0x2E => Some("delete".into()),
        0x2D => Some("insert".into()),
        0x24 => Some("home".into()),
        0x23 => Some("end".into()),
        0x21 => Some("page_up".into()),
        0x22 => Some("page_down".into()),
        0x2C => Some("print_screen".into()),
        0x13 => Some("pause".into()),
        0x14 => Some("caps_lock".into()),
        0x91 => Some("scroll_lock".into()),
        0xBD => Some("minus".into()),
        0xBB => Some("equal".into()),
        0xDB => Some("lbracket".into()),
        0xDD => Some("rbracket".into()),
        0xDC => Some("backslash".into()),
        0xBA => Some("semicolon".into()),
        0xDE => Some("quote".into()),
        0xC0 => Some("grave".into()),
        0xBC => Some("comma".into()),
        0xBE => Some("period".into()),
        0xBF => Some("slash".into()),
        0x60..=0x69 => Some(format!("num{}", vk - 0x60)),
        0x6B => Some("num_add".into()),
        0x6D => Some("num_sub".into()),
        0x6A => Some("num_mul".into()),
        0x6F => Some("num_div".into()),
        0x6E => Some("num_dec".into()),
        _ => None,
    }
}

pub fn vk_to_display_name(vk: u16) -> Option<String> {
    match vk {
        0x11 | 0xA2 => Some("Ctrl".into()),
        0xA3 => Some("RCtrl".into()),
        0x10 | 0xA0 => Some("Shift".into()),
        0xA1 => Some("RShift".into()),
        0x12 | 0xA4 => Some("Alt".into()),
        0xA5 => Some("RAlt".into()),
        0x5B => Some("Win".into()),
        0x5C => Some("RWin".into()),
        0x41..=0x5A => Some((vk as u8 as char).to_string()),
        0x30..=0x39 => Some((vk as u8 as char).to_string()),
        0x70..=0x7B => Some(format!("F{}", vk - 0x70 + 1)),
        0x26 => Some("Up".into()),
        0x28 => Some("Down".into()),
        0x25 => Some("Left".into()),
        0x27 => Some("Right".into()),
        0x0D => Some("Enter".into()),
        0x1B => Some("Esc".into()),
        0x20 => Some("Space".into()),
        0x09 => Some("Tab".into()),
        0x08 => Some("Backspace".into()),
        0x2E => Some("Delete".into()),
        0x2D => Some("Insert".into()),
        0x24 => Some("Home".into()),
        0x23 => Some("End".into()),
        0x21 => Some("PageUp".into()),
        0x22 => Some("PageDown".into()),
        0x2C => Some("PrtSc".into()),
        0x13 => Some("Pause".into()),
        0x14 => Some("CapsLock".into()),
        0x91 => Some("ScrollLock".into()),
        0xBD => Some("-".into()),
        0xBB => Some("=".into()),
        0xDB => Some("[".into()),
        0xDD => Some("]".into()),
        0xDC => Some("\\".into()),
        0xBA => Some(";".into()),
        0xDE => Some("'".into()),
        0xC0 => Some("`".into()),
        0xBC => Some(",".into()),
        0xBE => Some(".".into()),
        0xBF => Some("/".into()),
        0x60..=0x69 => Some(format!("Num{}", vk - 0x60)),
        0x6B => Some("Num+".into()),
        0x6D => Some("Num-".into()),
        0x6A => Some("Num*".into()),
        0x6F => Some("Num/".into()),
        0x6E => Some("Num.".into()),
        _ => None,
    }
}

pub fn key_name_to_vk(name: &str) -> Option<VIRTUAL_KEY> {
    let lower = name.trim().to_lowercase();
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(VIRTUAL_KEY((b - b'a' + 0x41) as u16));
        }
        if b.is_ascii_digit() {
            return Some(VIRTUAL_KEY(b as u16));
        }
    }
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=12).contains(&n) {
                return Some(VIRTUAL_KEY(0x70 + n - 1));
            }
        }
    }
    if let Some(rest) = lower.strip_prefix("num") {
        if rest.len() == 1 {
            let b = rest.as_bytes()[0];
            if b.is_ascii_digit() {
                return Some(VIRTUAL_KEY(0x60 + (b - b'0') as u16));
            }
        }
    }
    match lower.as_str() {
        "ctrl" | "control" | "lctrl" => Some(VK_LCONTROL),
        "rctrl" => Some(VK_RCONTROL),
        "shift" | "lshift" => Some(VK_LSHIFT),
        "rshift" => Some(VK_RSHIFT),
        "alt" | "lalt" => Some(VK_LMENU),
        "ralt" => Some(VK_RMENU),
        "win" | "lwin" | "meta" | "super" => Some(VK_LWIN),
        "rwin" => Some(VK_RWIN),
        "up" => Some(VK_UP),
        "down" => Some(VK_DOWN),
        "left" => Some(VK_LEFT),
        "right" => Some(VK_RIGHT),
        "return" | "enter" => Some(VK_RETURN),
        "escape" | "esc" => Some(VK_ESCAPE),
        "space" => Some(VK_SPACE),
        "tab" => Some(VK_TAB),
        "backspace" | "back" => Some(VK_BACK),
        "delete" | "del" => Some(VK_DELETE),
        "insert" | "ins" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "page_up" | "pgup" | "pageup" => Some(VK_PRIOR),
        "page_down" | "pgdn" | "pagedown" => Some(VK_NEXT),
        "print_screen" | "prtsc" | "printscreen" => Some(VK_SNAPSHOT),
        "pause" => Some(VK_PAUSE),
        "caps_lock" | "capslock" => Some(VK_CAPITAL),
        "scroll_lock" | "scrolllock" => Some(VK_SCROLL),
        "minus" | "-" => Some(VK_OEM_MINUS),
        "equal" | "=" => Some(VK_OEM_PLUS),
        "lbracket" | "[" => Some(VK_OEM_4),
        "rbracket" | "]" => Some(VK_OEM_6),
        "backslash" | "\\" => Some(VK_OEM_5),
        "semicolon" | ";" => Some(VK_OEM_1),
        "quote" | "'" => Some(VK_OEM_7),
        "grave" | "`" => Some(VK_OEM_3),
        "comma" | "," => Some(VK_OEM_COMMA),
        "period" | "." => Some(VK_OEM_PERIOD),
        "slash" | "/" => Some(VK_OEM_2),
        "num_add" => Some(VK_ADD),
        "num_sub" => Some(VK_SUBTRACT),
        "num_mul" => Some(VK_MULTIPLY),
        "num_div" => Some(VK_DIVIDE),
        "num_dec" => Some(VK_DECIMAL),
        _ => None,
    }
}

fn media_name_to_vk(name: &str) -> Option<VIRTUAL_KEY> {
    match name.to_lowercase().as_str() {
        "volume_up" => Some(VK_VOLUME_UP),
        "volume_down" => Some(VK_VOLUME_DOWN),
        "mute" => Some(VK_VOLUME_MUTE),
        "play_pause" => Some(VK_MEDIA_PLAY_PAUSE),
        "next" => Some(VK_MEDIA_NEXT_TRACK),
        "previous" => Some(VK_MEDIA_PREV_TRACK),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_parsing_and_formatting() {
        assert_eq!(parse_key_combo("win+d"), vec![VK_LWIN, VIRTUAL_KEY(0x44)]);
        assert_eq!(format_key_combo_display("win+d"), "Win + D");
        assert_eq!(
            parse_key_combo("ctrl+shift+m"),
            vec![VK_LCONTROL, VK_LSHIFT, VIRTUAL_KEY(0x4D)]
        );
        assert_eq!(format_key_combo_display("ctrl+shift+m"), "Ctrl + Shift + M");
        assert_eq!(parse_key_combo("alt+f4"), vec![VK_LMENU, VIRTUAL_KEY(0x73)]);
        assert_eq!(format_key_combo_display("alt+f4"), "Alt + F4");
        assert_eq!(parse_key_combo("alt_tab"), vec![VK_LMENU, VK_TAB]);
        assert_eq!(parse_key_combo("win_tab"), vec![VK_LWIN, VK_TAB]);
        assert_eq!(parse_key_combo("f11"), vec![VIRTUAL_KEY(0x7A)]);
        assert_eq!(format_key_combo_display("f11"), "F11");
    }

    #[test]
    fn vk_roundtrip() {
        for vk in [0x41u16, 0x5A, 0x30, 0x39, 0x70, 0x7B, 0x0D, 0x1B, 0x20, 0x2E, 0x2C] {
            let name = vk_to_config_name(vk).expect("config name");
            let parsed = key_name_to_vk(&name).expect("parsed vk");
            assert_eq!(parsed.0, vk);
        }
    }
}
