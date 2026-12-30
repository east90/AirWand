use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, HICON, IDI_APPLICATION, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use crate::audio::WasapiAudioEngine;
use crate::autostart;
use crate::ble::BleBridgeState;
use crate::config::{BridgeConfig, ButtonAction};
use crate::gui;
use crate::input;
use crate::logger;
use crate::usbip_kbd;
use crate::wudf_tap::WudfTapManager;

const WM_TRAYICON: u32 = WM_APP + 1;

const ID_OPEN_GUI: usize = 1000;
const ID_MODE_DOUBAO_RALT: usize = 1006;
const ID_MODE_DOUBAO_RALT_SPACE: usize = 1007;
const ID_MODE_WIN_H: usize = 1002;
const ID_MODE_WETYPE_HOLD: usize = 1001;
const ID_MODE_WETYPE_F5: usize = 1004;
const ID_MODE_NONE: usize = 1005;
const ID_TAP_TO_TALK: usize = 1003;
const ID_YT_GEMINI: usize = 1010;
const ID_YT_CHATGPT: usize = 1011;
const ID_YT_DOUBAO: usize = 1012;
const ID_AUTOSTART: usize = 1020;
const ID_OPEN_CONFIG: usize = 1030;
const ID_OPEN_LOG: usize = 1031;
const ID_EXIT: usize = 1099;

struct TrayContext {
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    ble: Arc<BleBridgeState>,
    wudf_tap: Arc<WudfTapManager>,
    running: Arc<AtomicBool>,
}

static TRAY_CTX: OnceLock<TrayContext> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn run_tray_loop(
    config: Arc<Mutex<BridgeConfig>>,
    audio: Arc<WasapiAudioEngine>,
    ble: Arc<BleBridgeState>,
    wudf_tap: Arc<WudfTapManager>,
    running: Arc<AtomicBool>,
) {
    let _ = TRAY_CTX.set(TrayContext {
        config,
        audio,
        ble,
        wudf_tap,
        running: Arc::clone(&running),
    });

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("AirWandTrayClass");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("AirWand").as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            HWND(0),
            None,
            hinstance,
            None,
        );

        // Load embedded custom icon (resource ID 1), fallback to default app icon
        let icon: HICON = LoadIconW(hinstance, PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip = to_wide("AirWand — 无线语音遥控与 AI 快捷键");
        let copy_len = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND(0), 0, 0).as_bool() {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        running.store(false, Ordering::SeqCst);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let event = lparam.0 as u32;
            if event == WM_LBUTTONUP {
                gui::show_main_window();
            } else if event == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = (wparam.0 & 0xFFFF) as usize;
            handle_menu_command(hwnd, cmd_id);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Some(ctx) = TRAY_CTX.get() else { return };
    let Ok(menu) = CreatePopupMenu() else { return };

    let ble_status = ctx.ble.get_status();
    let audio_status = ctx.audio.connected_device_label();
    let (voice_mode, tap_to_talk, yt_target) = ctx
        .config
        .lock()
        .map(|c| {
            let yt = c
                .buttons
                .get("youtube")
                .and_then(|b| b.target.clone())
                .unwrap_or_default();
            (c.voice_mode.clone(), c.tap_to_talk, yt)
        })
        .unwrap_or_default();
    let auto_on = autostart::is_enabled();

    let add_info = |text: &str| {
        let w = to_wide(text);
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(w.as_ptr()));
    };
    let add_item = |id: usize, text: &str, checked: bool| {
        let w = to_wide(text);
        let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
    };
    let add_sep = || {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    };

    add_info(&format!("遥控器：{}", ble_status));
    add_info(&format!("虚拟麦：{}", audio_status));
    add_info(&format!("虚拟键盘：{}", usbip_kbd::global().status_label()));
    add_info(&format!("按键拦截：{}", ctx.wudf_tap.status_label()));
    add_sep();
    add_item(ID_OPEN_GUI, "打开主界面 / 实时验证 Demo...", false);
    add_sep();

    add_item(ID_MODE_DOUBAO_RALT, "语音模式：豆包输入法长按右 Alt [推荐]", voice_mode == "doubao_ralt" || voice_mode == "ralt_hold");
    add_item(ID_MODE_DOUBAO_RALT_SPACE, "语音模式：豆包免按开关 (右 Alt + 空格)", voice_mode == "doubao_ralt_space");
    add_item(ID_MODE_WIN_H, "语音模式：Windows 11 系统听写 (Win + H)", voice_mode == "win_h");
    add_item(ID_MODE_WETYPE_HOLD, "语音模式：微信输入法按住说话 (按住 Ctrl + Win)", voice_mode == "wetype_ctrl_win" || voice_mode == "doubao_ctrl_win");
    add_item(ID_MODE_WETYPE_F5, "语音模式：微信输入法语音开关 (Ctrl + F5)", voice_mode == "wetype_ctrl_f5");
    add_item(ID_MODE_NONE, "语音模式：仅输出音频到 VB-Cable（纯麦克风）", voice_mode == "none");
    add_item(ID_TAP_TO_TALK, "录音方式：点按免提模式（按一下说/再按结束）", tap_to_talk);
    add_sep();

    add_item(
        ID_YT_GEMINI,
        "YouTube 键：一键呼出 Gemini",
        yt_target.contains("gemini.google.com"),
    );
    add_item(
        ID_YT_CHATGPT,
        "YouTube 键：一键呼出 ChatGPT",
        yt_target.contains("chatgpt.com"),
    );
    add_item(
        ID_YT_DOUBAO,
        "YouTube 键：一键呼出 豆包网页版",
        yt_target.contains("doubao.com"),
    );
    add_sep();

    add_item(ID_AUTOSTART, "开机自动启动", auto_on);
    add_item(ID_OPEN_CONFIG, "打开配置文件 (config.json)", false);
    add_item(ID_OPEN_LOG, "查看运行日志 (bridge.log)", false);
    add_sep();
    add_item(ID_EXIT, "退出 AirWand", false);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

