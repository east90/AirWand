#![windows_subsystem = "windows"]

mod app_picker;
mod audio;
mod autostart;
mod ble;
mod config;
mod gui;
mod input;
mod logger;
mod protocol;
mod tray;
mod usbip_kbd;
mod wudf_tap;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{atomic::AtomicBool, Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_SHOW};

use audio::WasapiAudioEngine;
use ble::BleBridgeState;
use config::BridgeConfig;

fn main() {
    // Ensure only a single background instance runs at a time; if already running, bring its window to front
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let name: Vec<u16> = OsStr::new("Local\\AirWandSingleInstanceMutex")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let _mutex = CreateMutexW(None, true, PCWSTR(name.as_ptr()));
        if GetLastError() == Err(ERROR_ALREADY_EXISTS.into()) {
            let cls: Vec<u16> = OsStr::new("AirWandMainWindowClass")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let existing = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null());
            if existing.0 != 0 {
                let _ = ShowWindow(existing, SW_SHOW);
                SetForegroundWindow(existing);
            }
            return;
        }
    }

    logger::log_line("=== AirWand v1.0 (Windows 11 x64) starting ===");

    let cfg = BridgeConfig::load_or_create();
    let audio = WasapiAudioEngine::new(cfg.audio_output_device.clone(), cfg.audio_gain);
    let config = Arc::new(Mutex::new(cfg));
    let ble_state = BleBridgeState::new();
    let wudf_tap = wudf_tap::WudfTapManager::new();
    let running = Arc::new(AtomicBool::new(true));

    // Start hardware-level USB/IP virtual keyboard (for DoubaoIME & UIPI-free shortcuts)
    usbip_kbd::global().start();

    // Preload installed Windows apps in background so App Picker opens instantly
    app_picker::preload_installed_apps();

    // Start WUDFHost HOGP tap for all 14 G9N9N physical buttons
    wudf_tap::start_wudf_tap_worker(
        Arc::clone(&wudf_tap),
        Arc::clone(&config),
        Arc::clone(&ble_state),
        Arc::clone(&running),
    );

    ble::start_ble_worker(
        Arc::clone(&config),
        Arc::clone(&audio),
        Arc::clone(&ble_state),
        Arc::clone(&running),
    );

    let silent = std::env::args().any(|a| a == "--silent");
    gui::init_main_window(
        Arc::clone(&config),
        Arc::clone(&audio),
        Arc::clone(&ble_state),
        Arc::clone(&wudf_tap),
        !silent,
    );

    tray::run_tray_loop(config, audio, ble_state, wudf_tap, running);
    usbip_kbd::global().stop();
    logger::log_line("=== AirWand stopped ===");
}
