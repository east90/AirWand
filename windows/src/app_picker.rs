use std::collections::HashSet;
use std::ffi::{c_void, OsStr};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Mutex, OnceLock,
};
use std::thread;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    FF_SWISS, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HFONT, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowRect, GetWindowTextW, LoadCursorW, PostMessageW,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowTextW,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, BN_CLICKED,
    BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
    EN_CHANGE, ES_AUTOHSCROLL, HHOOK, HMENU, IDC_ARROW, KBDLLHOOKSTRUCT, LBN_DBLCLK,
    LBN_SELCHANGE, LBS_NOTIFY, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, MSG,
    SW_SHOW, WH_KEYBOARD_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_PAINT, WM_SETFONT,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::config::ButtonAction;
use crate::input;
use crate::logger;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EM_SETCUEBANNER: u32 = 0x1501;

// Native comdlg32.dll GetOpenFileNameW binding (zero extra Cargo dependencies)
#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: isize,
    h_instance: isize,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: usize,
    lp_template_name: *const u16,
    pv_reserved: *mut c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
}

const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
const OFN_NODEREFERENCELINKS: u32 = 0x0010_0000;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn sc(px: i32, dpi: i32) -> i32 {
    (px * dpi + 48) / 96
}

// ============================================================================
// Installed Apps Discovery (Start Menu .lnk + Desktop .lnk + Get-StartApps UWP)
// ============================================================================

#[derive(Debug, Clone)]
pub struct InstalledApp {
    pub name: String,
    pub target: String,
    pub source: String,
}

struct AppCache {
    apps: Mutex<Vec<InstalledApp>>,
    version: AtomicU64,
    scanning: AtomicBool,
}

static APP_CACHE: OnceLock<AppCache> = OnceLock::new();

fn cache() -> &'static AppCache {
    APP_CACHE.get_or_init(|| AppCache {
        apps: Mutex::new(Vec::new()),
        version: AtomicU64::new(0),
        scanning: AtomicBool::new(false),
    })
}

/// Start scanning installed apps in the background so opening the App Picker is instant.
pub fn preload_installed_apps() {
    refresh_installed_apps();
}

pub fn refresh_installed_apps() {
    let c = cache();
    if c.scanning.swap(true, Ordering::SeqCst) {
        return;
    }

    // Immediate fast pass (<15ms): Start Menu + Desktop .lnk shortcuts
    let fast_apps = scan_shortcut_apps();
    if let Ok(mut guard) = c.apps.lock() {
        if guard.is_empty() || fast_apps.len() > 0 {
            // Keep existing UWP entries if we already had them while re-scanning, or replace cleanly
            let mut merged = fast_apps;
            merged.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            *guard = merged;
        }
    }
    c.version.fetch_add(1, Ordering::SeqCst);

    // Background pass (~2s): merge Windows StartApps (includes Microsoft Store / UWP / PWA apps)
    thread::spawn(move || {
        let mut combined = scan_shortcut_apps();
        let mut seen: HashSet<String> = combined.iter().map(|a| a.name.to_lowercase()).collect();

        for uwp in scan_start_apps_powershell() {
            let key = uwp.name.to_lowercase();
            if seen.insert(key) {
                combined.push(uwp);
            }
        }

        combined.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        let count = combined.len();
        if let Ok(mut guard) = cache().apps.lock() {
            *guard = combined;
        }
        cache().version.fetch_add(1, Ordering::SeqCst);
        cache().scanning.store(false, Ordering::SeqCst);
        logger::log_line(&format!("[AppPicker] Indexed {} installed apps", count));
    });
}

fn is_ignored_shortcut_name(name_lower: &str) -> bool {
    const IGNORED: &[&str] = &[
        "uninstall",
        "卸载",
        "readme",
        "license",
        "changelog",
        "manual",
        "documentation",
        "website",
        "release notes",
        "help",
        "帮助文档",
        "用户协议",
    ];
    IGNORED.iter().any(|kw| name_lower.contains(kw))
}

fn scan_lnk_dir(dir: &Path, source: &str, depth: usize, out: &mut Vec<InstalledApp>, seen: &mut HashSet<String>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_lnk_dir(&path, source, depth + 1, out, seen);
        } else if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
            if ext.eq_ignore_ascii_case("lnk") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    let name = stem.trim();
                    let lower = name.to_lowercase();
                    if name.is_empty() || is_ignored_shortcut_name(&lower) {
                        continue;
                    }
                    if seen.insert(lower) {
                        out.push(InstalledApp {
                            name: name.to_string(),
                            target: path.to_string_lossy().to_string(),
                            source: source.to_string(),
                        });
                    }
                }
            }
        }
    }
}