unsafe fn handle_menu_command(_hwnd: HWND, cmd_id: usize) {
    let Some(ctx) = TRAY_CTX.get() else { return };

    match cmd_id {
        ID_OPEN_GUI => {
            gui::show_main_window();
        }
        ID_MODE_DOUBAO_RALT => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "doubao_ralt".into();
                cfg.save();
            }
        }
        ID_MODE_DOUBAO_RALT_SPACE => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "doubao_ralt_space".into();
                cfg.save();
            }
        }
        ID_MODE_WIN_H => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "win_h".into();
                cfg.save();
            }
        }
        ID_MODE_WETYPE_HOLD => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "wetype_ctrl_win".into();
                cfg.save();
            }
        }
        ID_MODE_WETYPE_F5 => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "wetype_ctrl_f5".into();
                cfg.save();
            }
        }
        ID_MODE_NONE => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.voice_mode = "none".into();
                cfg.save();
            }
        }
        ID_TAP_TO_TALK => {
            if let Ok(mut cfg) = ctx.config.lock() {
                cfg.tap_to_talk = !cfg.tap_to_talk;
                cfg.save();
            }
            ctx.ble.tap_caps_dirty.store(true, Ordering::SeqCst);
        }
        ID_YT_GEMINI => set_youtube_url(&ctx.config, "https://gemini.google.com"),
        ID_YT_CHATGPT => set_youtube_url(&ctx.config, "https://chatgpt.com"),
        ID_YT_DOUBAO => set_youtube_url(&ctx.config, "https://www.doubao.com"),
        ID_AUTOSTART => {
            let next = !autostart::is_enabled();
            autostart::set_enabled(next);
            logger::log_line(&format!("[AutoStart] Set enabled -> {}", next));
        }
        ID_OPEN_CONFIG => {
            let path = BridgeConfig::file_path();
            input::open_target(&path.to_string_lossy());
        }
        ID_OPEN_LOG => {
            let path = logger::log_file_path();
            input::open_target(&path.to_string_lossy());
        }
        ID_EXIT => {
            ctx.running.store(false, Ordering::SeqCst);
            ctx.audio.stop();
            input::release_all_modifiers();
            PostQuitMessage(0);
        }
        _ => {}
    }
}

fn set_youtube_url(config: &Arc<Mutex<BridgeConfig>>, url: &str) {
    if let Ok(mut cfg) = config.lock() {
        cfg.buttons.insert(
            "youtube".into(),
            ButtonAction {
                r#type: "url".into(),
                key: None,
                action: None,
                target: Some(url.into()),
                label: None,
            },
        );
        cfg.save();
    }
}
