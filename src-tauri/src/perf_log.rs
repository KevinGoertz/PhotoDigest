// SPDX-License-Identifier: GPL-2.0-only
// Opt-in diagnostic performance logger for PhotoDigest.
// Disabled by default: when off, every log call is a single relaxed atomic load.
// When enabled in Settings, appends timestamped key=value timings to:
//   %APPDATA%\PhotoDigest\perf.log  (rotates automatically at 5 MiB -> perf.log.old)

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

pub const PERF_LOG_FILENAME: &str = "perf.log";
const PERF_LOG_OLD_FILENAME: &str = "perf.log.old";
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB

static ENABLED: AtomicBool = AtomicBool::new(false);

fn log_path_cell() -> &'static Mutex<Option<PathBuf>> {
    static CELL: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(None))
}

fn log_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLogInfo {
    pub enabled: bool,
    pub path: String,
    pub size_bytes: u64,
}

pub fn init(log_path: PathBuf, enabled: bool) {
    if let Ok(mut guard) = log_path_cell().lock() {
        *guard = Some(log_path);
    }
    set_enabled(enabled);
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    let prev = ENABLED.swap(enabled, Ordering::Relaxed);
    if enabled && !prev {
        log_event("perf_log.enabled", "true");
    }
}

pub fn current_log_path() -> Option<PathBuf> {
    log_path_cell().lock().ok().and_then(|g| g.clone())
}

pub fn get_info() -> PerfLogInfo {
    let path_opt = current_log_path();
    let size_bytes = path_opt
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    PerfLogInfo {
        enabled: is_enabled(),
        path: path_opt
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        size_bytes,
    }
}

fn format_line(event: &str, details: &str) -> String {
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if details.is_empty() {
        format!("{ts} {event}\n")
    } else {
        format!("{ts} {event} {details}\n")
    }
}

fn append_line_to(path: &Path, line: &str, max_bytes: u64) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= max_bytes {
            let old = path.with_file_name(PERF_LOG_OLD_FILENAME);
            let _ = fs::remove_file(&old);
            let _ = fs::rename(path, &old);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Logs a single structured diagnostic line when performance logging is enabled.
/// Zero allocation and zero filesystem I/O when disabled.
pub fn log_event(event: &str, details: &str) {
    if !is_enabled() {
        return;
    }
    let Some(path) = current_log_path() else {
        return;
    };
    let line = format_line(event, details);
    let _guard = log_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    append_line_to(&path, &line, MAX_LOG_BYTES);
}

/// Convenience helper for formatted detail strings: evaluates `fmt` ONLY when logging is on.
pub fn log_lazy<F>(event: &str, details_fn: F)
where
    F: FnOnce() -> String,
{
    if !is_enabled() {
        return;
    }
    let details = details_fn();
    log_event(event, &details);
}

pub fn clear_log() -> Result<(), String> {
    let Some(path) = current_log_path() else {
        return Ok(());
    };
    let _guard = log_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("Failed clearing perf log: {e}"))?;
    }
    let old = path.with_file_name(PERF_LOG_OLD_FILENAME);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_line_contains_event_and_details() {
        let line = format_line("folder.open", "files=678 total_ms=42");
        assert!(line.contains("folder.open"));
        assert!(line.contains("files=678 total_ms=42"));
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn append_rotates_when_exceeding_max_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join(PERF_LOG_FILENAME);
        let old = dir.path().join(PERF_LOG_OLD_FILENAME);

        append_line_to(&log, "first line\n", 10);
        assert!(log.exists());
        assert!(!old.exists());

        // File size (11 bytes) >= max_bytes (10) -> rotates to perf.log.old
        append_line_to(&log, "second line\n", 10);
        assert!(old.exists());
        assert!(log.exists());

        let old_text = fs::read_to_string(&old).expect("read old");
        let cur_text = fs::read_to_string(&log).expect("read cur");
        assert_eq!(old_text, "first line\n");
        assert_eq!(cur_text, "second line\n");
    }

    #[test]
    fn disabled_logger_does_not_create_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("disabled_test.log");

        // Ensure direct disabled path doesn't touch disk via guarded check
        let prev = is_enabled();
        ENABLED.store(false, Ordering::Relaxed);
        let mut called = false;
        log_lazy("should.not.run", || {
            called = true;
            "oops".into()
        });
        assert!(!called);
        assert!(!log.exists());
        ENABLED.store(prev, Ordering::Relaxed);
    }
}