fn scan_shortcut_apps() -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs");
        scan_lnk_dir(&p, "开始菜单", 0, &mut out, &mut seen);
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        let p = PathBuf::from(progdata).join(r"Microsoft\Windows\Start Menu\Programs");
        scan_lnk_dir(&p, "开始菜单", 0, &mut out, &mut seen);
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Desktop");
        scan_lnk_dir(&p, "桌面", 0, &mut out, &mut seen);
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        let p = PathBuf::from(public).join("Desktop");
        scan_lnk_dir(&p, "桌面", 0, &mut out, &mut seen);
    }

    out
}

fn scan_start_apps_powershell() -> Vec<InstalledApp> {
    let mut out = Vec::new();
    let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + [char]9 + $_.AppID }";
    let Ok(output) = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return out;
    };
    if !output.status.success() {
        return out;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some((raw_name, raw_id)) = line.split_once('\t') else {
            continue;
        };
        let name = raw_name.trim();
        let app_id = raw_id.trim();
        if name.is_empty() || app_id.is_empty() {
            continue;
        }
        let name_lower = name.to_lowercase();
        let id_lower = app_id.to_lowercase();
        if is_ignored_shortcut_name(&name_lower)
            || id_lower.ends_with(".txt")
            || id_lower.ends_with(".url")
            || id_lower.ends_with(".chm")
            || id_lower.ends_with(".pdf")
            || id_lower.ends_with(".htm")
            || id_lower.ends_with(".html")
        {
            continue;
        }
        let source = if app_id.contains('!') {
            "商店/系统应用"
        } else {
            "已安装应用"
        };
        out.push(InstalledApp {
            name: name.to_string(),
            target: format!("shell:AppsFolder\\{}", app_id),
            source: source.to_string(),
        });
    }
    out
}

/// Open Windows native file dialog to pick a local `.exe` or `.lnk` file.
pub fn browse_local_app_file(owner: HWND) -> Option<(String, String)> {
    let mut file_buf = vec![0u16; 4096];
    let filter_str = "应用程序与快捷方式 (*.exe;*.lnk)\0*.exe;*.lnk\0所有文件 (*.*)\0*.*\0\0";
    let filter_w: Vec<u16> = OsStr::new(filter_str).encode_wide().collect();
    let title_w = to_wide("选择要启动的应用程序 (.exe / .lnk)");

    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: owner.0,
        h_instance: 0,
        lpstr_filter: filter_w.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file_buf.as_mut_ptr(),
        n_max_file: file_buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title_w.as_ptr(),
        flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_NODEREFERENCELINKS,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: std::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: 0,
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }

    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let path_str = String::from_utf16_lossy(&file_buf[..len]);
    if path_str.trim().is_empty() {
        return None;
    }
    let name = Path::new(&path_str)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("自定义应用")
        .to_string();
    Some((name, path_str))
}

// ============================================================================
// Modal Dialog 1: App Picker Dialog
// ============================================================================

const ID_AP_SEARCH: i32 = 4001;
const ID_AP_LIST: i32 = 4002;
const ID_AP_BROWSE: i32 = 4003;
const ID_AP_REFRESH: i32 = 4004;
const ID_AP_OK: i32 = 4005;
const ID_AP_CANCEL: i32 = 4006;

struct AppPickerState {
    done: bool,
    result: Option<(String, String)>,
    bg_brush: isize,
    edit_search: isize,
    list_apps: isize,
    lbl_selected: isize,
    filtered: Vec<InstalledApp>,
    last_cache_ver: u64,
}

static APP_PICKER_STATE: Mutex<Option<AppPickerState>> = Mutex::new(None);
static APP_PICKER_CLASS_REG: OnceLock<()> = OnceLock::new();

unsafe fn create_dlg_ctrl(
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
        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
        sc(x, dpi),
        sc(y, dpi),
        sc(w, dpi),
        sc(h, dpi),
        parent,
        HMENU(id as isize),
        hinst,
        None,
    );
    SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    ctrl
}

