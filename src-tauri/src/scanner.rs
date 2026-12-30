// SPDX-License-Identifier: GPL-2.0-only
// Prioritized background library cache scanner for PhotoDigest.
//
// Uses the custom two-section binary cache (`photodigest.cache`):
//   1. Processes folders closest to the currently viewed folder first
//   2. Skips the active folder when its own parallel indexer is handling it
//   3. Encodes each folder across multiple CPU cores and writes `photodigest.cache` ONCE atomically
//   4. Stops automatically (thread exits cleanly) once 100% of the library is cached

use crate::cache::{
    build_folder_cache_atomic, inspect_folder_cache_filenames, is_active_folder_indexing,
    is_active_folder_path, is_foreground_busy, record_foreground_activity, CACHE_DB_FILENAME,
};
use crate::commands::should_skip_dir_name;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundScanStatus {
    /// One of: "idle" | "scanning" | "paused" | "complete" | "error"
    pub state: String,
    pub cached_files: usize,
    pub total_files: usize,
    pub scanned_folders: usize,
    pub total_folders: usize,
    pub current_folder: String,
    pub current_file: String,
    pub percent: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for BackgroundScanStatus {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            cached_files: 0,
            total_files: 0,
            scanned_folders: 0,
            total_folders: 0,
            current_folder: String::new(),
            current_file: String::new(),
            percent: 0.0,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanConfig {
    pub library_path: PathBuf,
    pub max_edge: u32,
    pub quality: u8,
}

struct ScannerInner {
    generation: u64,
    focus_version: u64,
    current_folder: String,
    current_file: Option<String>,
    paused: bool,
    status: BackgroundScanStatus,
}

fn scanner_state() -> &'static Arc<Mutex<ScannerInner>> {
    static STATE: OnceLock<Arc<Mutex<ScannerInner>>> = OnceLock::new();
    STATE.get_or_init(|| {
        Arc::new(Mutex::new(ScannerInner {
            generation: 0,
            focus_version: 0,
            current_folder: String::new(),
            current_file: None,
            paused: false,
            status: BackgroundScanStatus::default(),
        }))
    })
}

/// Normalizes a relative folder path to forward-slash form with no leading/trailing slashes.
pub fn normalize_rel_folder(folder: &str) -> String {
    folder
        .replace('\\', "/")
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Computes a deterministic tree-distance sort key between `current_folder` and `candidate`.
/// Order: current folder -> direct children -> parent -> siblings -> farther folders.
pub fn folder_distance_key(current_folder: &str, candidate: &str) -> (usize, usize, String) {
    let cur = normalize_rel_folder(current_folder);
    let cand = normalize_rel_folder(candidate);
    if cur == cand {
        return (0, 0, cand);
    }
    let cur_segs: Vec<&str> = if cur.is_empty() {
        Vec::new()
    } else {
        cur.split('/').collect()
    };
    let cand_segs: Vec<&str> = if cand.is_empty() {
        Vec::new()
    } else {
        cand.split('/').collect()
    };

    let mut common = 0usize;
    while common < cur_segs.len() && common < cand_segs.len() && cur_segs[common] == cand_segs[common] {
        common += 1;
    }
    let up_steps = cur_segs.len() - common;
    let down_steps = cand_segs.len() - common;
    (up_steps + down_steps, up_steps, cand)
}

/// Sorts folder entries closest-first relative to `current_folder`.
pub fn sort_folders_by_proximity(folders: &mut [(String, PathBuf)], current_folder: &str) {
    folders.sort_by(|a, b| {
        folder_distance_key(current_folder, &a.0).cmp(&folder_distance_key(current_folder, &b.0))
    });
}

/// Collects all non-skipped folders recursively without opening image files.
pub fn discover_library_folders(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![(String::new(), root.to_path_buf())];

    while let Some((rel, abs)) = stack.pop() {
        out.push((rel.clone(), abs.clone()));
        let Ok(entries) = fs::read_dir(&abs) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if should_skip_dir_name(name) {
                continue;
            }
            let child_rel = if rel.is_empty() {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            };
            subdirs.push((child_rel, entry.path()));
        }
        subdirs.sort_by(|a, b| b.0.to_ascii_lowercase().cmp(&a.0.to_ascii_lowercase()));
        stack.extend(subdirs);
    }

    out
}

fn compute_percent(cached: usize, total: usize) -> f32 {
    if total == 0 {
        return 100.0;
    }
    ((cached as f32 / total as f32) * 1000.0).round() / 10.0
}

#[derive(Debug, Clone)]
struct FolderScanSummary {
    total: usize,
    cached: usize,
    done: bool,
}

fn update_progress(
    state: &Arc<Mutex<ScannerInner>>,
    generation: u64,
    summaries: &HashMap<String, FolderScanSummary>,
    total_folders: usize,
    current_folder: &str,
    current_file: &str,
) {
    let total_files: usize = summaries.values().map(|s| s.total).sum();
    let cached_files: usize = summaries.values().map(|s| s.cached).sum();
    let scanned_folders = summaries.values().filter(|s| s.done).count();
    let percent = compute_percent(cached_files, total_files);

    let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
    if inner.generation != generation {
        return;
    }
    inner.status = BackgroundScanStatus {
        state: if inner.paused { "paused" } else { "scanning" }.into(),
        cached_files,
        total_files,
        scanned_folders,
        total_folders,
        current_folder: current_folder.to_string(),
        current_file: current_file.to_string(),
        percent,
        last_error: None,
    };
}

fn run_scan_loop(state: Arc<Mutex<ScannerInner>>, generation: u64, cfg: ScanConfig, pace_delay: Duration) {
    let t_discover = Instant::now();
    let mut folders = discover_library_folders(&cfg.library_path);
    let total_folders = folders.len();
    crate::perf_log::log_lazy("scan.discover", || {
        format!("folders={} ms={}", total_folders, t_discover.elapsed().as_millis())
    });

    {
        let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
        if inner.generation != generation {
            return;
        }
        inner.status.state = "scanning".into();
        inner.status.total_folders = total_folders;
        inner.status.scanned_folders = 0;
        inner.status.last_error = None;
    }

    let mut summaries: HashMap<String, FolderScanSummary> = HashMap::new();
    let mut pending_folders: HashSet<String> = folders.iter().map(|(rel, _)| rel.clone()).collect();
    let mut last_focus_version: u64 = u64::MAX;

    loop {
        let (paused, current_folder, focus_version) = {
            let inner = state.lock().unwrap_or_else(|e| e.into_inner());
            if inner.generation != generation {
                return;
            }
            (inner.paused, inner.current_folder.clone(), inner.focus_version)
        };

        if paused {
            {
                let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
                if inner.generation != generation {
                    return;
                }
                inner.status.state = "paused".into();
                inner.status.current_file.clear();
            }
            thread::sleep(Duration::from_millis(120));
            continue;
        }

        // Yield completely while the user's open folder is actively indexing or streaming views,
        // and briefly after any foreground navigation so the visible folder gets 100% of CPU & SMB.
        if !pace_delay.is_zero() && (is_active_folder_indexing() || is_foreground_busy(250)) {
            thread::sleep(Duration::from_millis(120));
            continue;
        }

        if focus_version != last_focus_version {
            sort_folders_by_proximity(&mut folders, &current_folder);
            last_focus_version = focus_version;
        }

        // Pick the closest pending folder (prefer non-active folders while active folder has its own indexer).
        let next_folder_opt = folders
            .iter()
            .find(|(rel, abs)| pending_folders.contains(rel) && !is_active_folder_path(abs))
            .or_else(|| folders.iter().find(|(rel, _)| pending_folders.contains(rel)))
            .cloned();

        let Some((rel, abs_dir)) = next_folder_opt else {
            let total_files: usize = summaries.values().map(|s| s.total).sum();
            let cached_files: usize = summaries.values().map(|s| s.cached).sum();
            let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
            if inner.generation != generation {
                return;
            }
            inner.status = BackgroundScanStatus {
                state: "complete".into(),
                cached_files,
                total_files,
                scanned_folders: total_folders,
                total_folders,
                current_folder: String::new(),
                current_file: String::new(),
                percent: 100.0,
                last_error: None,
            };
            return;
        };

        // If this is the currently active folder, wait/skip rewriting while its own indexer is active.
        if is_active_folder_path(&abs_dir) {
            let (total, cached, missing) = inspect_folder_cache_filenames(&abs_dir);
            if missing.is_empty() {
                summaries.insert(rel.clone(), FolderScanSummary { total, cached, done: true });
                pending_folders.remove(&rel);
                update_progress(&state, generation, &summaries, total_folders, &rel, "");
                continue;
            }
            // Let the active folder's parallel indexer finish it without competing for writes.
            summaries.insert(rel.clone(), FolderScanSummary { total, cached, done: false });
            update_progress(&state, generation, &summaries, total_folders, &rel, "");
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        let (total, cached, missing) = inspect_folder_cache_filenames(&abs_dir);
        if missing.is_empty() {
            summaries.insert(rel.clone(), FolderScanSummary { total, cached, done: true });
            pending_folders.remove(&rel);
            update_progress(&state, generation, &summaries, total_folders, &rel, "");
            continue;
        }

        summaries.insert(rel.clone(), FolderScanSummary { total, cached, done: false });
        update_progress(
            &state,
            generation,
            &summaries,
            total_folders,
            &rel,
            &format!("{} photos", missing.len()),
        );

        let should_cancel = || {
            let inner = state.lock().unwrap_or_else(|e| e.into_inner());
            inner.generation != generation
                || inner.paused
                || is_active_folder_path(&abs_dir)
                || (!pace_delay.is_zero() && is_active_folder_indexing())
        };

        let t_folder = Instant::now();
        match build_folder_cache_atomic(&abs_dir, cfg.max_edge, cfg.quality, false, should_cancel) {
            Ok((disk_total, db_bytes, rebuilt)) => {
                crate::perf_log::log_lazy("scan.folder_done", || {
                    format!(
                        "folder={:?} total={} rebuilt={} bytes={} ms={}",
                        if rel.is_empty() { "/" } else { &rel },
                        disk_total,
                        rebuilt,
                        db_bytes,
                        t_folder.elapsed().as_millis()
                    )
                });
                summaries.insert(
                    rel.clone(),
                    FolderScanSummary {
                        total: disk_total,
                        cached: disk_total,
                        done: true,
                    },
                );
                pending_folders.remove(&rel);
            }
            Err(err) => {
                if err == "Cancelled" {
                    continue;
                }
                crate::perf_log::log_lazy("scan.folder_err", || {
                    format!("folder={:?} err={:?}", rel, err)
                });
                summaries.insert(
                    rel.clone(),
                    FolderScanSummary {
                        total,
                        cached,
                        done: true,
                    },
                );
                pending_folders.remove(&rel);
            }
        }

        update_progress(&state, generation, &summaries, total_folders, &rel, "");

        if !pace_delay.is_zero() {
            thread::sleep(pace_delay);
        }
    }
}

/// Starts (or restarts) the background library cache scan on a dedicated worker thread.
pub fn start_background_scan(cfg: ScanConfig) -> BackgroundScanStatus {
    let state = scanner_state().clone();
    let (generation, status) = {
        let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
        inner.generation = inner.generation.wrapping_add(1);
        inner.paused = false;
        inner.status = BackgroundScanStatus {
            state: "scanning".into(),
            ..Default::default()
        };
        (inner.generation, inner.status.clone())
    };

    let worker_state = state;
    thread::Builder::new()
        .name("photodigest-bg-cache".into())
        .spawn(move || {
            run_scan_loop(worker_state, generation, cfg, Duration::from_millis(20));
        })
        .ok();

    status
}

pub fn pause_background_scan() -> BackgroundScanStatus {
    let state = scanner_state();
    let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
    inner.paused = true;
    if inner.status.state == "scanning" {
        inner.status.state = "paused".into();
        inner.status.current_file.clear();
    }
    inner.status.clone()
}

pub fn stop_background_scan() {
    let state = scanner_state();
    let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
    inner.generation = inner.generation.wrapping_add(1);
    inner.paused = false;
    inner.status = BackgroundScanStatus::default();
}

pub fn set_background_scan_focus(folder: String, file_name: Option<String>) {
    record_foreground_activity();
    let normalized = normalize_rel_folder(&folder);
    let cleaned_file = file_name.filter(|s| !s.is_empty());
    let state = scanner_state();
    let mut inner = state.lock().unwrap_or_else(|e| e.into_inner());
    if inner.current_folder != normalized || inner.current_file != cleaned_file {
        inner.current_folder = normalized;
        inner.current_file = cleaned_file;
        inner.focus_version = inner.focus_version.wrapping_add(1);
    }
}

pub fn get_background_scan_status() -> BackgroundScanStatus {
    let state = scanner_state();
    let inner = state.lock().unwrap_or_else(|e| e.into_inner());
    inner.status.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbImage};

    fn write_test_jpeg(path: &Path, w: u32, h: u32) {
        let img = RgbImage::from_pixel(w, h, image::Rgb([70, 140, 210]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        fs::write(path, cursor.into_inner()).expect("write jpeg");
    }

    #[test]
    fn folder_proximity_orders_current_child_parent_sibling_then_far() {
        let mut folders = vec![
            ("2025/Winter".to_string(), PathBuf::from("a")),
            ("2026/Summer/Hiking".to_string(), PathBuf::from("b")),
            ("2026/Summer".to_string(), PathBuf::from("c")),
            ("2026/Summer/Beach/Sunset".to_string(), PathBuf::from("d")),
            ("2026/Spring".to_string(), PathBuf::from("e")),
            ("2026/Summer/Beach".to_string(), PathBuf::from("f")),
        ];

        sort_folders_by_proximity(&mut folders, "2026/Summer/Beach");
        let names: Vec<&str> = folders.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "2026/Summer/Beach",
                "2026/Summer/Beach/Sunset",
                "2026/Summer",
                "2026/Summer/Hiking",
                "2026/Spring",
                "2025/Winter",
            ]
        );
    }

    #[test]
    fn normalize_rel_folder_cleans_slashes_and_dots() {
        assert_eq!(normalize_rel_folder(r"\2026\Trip\Day 1\"), "2026/Trip/Day 1");
        assert_eq!(normalize_rel_folder("/./2026//Beach/"), "2026/Beach");
        assert_eq!(normalize_rel_folder("/"), "");
    }

    #[test]
    fn background_scan_builds_binary_caches_and_stops_at_100_percent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let f_root = dir.path();
        let f_beach = f_root.join("2026").join("Beach");
        let f_winter = f_root.join("2025").join("Winter");
        fs::create_dir_all(&f_beach).expect("mkdir beach");
        fs::create_dir_all(&f_winter).expect("mkdir winter");
        fs::create_dir_all(f_root.join(".recycle_bin")).expect("mkdir recycle bin");

        write_test_jpeg(&f_beach.join("1.jpg"), 320, 240);
        write_test_jpeg(&f_beach.join("2.jpg"), 320, 240);
        write_test_jpeg(&f_winter.join("a.jpg"), 320, 240);
        write_test_jpeg(&f_root.join(".recycle_bin").join("ignored.jpg"), 320, 240);

        let local_state = Arc::new(Mutex::new(ScannerInner {
            generation: 1,
            focus_version: 0,
            current_folder: "2026/Beach".into(),
            current_file: Some("2.jpg".into()),
            paused: false,
            status: BackgroundScanStatus::default(),
        }));

        let cfg = ScanConfig {
            library_path: f_root.to_path_buf(),
            max_edge: 1280,
            quality: 80,
        };

        run_scan_loop(local_state.clone(), 1, cfg, Duration::ZERO);

        let status = local_state.lock().unwrap().status.clone();
        assert_eq!(status.state, "complete");
        assert_eq!(status.total_files, 3);
        assert_eq!(status.cached_files, 3);
        assert_eq!(status.percent, 100.0);

        assert!(f_beach.join(CACHE_DB_FILENAME).exists());
        assert!(f_winter.join(CACHE_DB_FILENAME).exists());
        assert!(!f_root.join(".recycle_bin").join(CACHE_DB_FILENAME).exists());

        let (total, cached, missing) = inspect_folder_cache_filenames(&f_beach);
        assert_eq!(total, 2);
        assert_eq!(cached, 2);
        assert!(missing.is_empty());
    }
}
