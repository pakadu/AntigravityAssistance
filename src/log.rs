use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const LOG_FILE_NAME: &str = "antigravity_caller.log";
const MAX_LOG_BYTES: u64 = 64 * 1024;
const KEEP_LOG_BYTES: usize = 32 * 1024;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

pub fn init(app_dir: &Path) {
    let _ = LOG_PATH.set(app_dir.join(LOG_FILE_NAME));
}

pub fn event(msg: &str) {
    let Some(path) = LOG_PATH.get() else {
        return;
    };

    let Ok(_guard) = LOG_LOCK.lock() else {
        return;
    };

    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > MAX_LOG_BYTES {
            if let Ok(bytes) = fs::read(path) {
                let start = bytes.len().saturating_sub(KEEP_LOG_BYTES);
                let aligned = bytes[start..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map(|off| start + off + 1)
                    .unwrap_or(start);
                let _ = fs::write(path, &bytes[aligned..]);
            }
        }
    }

    let ts = format_utc_timestamp();
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{ts}] {msg}");
    }
}

fn format_utc_timestamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let hours = (total_secs / 3600) % 24;
    let mins = (total_secs / 60) % 60;
    let secs = total_secs % 60;
    let millis = dur.subsec_millis();
    format!("{hours:02}:{mins:02}:{secs:02}.{millis:03}")
}
