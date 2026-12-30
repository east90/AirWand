use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex, OnceLock,
};
use std::thread;
use std::time::Duration;

use crate::logger;

const USBIP_PORT: u16 = 3240;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Standard 64-byte USB Boot Keyboard HID Report Descriptor (8-byte IN report: [mod, 0, k0..k5])
const HID_REPORT_DESC: [u8; 64] = [
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x06, // Usage (Keyboard)
    0xA1, 0x01, // Collection (Application)
    0x05, 0x07, //   Usage Page (Keyboard/Keypad)
    0x19, 0xE0, //   Usage Minimum (224 - Left Control)
    0x29, 0xE7, //   Usage Maximum (231 - Right GUI)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x95, 0x08, //   Report Count (8)
    0x75, 0x01, //   Report Size (1)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x95, 0x01, //   Report Count (1)
    0x75, 0x08, //   Report Size (8)
    0x81, 0x01, //   Input (Constant)
    0x05, 0x07, //   Usage Page (Keyboard/Keypad)
    0x19, 0x00, //   Usage Minimum (0)
    0x29, 0xFF, //   Usage Maximum (255)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x95, 0x06, //   Report Count (6)
    0x75, 0x08, //   Report Size (8)
    0x81, 0x00, //   Input (Data, Array)
    0x05, 0x08, //   Usage Page (LEDs)
    0x19, 0x01, //   Usage Minimum (Num Lock)
    0x29, 0x05, //   Usage Maximum (Kana)
    0x95, 0x05, //   Report Count (5)
    0x75, 0x01, //   Report Size (1)
    0x91, 0x02, //   Output (Data, Variable, Absolute)
    0x95, 0x01, //   Report Count (1)
    0x75, 0x03, //   Report Size (3)
    0x91, 0x01, //   Output (Constant)
    0xC0, // End Collection
];

const DEVICE_DESC: [u8; 18] = [
    18,         // bLength
    0x01,       // bDescriptorType (Device)
    0x00, 0x02, // bcdUSB 2.00
    0x00,       // bDeviceClass (defined in interface)
    0x00,       // bDeviceSubClass
    0x00,       // bDeviceProtocol
    64,         // bMaxPacketSize0
    0x09, 0x12, // idVendor  0x1209
    0xB2, 0xA1, // idProduct 0xA1B2
    0x00, 0x01, // bcdDevice 1.00
    1,          // iManufacturer
    2,          // iProduct
    3,          // iSerialNumber
    1,          // bNumConfigurations
];

const CONFIG_DESC: [u8; 34] = [
    // Configuration Descriptor (9)
    9, 0x02, 34, 0, 1, 1, 0, 0xA0, 50,
    // Interface Descriptor (9) - HID Boot Keyboard
    9, 0x04, 0, 0, 1, 0x03, 0x01, 0x01, 0,
    // HID Descriptor (9)
    9, 0x21, 0x11, 0x01, 0, 1, 0x22, HID_REPORT_DESC.len() as u8, 0,
    // Endpoint Descriptor (7) - EP1 IN Interrupt, 8 bytes, 10ms
    7, 0x05, 0x81, 0x03, 8, 0, 10,
];

struct ReportState {
    modifiers: u8,
    keys: Vec<u8>,
    pending_reports: VecDeque<[u8; 8]>,
    pending_urbs: VecDeque<u32>,
    session_alive: bool,
}

pub struct UsbIpKeyboard {
    ready: AtomicBool,
    status_text: Mutex<String>,
    state: Mutex<ReportState>,
    cvar: Condvar,
    running: AtomicBool,
}

static INSTANCE: OnceLock<Arc<UsbIpKeyboard>> = OnceLock::new();

