use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_LOCK: Mutex<()> = Mutex::new(());

pub fn app_data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = base.join("AirWand");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn log_file_path() -> PathBuf {
    app_data_dir().join("bridge.log")
}

pub fn log_line(msg: &str) {
    let _guard = LOG_LOCK.lock().ok();
    let path = log_file_path();

    // Trim log if it grows beyond 512 KB
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            let _ = fs::write(&path, b"");
        }
    }

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{}] {}", secs, msg);
    }
}