fn center_over_owner(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let mut orc = RECT::default();
        if owner.0 != 0 && GetWindowRect(owner, &mut orc).is_ok() {
            let x = orc.left + ((orc.right - orc.left) - w) / 2;
            let y = orc.top + ((orc.bottom - orc.top) - h) / 2;
            return (x.max(20), y.max(20));
        }
    }
    (200, 140)
}

unsafe fn ap_populate_list() {
    let (edit_h, list_h, lbl_h) = {
        let guard = APP_PICKER_STATE.lock().unwrap();
        let Some(ref st) = *guard else { return };
        (st.edit_search, st.list_apps, st.lbl_selected)
    };
    if list_h == 0 {
        return;
    }

    let mut qbuf = [0u16; 256];
    let qlen = if edit_h != 0 {
        GetWindowTextW(HWND(edit_h), &mut qbuf)
    } else {
        0
    };
    let query = String::from_utf16_lossy(&qbuf[..qlen.max(0) as usize])
        .trim()
        .to_lowercase();

    let all_apps = cache().apps.lock().map(|g| g.clone()).unwrap_or_default();
    let cache_ver = cache().version.load(Ordering::SeqCst);

    let filtered: Vec<InstalledApp> = all_apps
        .into_iter()
        .filter(|a| {
            query.is_empty()
                || a.name.to_lowercase().contains(&query)
                || a.target.to_lowercase().contains(&query)
        })
        .collect();

    SendMessageW(HWND(list_h), LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    for app in &filtered {
        let line = format!("{}    [{}]", app.name, app.source);
        let w = to_wide(&line);
        SendMessageW(HWND(list_h), LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
    }

    let count = filtered.len();
    if let Ok(mut guard) = APP_PICKER_STATE.lock() {
        if let Some(ref mut st) = *guard {
            st.filtered = filtered;
            st.last_cache_ver = cache_ver;
        }
    }

    if count > 0 {
        SendMessageW(HWND(list_h), LB_SETCURSEL, WPARAM(0), LPARAM(0));
        ap_update_selected_label(lbl_h, list_h);
    } else if lbl_h != 0 {
        let msg = if cache().scanning.load(Ordering::SeqCst) {
            "正在扫描系统已安装应用..."
        } else {
            "没有匹配的应用，可点击左下角「浏览本地 .exe / .lnk...」手动选择"
        };
        let w = to_wide(msg);
        let _ = SetWindowTextW(HWND(lbl_h), PCWSTR(w.as_ptr()));
    }
}

unsafe fn ap_update_selected_label(lbl_h: isize, list_h: isize) {
    if lbl_h == 0 || list_h == 0 {
        return;
    }
    let idx = SendMessageW(HWND(list_h), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    let text = {
        let guard = APP_PICKER_STATE.lock().unwrap();
        if let Some(ref st) = *guard {
            if idx >= 0 {
                st.filtered
                    .get(idx as usize)
                    .map(|a| format!("已选：{}  ({})", a.name, a.target))
                    .unwrap_or_default()
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    };
    let w = to_wide(&text);
    let _ = SetWindowTextW(HWND(lbl_h), PCWSTR(w.as_ptr()));
}

unsafe fn ap_confirm_current(hwnd: HWND) {
    let list_h = APP_PICKER_STATE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.list_apps))
        .unwrap_or(0);
    if list_h == 0 {
        return;
    }
    let idx = SendMessageW(HWND(list_h), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    if idx < 0 {
        return;
    }
    let picked = {
        let guard = APP_PICKER_STATE.lock().unwrap();
        guard
            .as_ref()
            .and_then(|s| s.filtered.get(idx as usize))
            .map(|a| (a.name.clone(), a.target.clone()))
    };
    if let Some(res) = picked {
        if let Ok(mut guard) = APP_PICKER_STATE.lock() {
            if let Some(ref mut st) = *guard {
                st.result = Some(res);
                st.done = true;
            }
        }
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn app_picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            let cur_ver = cache().version.load(Ordering::SeqCst);
            let need_refresh = APP_PICKER_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.last_cache_ver != cur_ver))
                .unwrap_or(false);
            if need_refresh {
                ap_populate_list();
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let brush = APP_PICKER_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.bg_brush))
                .unwrap_or(0);
            if brush != 0 {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as isize);
                SetBkMode(hdc, TRANSPARENT);
                return LRESULT(brush);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let bg = CreateSolidBrush(rgb(245, 247, 250));
            FillRect(hdc, &rc, bg);
            let _ = DeleteObject(bg);
            EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == ID_AP_SEARCH && code == EN_CHANGE {
                ap_populate_list();
            } else if id == ID_AP_LIST && code == LBN_SELCHANGE {
                let (lbl_h, list_h) = APP_PICKER_STATE
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| (s.lbl_selected, s.list_apps)))
                    .unwrap_or((0, 0));
                ap_update_selected_label(lbl_h, list_h);
            } else if id == ID_AP_LIST && code == LBN_DBLCLK {
                ap_confirm_current(hwnd);
            } else if code == BN_CLICKED {
                match id {
                    ID_AP_BROWSE => {
                        if let Some(picked) = browse_local_app_file(hwnd) {
                            if let Ok(mut guard) = APP_PICKER_STATE.lock() {
                                if let Some(ref mut st) = *guard {
                                    st.result = Some(picked);
                                    st.done = true;
                                }
                            }
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    ID_AP_REFRESH => {
                        refresh_installed_apps();
                        ap_populate_list();
                    }
                    ID_AP_OK => ap_confirm_current(hwnd),
                    ID_AP_CANCEL => {
                        if let Ok(mut guard) = APP_PICKER_STATE.lock() {
                            if let Some(ref mut st) = *guard {
                                st.done = true;
                            }
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut guard) = APP_PICKER_STATE.lock() {
                if let Some(ref mut st) = *guard {
                    st.done = true;
                }
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(mut guard) = APP_PICKER_STATE.lock() {
                if let Some(ref mut st) = *guard {
                    st.done = true;
                    if st.bg_brush != 0 {
                        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(st.bg_brush));
                        st.bg_brush = 0;
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Show a modal dialog letting the user pick an installed app (Start Menu / Desktop / Store UWP)
/// or browse a local `.exe` / `.lnk` file. Returns `Some((display_name, target))`.
pub fn show_app_picker_dialog(
    owner: HWND,
    button_label: &str,
    current: Option<&ButtonAction>,
) -> Option<(String, String)> {
    // Ensure cache is populated
    if cache().version.load(Ordering::SeqCst) == 0 {
        refresh_installed_apps();
    }

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = to_wide("AirWandAppPickerDlgClass");
        APP_PICKER_CLASS_REG.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(app_picker_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
        });

        let dpi = if owner.0 != 0 {
            (GetDpiForWindow(owner) as i32).max(96)
        } else {
            96
        };
        let dlg_w = sc(560, dpi);
        let dlg_h = sc(490, dpi);
        let (x, y) = center_over_owner(owner, dlg_w, dlg_h);

        let bg_brush = CreateSolidBrush(rgb(245, 247, 250));
        *APP_PICKER_STATE.lock().unwrap() = Some(AppPickerState {
            done: false,
            result: None,
            bg_brush: bg_brush.0,
            edit_search: 0,
            list_apps: 0,
            lbl_selected: 0,
            filtered: Vec::new(),
            last_cache_ver: u64::MAX,
        });

        let title = to_wide(&format!("为「{}」选择要打开的 APP", button_label));
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            dlg_w,
            dlg_h,
            owner,
            None,
            hinst,
            None,
        );

        let font_name = to_wide("Microsoft YaHei UI");
        let font_reg = CreateFontW(
            -sc(13, dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
            0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );
        let font_small = CreateFontW(
            -sc(12, dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
            0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );

        let _ = create_dlg_ctrl(
            hwnd,
            "STATIC",
            "搜索并双击已安装应用（支持智能切到前台），或直接浏览本地 .exe / .lnk：",
            0,
            18,
            14,
            510,
            22,
            0,
            font_reg,
            dpi,
        );
        let edit_search = create_dlg_ctrl(
            hwnd,
            "EDIT",
            "",
            WS_BORDER.0 | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0,
            18,
            42,
            510,
            28,
            ID_AP_SEARCH,
            font_reg,
            dpi,
        );
        let cue = to_wide("输入应用名搜索（例如：微信、豆包、网易云、Chrome、Spotify）...");
        SendMessageW(edit_search, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));

        let list_apps = create_dlg_ctrl(
            hwnd,
            "LISTBOX",
            "",
            WS_BORDER.0 | WS_VSCROLL.0 | LBS_NOTIFY as u32 | WS_TABSTOP.0,
            18,
            80,
            510,
            280,
            ID_AP_LIST,
            font_reg,
            dpi,
        );

        let init_lbl = current
            .filter(|a| a.r#type == "app")
            .map(|a| format!("当前已绑：{}  ({})", a.app_display_name(), a.target.as_deref().unwrap_or("")))
            .unwrap_or_else(|| "提示：若该 APP 已在运行，按下遥控器键会直接将其切到前台".into());
        let lbl_selected = create_dlg_ctrl(
            hwnd,
            "STATIC",
            &init_lbl,
            0,
            18,
            370,
            510,
            22,
            0,
            font_small,
            dpi,
        );

        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "浏览本地 .exe / .lnk...",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            18,
            406,
            174,
            32,
            ID_AP_BROWSE,
            font_reg,
            dpi,
        );
        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "刷新列表",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            202,
            406,
            88,
            32,
            ID_AP_REFRESH,
            font_reg,
            dpi,
        );
        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "确定",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            344,
            406,
            88,
            32,
            ID_AP_OK,
            font_reg,
            dpi,
        );
        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "取消",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            440,
            406,
            88,
            32,
            ID_AP_CANCEL,
            font_reg,
            dpi,
        );

        if let Ok(mut guard) = APP_PICKER_STATE.lock() {
            if let Some(ref mut st) = *guard {
                st.edit_search = edit_search.0;
                st.list_apps = list_apps.0;
                st.lbl_selected = lbl_selected.0;
            }
        }

        ap_populate_list();
        let _ = SetTimer(hwnd, 101, 250, None);

        if owner.0 != 0 {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        let _ = SetFocus(edit_search);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND(0), 0, 0).as_bool() {
            // Support Enter to confirm and Esc to cancel inside modal dialog
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == 0x1B {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    continue;
                } else if msg.wParam.0 == 0x0D {
                    ap_confirm_current(hwnd);
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);

            let is_done = APP_PICKER_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.done))
                .unwrap_or(true);
            if is_done {
                break;
            }
        }

        if owner.0 != 0 {
            let _ = EnableWindow(owner, true);
            SetForegroundWindow(owner);
        }
        let _ = DeleteObject(font_reg);
        let _ = DeleteObject(font_small);

        APP_PICKER_STATE
            .lock()
            .ok()
            .and_then(|mut g| g.take().and_then(|s| s.result))
    }
}

// ============================================================================
// Modal Dialog 2: Custom Keyboard Hotkey Recorder Dialog
// ============================================================================

const WM_HK_UPDATED: u32 = WM_APP + 42;
const ID_HK_PRESET: i32 = 4101;
const ID_HK_RERECORD: i32 = 4102;
const ID_HK_OK: i32 = 4103;
const ID_HK_CANCEL: i32 = 4104;

const QUICK_HOTKEYS: [(&str, &str); 16] = [
    ("快速选择常用组合键...", ""),
    ("Win + D（显示 / 隐藏桌面）", "win+d"),
    ("Alt + F4（关闭当前窗口）", "alt+f4"),
    ("Ctrl + C（复制）", "ctrl+c"),
    ("Ctrl + V（粘贴）", "ctrl+v"),
    ("Ctrl + Z（撤销）", "ctrl+z"),
    ("Ctrl + W（关闭当前标签页）", "ctrl+w"),
    ("Ctrl + T（新建标签页）", "ctrl+t"),
    ("Ctrl + Tab（切换下一个标签页）", "ctrl+tab"),
    ("Win + Shift + S（系统区域截图）", "win+shift+s"),
    ("Win + E（打开文件资源管理器）", "win+e"),
    ("Win + L（锁定电脑）", "win+l"),
    ("Ctrl + Shift + M（会议麦克风静音）", "ctrl+shift+m"),
    ("Ctrl + Shift + Esc（任务管理器）", "ctrl+shift+escape"),
    ("F11（窗口全屏切换）", "f11"),
    ("F5（刷新页面）", "f5"),
];

struct HotkeyDlgState {
    hwnd: isize,
    hook: isize,
    dpi: i32,
    bg_brush: isize,
    done: bool,
    recording: bool,
    held_mods: u8, // bit0=ctrl, bit1=shift, bit2=alt, bit3=win
    captured_spec: Option<String>,
    result: Option<String>,
    cmb_preset: isize,
}

static HOTKEY_STATE: Mutex<Option<HotkeyDlgState>> = Mutex::new(None);
static HOTKEY_CLASS_REG: OnceLock<()> = OnceLock::new();

fn modifier_bit_for_vk(vk: u16) -> u8 {
    match vk {
        0x11 | 0xA2 | 0xA3 => 0x01, // Ctrl
        0x10 | 0xA0 | 0xA1 => 0x02, // Shift
        0x12 | 0xA4 | 0xA5 => 0x04, // Alt
        0x5B | 0x5C => 0x08,        // Win
        _ => 0,
    }
}

fn mods_prefix_parts(mods: u8) -> Vec<&'static str> {
    let mut parts = Vec::new();
    if (mods & 0x01) != 0 { parts.push("ctrl"); }
    if (mods & 0x02) != 0 { parts.push("shift"); }
    if (mods & 0x04) != 0 { parts.push("alt"); }
    if (mods & 0x08) != 0 { parts.push("win"); }
    parts
}

fn mods_display_parts(mods: u8) -> Vec<&'static str> {
    let mut parts = Vec::new();
    if (mods & 0x01) != 0 { parts.push("Ctrl"); }
    if (mods & 0x02) != 0 { parts.push("Shift"); }
    if (mods & 0x04) != 0 { parts.push("Alt"); }
    if (mods & 0x08) != 0 { parts.push("Win"); }
    parts
}