pub fn global() -> Arc<UsbIpKeyboard> {
    Arc::clone(INSTANCE.get_or_init(|| {
        Arc::new(UsbIpKeyboard {
            ready: AtomicBool::new(false),
            status_text: Mutex::new("未初始化".into()),
            state: Mutex::new(ReportState {
                modifiers: 0,
                keys: Vec::new(),
                pending_reports: VecDeque::new(),
                pending_urbs: VecDeque::new(),
                session_alive: false,
            }),
            cvar: Condvar::new(),
            running: AtomicBool::new(true),
        })
    }))
}

pub fn find_usbip_exe() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files\USBip\usbip.exe",
        r"C:\Program Files\usbip-win2\usbip.exe",
        r"C:\Program Files (x86)\USBip\usbip.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    // Also search PATH
    if let Ok(out) = Command::new("where.exe")
        .arg("usbip.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = s.lines().next() {
                let p = PathBuf::from(line.trim());
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    None
}

impl UsbIpKeyboard {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    pub fn status_label(&self) -> String {
        self.status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "未知".into())
    }

    fn set_status(&self, s: &str, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
        if let Ok(mut g) = self.status_text.lock() {
            *g = s.to_string();
        }
    }

    /// Start the built-in USB/IP server and attach the virtual USB keyboard via usbip-win2.
    pub fn start(self: &Arc<Self>) {
        // 1. Start TCP USB/IP server on 127.0.0.1:3240
        let srv = Arc::clone(self);
        thread::spawn(move || {
            let listener = match TcpListener::bind(("127.0.0.1", USBIP_PORT)) {
                Ok(l) => l,
                Err(e) => {
                    logger::log_line(&format!("[UsbIpKbd] Bind 127.0.0.1:{} failed: {}", USBIP_PORT, e));
                    srv.set_status("端口 3240 被占用", false);
                    return;
                }
            };
            logger::log_line(&format!("[UsbIpKbd] USB/IP virtual keyboard server listening on 127.0.0.1:{}", USBIP_PORT));

            for stream in listener.incoming() {
                if !srv.running.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(sock) = stream {
                    let _ = sock.set_nodelay(true);
                    let s = Arc::clone(&srv);
                    thread::spawn(move || s.handle_client(sock));
                }
            }
        });

        // 2. Background attacher thread: auto-attach via usbip.exe when driver is installed
        let att = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            while att.running.load(Ordering::SeqCst) {
                if !att.is_ready() {
                    if let Some(usbip) = find_usbip_exe() {
                        att.set_status("正在挂载 USB/IP 虚拟键盘...", false);
                        logger::log_line(&format!("[UsbIpKbd] Found usbip.exe -> {}", usbip.display()));
                        // Detach any stale virtual keyboard first
                        let _ = Command::new(&usbip)
                            .args(["detach", "-p", "1"])
                            .creation_flags(CREATE_NO_WINDOW)
                            .output();
                        thread::sleep(Duration::from_millis(150));

                        match Command::new(&usbip)
                            .args(["attach", "-r", "127.0.0.1", "-b", "1-1"])
                            .creation_flags(CREATE_NO_WINDOW)
                            .output()
                        {
                            Ok(out) => {
                                let stdout = String::from_utf8_lossy(&out.stdout);
                                let stderr = String::from_utf8_lossy(&out.stderr);
                                logger::log_line(&format!(
                                    "[UsbIpKbd] attach exit={:?} out='{}' err='{}'",
                                    out.status.code(),
                                    stdout.trim(),
                                    stderr.trim()
                                ));
                            }
                            Err(e) => {
                                logger::log_line(&format!("[UsbIpKbd] attach spawn failed: {}", e));
                            }
                        }
                    } else {
                        att.set_status("未安装 usbip-win2 驱动（豆包需安装）", false);
                    }
                }
                for _ in 0..50 {
                    if !att.running.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.release_all();
        if let Some(usbip) = find_usbip_exe() {
            let _ = Command::new(&usbip)
                .args(["detach", "-p", "1"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
    }

    /// Press or release a single Win32 virtual key over the hardware-level USB/IP HID keyboard.
    /// Returns true if sent via USB/IP, false if virtual keyboard isn't attached or key unsupported.
    pub fn send_vk(&self, vk: u16, key_up: bool) -> bool {
        if !self.is_ready() {
            return false;
        }
        let mod_bit = vk_to_hid_modifier(vk);
        let usage = if mod_bit == 0 { vk_to_hid_usage(vk) } else { 0 };
        if mod_bit == 0 && usage == 0 {
            return false;
        }

        let mut st = self.state.lock().unwrap();
        if key_up {
            if mod_bit != 0 {
                st.modifiers &= !mod_bit;
            }
            if usage != 0 {
                st.keys.retain(|&k| k != usage);
            }
        } else {
            if mod_bit != 0 {
                st.modifiers |= mod_bit;
            }
            if usage != 0 && !st.keys.contains(&usage) && st.keys.len() < 6 {
                st.keys.push(usage);
            }
        }

        let mut report = [0u8; 8];
        report[0] = st.modifiers;
        for (i, &k) in st.keys.iter().take(6).enumerate() {
            report[2 + i] = k;
        }
        st.pending_reports.push_back(report);
        self.cvar.notify_all();
        true
    }

    pub fn release_all(&self) {
        if let Ok(mut st) = self.state.lock() {
            let was_held = st.modifiers != 0 || !st.keys.is_empty();
            st.modifiers = 0;
            st.keys.clear();
            if was_held || self.is_ready() {
                st.pending_reports.push_back([0u8; 8]);
                self.cvar.notify_all();
            }
        }
    }

    fn handle_client(self: Arc<Self>, mut stream: TcpStream) {
        let mut hdr = [0u8; 8];
        if stream.read_exact(&mut hdr).is_err() {
            return;
        }
        let version = u16::from_be_bytes([hdr[0], hdr[1]]);
        let cmd = u16::from_be_bytes([hdr[2], hdr[3]]);
        if version != 0x0111 {
            return;
        }

        match cmd {
            0x8005 => {
                // OP_REQ_DEVLIST
                let mut resp = Vec::with_capacity(12 + 312 + 4);
                resp.extend_from_slice(&0x0111u16.to_be_bytes());
                resp.extend_from_slice(&0x0005u16.to_be_bytes());
                resp.extend_from_slice(&0u32.to_be_bytes()); // status
                resp.extend_from_slice(&1u32.to_be_bytes()); // num devices
                append_device_info(&mut resp);
                resp.extend_from_slice(&[0x03, 0x01, 0x01, 0x00]); // HID Boot Keyboard interface
                let _ = stream.write_all(&resp);
            }
            0x8003 => {
                // OP_REQ_IMPORT
                let mut busid = [0u8; 32];
                if stream.read_exact(&mut busid).is_err() {
                    return;
                }
                let mut resp = Vec::with_capacity(8 + 312);
                resp.extend_from_slice(&0x0111u16.to_be_bytes());
                resp.extend_from_slice(&0x0003u16.to_be_bytes());
                resp.extend_from_slice(&0u32.to_be_bytes()); // status OK
                append_device_info(&mut resp);
                if stream.write_all(&resp).is_err() {
                    return;
                }
                logger::log_line("[UsbIpKbd] Client imported virtual keyboard (1-1), entering URB loop");
                self.run_urb_session(stream);
            }
            _ => {}
        }
    }

    fn run_urb_session(self: Arc<Self>, mut reader: TcpStream) {
        let Ok(writer_sock) = reader.try_clone() else {
            return;
        };
        let writer = Arc::new(Mutex::new(writer_sock));

        {
            let mut st = self.state.lock().unwrap();
            st.pending_urbs.clear();
            st.pending_reports.clear();
            st.modifiers = 0;
            st.keys.clear();
            st.session_alive = true;
        }
        self.set_status("USB/IP 硬件级虚拟键盘已就绪（支持豆包）", true);

        // EP1 Interrupt IN dispatcher thread: pairs pending IN URBs with outgoing HID reports
        let s_ep1 = Arc::clone(&self);
        let w_ep1 = Arc::clone(&writer);
        let ep1_thread = thread::spawn(move || {
            loop {
                let item = {
                    let mut st = s_ep1.state.lock().unwrap();
                    while st.session_alive
                        && (st.pending_urbs.is_empty() || st.pending_reports.is_empty())
                    {
                        st = s_ep1.cvar.wait(st).unwrap();
                    }
                    if !st.session_alive {
                        break;
                    }
                    let seq = st.pending_urbs.pop_front().unwrap();
                    let rpt = st.pending_reports.pop_front().unwrap();
                    (seq, rpt)
                };
                if send_ret_submit(&w_ep1, item.0, 0, Some(&item.1)).is_err() {
                    break;
                }
            }
        });

        // Reader loop for USBIP_CMD_SUBMIT / USBIP_CMD_UNLINK
        let mut hdr = [0u8; 48];
        while self.running.load(Ordering::SeqCst) {
            if reader.read_exact(&mut hdr).is_err() {
                break;
            }
            let cmd = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let seqnum = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
            let direction = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
            let ep = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);

            if cmd == 1 {
                // USBIP_CMD_SUBMIT
                let buf_len = u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]) as usize;
                let setup: [u8; 8] = hdr[40..48].try_into().unwrap();
                let mut out_data = Vec::new();
                if direction == 0 && buf_len > 0 {
                    out_data.resize(buf_len.min(4096), 0);
                    if reader.read_exact(&mut out_data).is_err() {
                        break;
                    }
                }

                if ep == 0 {
                    let (status, payload) = handle_ep0_control(&setup, buf_len);
                    let send_payload = if direction == 1 {
                        Some(payload.as_slice())
                    } else {
                        None
                    };
                    if send_ret_submit(&writer, seqnum, status, send_payload).is_err() {
                        break;
                    }
                } else if ep == 1 && direction == 1 {
                    let mut st = self.state.lock().unwrap();
                    st.pending_urbs.push_back(seqnum);
                    self.cvar.notify_all();
                } else {
                    let _ = send_ret_submit(&writer, seqnum, 0, None);
                }
            } else if cmd == 2 {
                // USBIP_CMD_UNLINK
                let unlink_seq = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
                let removed = {
                    let mut st = self.state.lock().unwrap();
                    let before = st.pending_urbs.len();
                    st.pending_urbs.retain(|&s| s != unlink_seq);
                    st.pending_urbs.len() < before
                };
                let status = if removed { -104i32 } else { 0i32 };
                if send_ret_unlink(&writer, seqnum, status).is_err() {
                    break;
                }
            }
        }

        {
            let mut st = self.state.lock().unwrap();
            st.session_alive = false;
            self.cvar.notify_all();
        }
        let _ = ep1_thread.join();
        self.set_status("USB/IP 虚拟键盘已断开，等待重连...", false);
        logger::log_line("[UsbIpKbd] URB session ended");
    }
}

fn append_device_info(out: &mut Vec<u8>) {
    let mut path = [0u8; 256];
    let p = b"/sys/devices/pci0000:00/usb1/1-1";
    path[..p.len()].copy_from_slice(p);
    out.extend_from_slice(&path);

    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    out.extend_from_slice(&busid);

    out.extend_from_slice(&1u32.to_be_bytes()); // busnum
    out.extend_from_slice(&2u32.to_be_bytes()); // devnum
    out.extend_from_slice(&2u32.to_be_bytes()); // USB_SPEED_FULL
    out.extend_from_slice(&0x1209u16.to_be_bytes()); // idVendor
    out.extend_from_slice(&0xA1B2u16.to_be_bytes()); // idProduct
    out.extend_from_slice(&0x0100u16.to_be_bytes()); // bcdDevice
    out.push(0x00); // bDeviceClass
    out.push(0x00); // bDeviceSubClass
    out.push(0x00); // bDeviceProtocol
    out.push(1);    // bConfigurationValue
    out.push(1);    // bNumConfigurations
    out.push(1);    // bNumInterfaces
}

fn send_ret_submit(
    writer: &Arc<Mutex<TcpStream>>,
    seqnum: u32,
    status: i32,
    payload: Option<&[u8]>,
) -> std::io::Result<()> {
    let actual_len = payload.map(|p| p.len() as u32).unwrap_or(0);
    let mut pkt = Vec::with_capacity(48 + actual_len as usize);
    pkt.extend_from_slice(&3u32.to_be_bytes()); // USBIP_RET_SUBMIT
    pkt.extend_from_slice(&seqnum.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // devid
    pkt.extend_from_slice(&0u32.to_be_bytes()); // direction
    pkt.extend_from_slice(&0u32.to_be_bytes()); // ep
    pkt.extend_from_slice(&status.to_be_bytes());
    pkt.extend_from_slice(&actual_len.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // start_frame
    pkt.extend_from_slice(&0u32.to_be_bytes()); // number_of_packets
    pkt.extend_from_slice(&0u32.to_be_bytes()); // error_count
    pkt.extend_from_slice(&[0u8; 8]);           // padding
    if let Some(p) = payload {
        pkt.extend_from_slice(p);
    }
    let mut sock = writer.lock().unwrap();
    sock.write_all(&pkt)
}

fn send_ret_unlink(writer: &Arc<Mutex<TcpStream>>, seqnum: u32, status: i32) -> std::io::Result<()> {
    let mut pkt = [0u8; 48];
    pkt[0..4].copy_from_slice(&4u32.to_be_bytes()); // USBIP_RET_UNLINK
    pkt[4..8].copy_from_slice(&seqnum.to_be_bytes());
    pkt[20..24].copy_from_slice(&status.to_be_bytes());
    let mut sock = writer.lock().unwrap();
    sock.write_all(&pkt)
}

fn make_usb_string_desc(s: &str) -> Vec<u8> {
    let u16s: Vec<u16> = s.encode_utf16().collect();
    let len = 2 + u16s.len() * 2;
    let mut out = Vec::with_capacity(len);
    out.push(len as u8);
    out.push(0x03);
    for ch in u16s {
        out.extend_from_slice(&ch.to_le_bytes());
    }
    out
}

fn handle_ep0_control(setup: &[u8; 8], max_len: usize) -> (i32, Vec<u8>) {
    let bm_req_type = setup[0];
    let b_request = setup[1];
    let w_value = u16::from_le_bytes([setup[2], setup[3]]);
    let w_length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
    let limit = max_len.min(w_length);

    // Standard IN requests (Device / Interface)
    if (bm_req_type & 0x60) == 0x00 {
        match b_request {
            0x06 => {
                // GET_DESCRIPTOR
                let desc_type = (w_value >> 8) as u8;
                let desc_idx = (w_value & 0xFF) as u8;
                let mut data = match desc_type {
                    0x01 => DEVICE_DESC.to_vec(),
                    0x02 => CONFIG_DESC.to_vec(),
                    0x03 => match desc_idx {
                        0 => vec![4, 0x03, 0x09, 0x04], // en-US
                        1 => make_usb_string_desc("AirWand"),
                        2 => make_usb_string_desc("AirWand Virtual HID Keyboard"),
                        3 => make_usb_string_desc("AIRWAND-KBD-01"),
                        _ => return (-32, Vec::new()),
                    },
                    0x21 => CONFIG_DESC[18..27].to_vec(), // HID descriptor
                    0x22 => HID_REPORT_DESC.to_vec(),     // HID Report descriptor
                    _ => return (-32, Vec::new()),        // STALL unsupported (e.g. BOS/qualifier)
                };
                data.truncate(limit);
                return (0, data);
            }
            0x00 => {
                // GET_STATUS
                return (0, vec![0x00, 0x00][..limit.min(2)].to_vec());
            }
            0x08 => {
                // GET_CONFIGURATION
                return (0, vec![1][..limit.min(1)].to_vec());
            }
            0x09 | 0x0B | 0x01 | 0x03 => {
                // SET_CONFIGURATION / SET_INTERFACE / CLEAR_FEATURE / SET_FEATURE
                return (0, Vec::new());
            }
            _ => return (0, Vec::new()),
        }
    }

    // Class-specific HID requests (SET_IDLE 0x0A, SET_PROTOCOL 0x0B, SET_REPORT 0x09, GET_REPORT 0x01)
    if (bm_req_type & 0x60) == 0x20 {
        match b_request {
            0x01 => {
                let mut r = vec![0u8; 8];
                r.truncate(limit);
                return (0, r);
            }
            0x03 => return (0, vec![1][..limit.min(1)].to_vec()), // GET_PROTOCOL (Report)
            0x09 | 0x0A | 0x0B => return (0, Vec::new()),
            _ => return (0, Vec::new()),
        }
    }

    (0, Vec::new())
}

fn vk_to_hid_modifier(vk: u16) -> u8 {
    match vk {
        0x11 | 0xA2 => 0x01, // LCtrl
        0x10 | 0xA0 => 0x02, // LShift
        0x12 | 0xA4 => 0x04, // LAlt
        0x5B => 0x08,        // LWin
        0xA3 => 0x10,        // RCtrl
        0xA1 => 0x20,        // RShift
        0xA5 => 0x40,        // RAlt (VK_RMENU) — DoubaoIME!
        0x5C => 0x80,        // RWin
        _ => 0,
    }
}

fn vk_to_hid_usage(vk: u16) -> u8 {
    match vk {
        0x41..=0x5A => (0x04 + (vk - 0x41)) as u8, // 'A'..'Z'
        0x31..=0x39 => (0x1E + (vk - 0x31)) as u8, // '1'..'9'
        0x30 => 0x27,                              // '0'
        0x0D => 0x28,                              // Enter
        0x1B => 0x29,                              // Escape
        0x08 => 0x2A,                              // Backspace
        0x09 => 0x2B,                              // Tab
        0x20 => 0x2C,                              // Space
        0xBD => 0x2D,                              // - _
        0xBB => 0x2E,                              // = +
        0xDB => 0x2F,                              // [ {
        0xDD => 0x30,                              // ] }
        0xDC => 0x31,                              // \ |
        0xBA => 0x33,                              // ; :
        0xDE => 0x34,                              // ' "
        0xC0 => 0x35,                              // ` ~
        0xBC => 0x36,                              // , <
        0xBE => 0x37,                              // . >
        0xBF => 0x38,                              // / ?
        0x14 => 0x39,                              // CapsLock
        0x70..=0x7B => (0x3A + (vk - 0x70)) as u8, // F1..F12
        0x2C => 0x46,                              // PrintScreen
        0x91 => 0x47,                              // ScrollLock
        0x13 => 0x48,                              // Pause
        0x2D => 0x49,                              // Insert
        0x24 => 0x4A,                              // Home
        0x21 => 0x4B,                              // PageUp
        0x2E => 0x4C,                              // Delete
        0x23 => 0x4D,                              // End
        0x22 => 0x4E,                              // PageDown
        0x27 => 0x4F,                              // Right Arrow
        0x25 => 0x50,                              // Left Arrow
        0x28 => 0x51,                              // Down Arrow
        0x26 => 0x52,                              // Up Arrow
        0x6F => 0x54,                              // Numpad /
        0x6A => 0x55,                              // Numpad *
        0x6D => 0x56,                              // Numpad -
        0x6B => 0x57,                              // Numpad +
        0x61..=0x69 => (0x59 + (vk - 0x61)) as u8, // Numpad 1..9
        0x60 => 0x62,                              // Numpad 0
        0x6E => 0x63,                              // Numpad .
        _ => 0,
    }
}