unsafe extern "system" fn hotkey_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode as u16;
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

        let mut swallow = false;
        let mut notify_hwnd: isize = 0;

        if let Ok(mut guard) = HOTKEY_STATE.lock() {
            if let Some(ref mut st) = *guard {
                if st.recording {
                    let mbit = modifier_bit_for_vk(vk);
                    if is_down {
                        if mbit != 0 {
                            st.held_mods |= mbit;
                            notify_hwnd = st.hwnd;
                            swallow = true;
                        } else if let Some(key_name) = input::vk_to_config_name(vk) {
                            let mut parts: Vec<String> = mods_prefix_parts(st.held_mods)
                                .into_iter()
                                .map(|s| s.to_string())
                                .collect();
                            parts.push(key_name);
                            st.captured_spec = Some(parts.join("+"));
                            st.recording = false;
                            st.held_mods = 0;
                            notify_hwnd = st.hwnd;
                            swallow = true;
                        }
                    } else if is_up && mbit != 0 {
                        // NEVER swallow modifier key-up so Windows never gets a stuck modifier!
                        st.held_mods &= !mbit;
                        notify_hwnd = st.hwnd;
                    }
                }
            }
        }

        if notify_hwnd != 0 {
            let _ = PostMessageW(HWND(notify_hwnd), WM_HK_UPDATED, WPARAM(0), LPARAM(0));
        }
        if swallow {
            return LRESULT(1);
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe fn hk_unhook() {
    let hook_h = HOTKEY_STATE
        .lock()
        .ok()
        .and_then(|mut g| {
            g.as_mut().map(|s| {
                let h = s.hook;
                s.hook = 0;
                s.recording = false;
                h
            })
        })
        .unwrap_or(0);
    if hook_h != 0 {
        let _ = UnhookWindowsHookEx(HHOOK(hook_h));
    }
}

unsafe extern "system" fn hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HK_UPDATED => {
            let _ = InvalidateRect(hwnd, None, true);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let brush = HOTKEY_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.bg_brush))
                .unwrap_or(0);
            if brush != 0 {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as isize);
                SetBkMode(hdc, TRANSPARENT);
                return LRESULT(brush);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);

            let bg = CreateSolidBrush(rgb(245, 247, 250));
            FillRect(hdc, &rc, bg);
            let _ = DeleteObject(bg);

            let (dpi, recording, held_mods, captured) = HOTKEY_STATE
                .lock()
                .ok()
                .and_then(|g| {
                    g.as_ref().map(|s| {
                        (s.dpi, s.recording, s.held_mods, s.captured_spec.clone())
                    })
                })
                .unwrap_or((96, false, 0, None));

            // Draw prominent hotkey display box
            let box_fill = CreateSolidBrush(if recording {
                rgb(255, 251, 235)
            } else {
                rgb(255, 255, 255)
            });
            let border_color = if recording {
                rgb(239, 68, 68)
            } else if captured.is_some() {
                rgb(14, 165, 233)
            } else {
                rgb(203, 213, 225)
            };
            let box_pen = CreatePen(PS_SOLID, 2, border_color);
            let ob = SelectObject(hdc, box_fill);
            let op = SelectObject(hdc, box_pen);
            let _ = RoundRect(
                hdc,
                sc(20, dpi),
                sc(44, dpi),
                sc(446, dpi),
                sc(118, dpi),
                sc(12, dpi),
                sc(12, dpi),
            );
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            let _ = DeleteObject(box_fill);
            let _ = DeleteObject(box_pen);

            let font_name = to_wide("Microsoft YaHei UI");
            let f_big = CreateFontW(
                -sc(20, dpi), 0, 0, 0, FW_BOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
                0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR(font_name.as_ptr()),
            );
            let f_sub = CreateFontW(
                -sc(12, dpi), 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
                0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR(font_name.as_ptr()),
            );

            SetBkMode(hdc, TRANSPARENT);
            let (main_txt, sub_txt, txt_col) = if recording {
                let mods = mods_display_parts(held_mods);
                if !mods.is_empty() {
                    (
                        format!("{} + ...", mods.join(" + ")),
                        "继续按下主键即可完成录制".to_string(),
                        rgb(220, 38, 38),
                    )
                } else {
                    (
                        "请按下快捷键组合...".to_string(),
                        "支持 Ctrl / Shift / Alt / Win + 任意键（如 Win + D、Alt + F4）".to_string(),
                        rgb(220, 38, 38),
                    )
                }
            } else if let Some(ref spec) = captured {
                (
                    input::format_key_combo_display(spec),
                    "已录制！点击「确定」保存，或点「重新录制」修改".to_string(),
                    rgb(2, 132, 199),
                )
            } else {
                (
                    "尚未设置快捷键".to_string(),
                    "点击「重新录制」或从下方常用列表选择".to_string(),
                    rgb(100, 116, 139),
                )
            };

            let of1 = SelectObject(hdc, f_big);
            SetTextColor(hdc, txt_col);
            let mut r_main = RECT {
                left: sc(24, dpi),
                top: sc(52, dpi),
                right: sc(442, dpi),
                bottom: sc(88, dpi),
            };
            let mut w_main: Vec<u16> = OsStr::new(&main_txt).encode_wide().collect();
            DrawTextW(hdc, &mut w_main, &mut r_main, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, of1);

            let of2 = SelectObject(hdc, f_sub);
            SetTextColor(hdc, rgb(100, 116, 139));
            let mut r_sub = RECT {
                left: sc(24, dpi),
                top: sc(88, dpi),
                right: sc(442, dpi),
                bottom: sc(112, dpi),
            };
            let mut w_sub: Vec<u16> = OsStr::new(&sub_txt).encode_wide().collect();
            DrawTextW(hdc, &mut w_sub, &mut r_sub, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, of2);

            let _ = DeleteObject(f_big);
            let _ = DeleteObject(f_sub);
            EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == ID_HK_PRESET && code == CBN_SELCHANGE {
                let cmb = HOTKEY_STATE
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.cmb_preset))
                    .unwrap_or(0);
                if cmb != 0 {
                    let idx = SendMessageW(HWND(cmb), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                    if let Some(&(_, spec)) = QUICK_HOTKEYS.get(idx) {
                        if !spec.is_empty() {
                            if let Ok(mut guard) = HOTKEY_STATE.lock() {
                                if let Some(ref mut st) = *guard {
                                    st.captured_spec = Some(spec.to_string());
                                    st.recording = false;
                                    st.held_mods = 0;
                                }
                            }
                            let _ = InvalidateRect(hwnd, None, true);
                        }
                    }
                }
            } else if code == BN_CLICKED {
                match id {
                    ID_HK_RERECORD => {
                        if let Ok(mut guard) = HOTKEY_STATE.lock() {
                            if let Some(ref mut st) = *guard {
                                st.recording = true;
                                st.held_mods = 0;
                            }
                        }
                        let _ = InvalidateRect(hwnd, None, true);
                    }
                    ID_HK_OK => {
                        let valid = {
                            let mut guard = HOTKEY_STATE.lock().unwrap();
                            if let Some(ref mut st) = *guard {
                                if st.captured_spec.is_some() {
                                    st.result = st.captured_spec.clone();
                                    st.done = true;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        };
                        if valid {
                            hk_unhook();
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    ID_HK_CANCEL => {
                        if let Ok(mut guard) = HOTKEY_STATE.lock() {
                            if let Some(ref mut st) = *guard {
                                st.done = true;
                            }
                        }
                        hk_unhook();
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut guard) = HOTKEY_STATE.lock() {
                if let Some(ref mut st) = *guard {
                    st.done = true;
                }
            }
            hk_unhook();
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            hk_unhook();
            if let Ok(mut guard) = HOTKEY_STATE.lock() {
                if let Some(ref mut st) = *guard {
                    st.done = true;
                    if st.bg_brush != 0 {
                        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(st.bg_brush));
                        st.bg_brush = 0;
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Show a modal Hotkey Recorder dialog. Returns canonical key combo string (e.g. `"ctrl+shift+m"`, `"win+d"`).
pub fn show_hotkey_dialog(
    owner: HWND,
    button_label: &str,
    current: Option<&ButtonAction>,
) -> Option<String> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = to_wide("AirWandHotkeyDlgClass");
        HOTKEY_CLASS_REG.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(hotkey_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
        });

        let dpi = if owner.0 != 0 {
            (GetDpiForWindow(owner) as i32).max(96)
        } else {
            96
        };
        let dlg_w = sc(480, dpi);
        let dlg_h = sc(275, dpi);
        let (x, y) = center_over_owner(owner, dlg_w, dlg_h);

        let bg_brush = CreateSolidBrush(rgb(245, 247, 250));
        let initial_spec = current
            .filter(|a| a.r#type == "key")
            .and_then(|a| a.key.clone());

        *HOTKEY_STATE.lock().unwrap() = Some(HotkeyDlgState {
            hwnd: 0,
            hook: 0,
            dpi,
            bg_brush: bg_brush.0,
            done: false,
            recording: true,
            held_mods: 0,
            captured_spec: initial_spec,
            result: None,
            cmb_preset: 0,
        });

        let title = to_wide(&format!("为「{}」自定义键盘快捷键", button_label));
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            dlg_w,
            dlg_h,
            owner,
            None,
            hinst,
            None,
        );

        let font_name = to_wide("Microsoft YaHei UI");
        let font_reg = CreateFontW(
            -sc(13, dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0 as u32,
            0, 0, CLEARTYPE_QUALITY.0 as u32, (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );

        let _ = create_dlg_ctrl(
            hwnd,
            "STATIC",
            "直接按电脑键盘录制任意单键或组合键（走 USB/IP 硬件虚拟键盘发送）：",
            0,
            20,
            14,
            430,
            22,
            0,
            font_reg,
            dpi,
        );

        let cmb_preset = create_dlg_ctrl(
            hwnd,
            "COMBOBOX",
            "",
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
            20,
            134,
            426,
            240,
            ID_HK_PRESET,
            font_reg,
            dpi,
        );
        for &(label, _) in &QUICK_HOTKEYS {
            let w = to_wide(label);
            SendMessageW(cmb_preset, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
        SendMessageW(cmb_preset, CB_SETCURSEL, WPARAM(0), LPARAM(0));

        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "重新录制",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            20,
            184,
            106,
            32,
            ID_HK_RERECORD,
            font_reg,
            dpi,
        );
        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "确定",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            258,
            184,
            90,
            32,
            ID_HK_OK,
            font_reg,
            dpi,
        );
        let _ = create_dlg_ctrl(
            hwnd,
            "BUTTON",
            "取消",
            BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
            356,
            184,
            90,
            32,
            ID_HK_CANCEL,
            font_reg,
            dpi,
        );

        // Install low-level keyboard hook so Win+D / Alt+F4 / Win+Shift+S can be recorded cleanly
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hotkey_ll_proc), hinst, 0)
            .map(|h| h.0)
            .unwrap_or(0);

        if let Ok(mut guard) = HOTKEY_STATE.lock() {
            if let Some(ref mut st) = *guard {
                st.hwnd = hwnd.0;
                st.hook = hook;
                st.cmb_preset = cmb_preset.0;
            }
        }

        if owner.0 != 0 {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, true);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND(0), 0, 0).as_bool() {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);

            let is_done = HOTKEY_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.done))
                .unwrap_or(true);
            if is_done {
                break;
            }
        }

        hk_unhook();
        if owner.0 != 0 {
            let _ = EnableWindow(owner, true);
            SetForegroundWindow(owner);
        }
        let _ = DeleteObject(font_reg);

        HOTKEY_STATE
            .lock()
            .ok()
            .and_then(|mut g| g.take().and_then(|s| s.result))
    }
}
