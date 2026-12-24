// SPDX-License-Identifier: GPL-2.0-only
// Prioritized background library cache scanner for PhotoDigest.
//
// Priority order:
//   1. Files closest to the file currently being viewed (anchor, +1, -1, +2, -2, ...)
//   2. All remaining uncached/stale files in the current folder
//   3. Every other folder in the library, ordered closest-first by folder-tree distance
//   4. Stops automatically (thread exits cleanly) once 100% of the library is cached

use crate::cache::{
    encode_and_store_from_bytes, get_cached_fresh_map, is_foreground_busy,
    list_image_entries_fast, record_foreground_activity, try_claim_cache_job,
    try_claim_encode_slot,
};
use crate::commands::should_skip_dir_name;
use crate::exif::read_exif_metadata_from_bytes;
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

/// Orders files inside a folder radiating outward from `current_file` (anchor, +1, -1, +2, -2, ...).
pub fn prioritize_files_around<T, F>(items: &[T], current_file: Option<&str>, name_of: F) -> Vec<usize>
where
    F: Fn(&T) -> &str,
{
    let mut indices: Vec<usize> = (0..items.len()).collect();
    if let Some(target) = current_file {
        if let Some(anchor) = items.iter().position(|item| name_of(item) == target) {
            indices.sort_by_key(|&i| {
                let dist = i.abs_diff(anchor);
                let behind_penalty = if i >= anchor { 0u8 } else { 1u8 };
                (dist, behind_penalty)
            });
        }
    }
    indices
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

fn is_entry_fresh(
    fresh_map: &HashMap<String, (u64, i64, u32, bool)>,
    name: &str,
    fsize: u64,
    mtime: i64,
    max_edge: u32,
) -> bool {
    match fresh_map.get(name) {
        Some(&(cs, cm, ce, has_blobs)) => has_blobs && cs == fsize && cm == mtime && ce == max_edge,
        None => false,
    }
}

/// Checks a single folder's disk listing vs SQLite cache and returns:
/// `(total_files, cached_files, uncached_entries)`.
fn inspect_folder_cache(
    abs_dir: &Path,
    max_edge: u32,
    failed: &HashSet<(PathBuf, u64, i64)>,
) -> (usize, usize, Vec<(String, u64, i64)>) {
    let entries = list_image_entries_fast(abs_dir);
    if entries.is_empty() {
        return (0, 0, Vec::new());
    }
    let fresh_map = get_cached_fresh_map(abs_dir);
    let mut cached = 0usize;
    let mut missing = Vec::new();
    for (name, fsize, mtime) in entries {
        if is_entry_fresh(&fresh_map, &name, fsize, mtime, max_edge) {
            cached += 1;
        } else if !failed.contains(&(abs_dir.join(&name), fsize, mtime)) {
            missing.push((name, fsize, mtime));
        }
    }
    let total = cached + missing.len();
    (total, cached, missing)
}

#[derive(Debug, Clone)]
struct FolderScanSummary {
    total: usize,
    cached: usize,
    done: bool,
}

fn run_scan_loop(state: Arc<Mutex<ScannerInner>>, generation: u64, cfg: ScanConfig, pace_delay: Duration) {
    let t_discover = Instant::now();
    let mut folders = discover_library_folders(&cfg.library_path);
    let total_folders = folders.len();
    crate::perf_log::log_lazy("scan.discover", || {
        format!(
            "folders={} ms={}",
            total_folders,
            t_discover.elapsed().as_millis()
        )
    });
    let mut summaries: HashMap<String, FolderScanSummary> = HashMap::new();
    let mut failed: HashSet<(PathBuf, u64, i64)> = HashSet::new();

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

    // Track which folders still need an initial inspection or have missing files.
    let mut pending_folders: HashSet<String> = folders.iter().map(|(rel, _)| rel.clone()).collect();
    let mut cached_file_cache: HashMap<String, Vec<(String, u64, i64)>> = HashMap::new();
    let mut last_focus_version: u64 = u64::MAX;

    loop {
        let (paused, current_folder, current_file, focus_version) = {
            let inner = state.lock().unwrap_or_else(|e| e.into_inner());
            if inner.generation != generation {
                return;
            }
            (
                inner.paused,
                inner.current_folder.clone(),
                inner.current_file.clone(),
                inner.focus_version,
            )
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

        // Always yield CPU and SMB bandwidth while the user is actively navigating.
        if !pace_delay.is_zero() && is_foreground_busy(650) {
            thread::sleep(Duration::from_millis(160));
            continue;
        }

        // Re-sort folders by proximity whenever the active folder/file changes.
        if focus_version != last_focus_version {
            sort_folders_by_proximity(&mut folders, &current_folder);
            last_focus_version = focus_version;
            // Re-mark the newly focused folder as pending in case user added/edited a file there.
            if !summaries.get(&current_folder).map(|s| s.done).unwrap_or(false) {
                pending_folders.insert(current_folder.clone());
            }
        }

        // Find the closest folder that still has uncached or uninspected files.
        let next_folder_opt = folders
            .iter()
            .find(|(rel, _)| pending_folders.contains(rel))
            .cloned();

        let Some((rel, abs_dir)) = next_folder_opt else {
            // 100% of library folders are scanned and cached — stop cleanly!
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

        // Ensure we have the list of missing files for this folder.
        let missing_entries = if let Some(list) = cached_file_cache.get(&rel) {
            list.clone()
        } else {
            let t_inspect = Instant::now();
            let (total, cached, missing) = inspect_folder_cache(&abs_dir, cfg.max_edge, &failed);
            crate::perf_log::log_lazy("scan.folder_inspect", || {
                format!(
                    "folder={:?} total={} cached={} missing={} ms={}",
                    if rel.is_empty() { "/" } else { &rel },
                    total,
                    cached,
                    missing.len(),
                    t_inspect.elapsed().as_millis()
                )
            });
            let done = missing.is_empty();
            summaries.insert(rel.clone(), FolderScanSummary { total, cached, done });
            if done {
                pending_folders.remove(&rel);
                update_progress(&state, generation, &summaries, total_folders, &rel, "");
                continue;
            }
            cached_file_cache.insert(rel.clone(), missing.clone());
            missing
        };

        if missing_entries.is_empty() {
            pending_folders.remove(&rel);
            cached_file_cache.remove(&rel);
            if let Some(s) = summaries.get_mut(&rel) {
                s.done = true;
            }
            update_progress(&state, generation, &summaries, total_folders, &rel, "");
            continue;
        }

        // Prioritize files near the currently viewed file if we are in the active folder.
        let anchor = if rel == current_folder {
            current_file.as_deref()
        } else {
            None
        };
        let order = prioritize_files_around(&missing_entries, anchor, |e| &e.0);
        let Some(&chosen_idx) = order.first() else {
            pending_folders.remove(&rel);
            cached_file_cache.remove(&rel);
            continue;
        };
        let (file_name, fsize, mtime) = missing_entries[chosen_idx].clone();
        let full_path = abs_dir.join(&file_name);

        update_progress(&state, generation, &summaries, total_folders, &rel, &file_name);

        // Skip temporarily if foreground viewer is already encoding a photo or this exact file.
        let Some(encode_slot) = try_claim_encode_slot() else {
            thread::sleep(Duration::from_millis(80));
            continue;
        };
        let Some(guard) = try_claim_cache_job(&full_path) else {
            drop(encode_slot);
            thread::sleep(Duration::from_millis(60));
            continue;
        };

        // Remove this entry from our local pending list so we never retry endlessly in a pass.
        if let Some(list) = cached_file_cache.get_mut(&rel) {
            list.retain(|e| e.0 != file_name);
        }

        let label = if rel.is_empty() { "/" } else { &rel };
        let t_file = Instant::now();
        let t_read = Instant::now();
        let read_res = fs::read(&full_path);
        let read_ms = t_read.elapsed().as_millis();
        let (ok, encode_ms, err_msg) = match read_res {
            Ok(bytes) => {
                let t_enc = Instant::now();
                let exif = read_exif_metadata_from_bytes(&full_path, &bytes);
                let res = encode_and_store_from_bytes(
                    &abs_dir,
                    label,
                    &file_name,
                    &bytes,
                    fsize,
                    mtime,
                    exif,
                    cfg.max_edge,
                    cfg.quality,
                );
                let enc_ms = t_enc.elapsed().as_millis();
                match res {
                    Ok(_) => (true, enc_ms, String::new()),
                    Err(e) => (false, enc_ms, e),
                }
            }
            Err(e) => (false, 0, format!("read failed: {e}")),
        };
        drop(guard);
        drop(encode_slot);

        crate::perf_log::log_lazy("scan.file", || {
            format!(
                "folder={:?} file={:?} ok={} read_ms={} encode_store_ms={} total_ms={} err={:?}",
                label,
                file_name,
                ok,
                read_ms,
                encode_ms,
                t_file.elapsed().as_millis(),
                err_msg
            )
        });

        if ok {
            if let Some(s) = summaries.get_mut(&rel) {
                s.cached = (s.cached + 1).min(s.total);
            }
        } else {
            failed.insert((full_path, fsize, mtime));
            if let Some(s) = summaries.get_mut(&rel) {
                s.total = s.total.saturating_sub(1);
            }
        }

        let remaining_in_folder = cached_file_cache
            .get(&rel)
            .map(|l| l.is_empty())
            .unwrap_or(true);
        if remaining_in_folder {
            cached_file_cache.remove(&rel);
            pending_folders.remove(&rel);
            if let Some(s) = summaries.get_mut(&rel) {
                s.done = true;
            }
        }

        update_progress(&state, generation, &summaries, total_folders, &rel, &file_name);

        if !pace_delay.is_zero() {
            thread::sleep(pace_delay);
        }
    }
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
            run_scan_loop(worker_state, generation, cfg, Duration::from_millis(25));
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
    use crate::cache::invalidate_readonly_conn;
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
    fn file_priority_radiates_outward_from_current_file() {
        let files = vec!["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg"];
        let order = prioritize_files_around(&files, Some("c.jpg"), |s| s);
        let ordered_names: Vec<&str> = order.into_iter().map(|i| files[i]).collect();
        assert_eq!(
            ordered_names,
            vec!["c.jpg", "d.jpg", "b.jpg", "e.jpg", "a.jpg", "f.jpg"]
        );

        let fallback = prioritize_files_around(&files, None, |s| s);
        assert_eq!(fallback, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn normalize_rel_folder_cleans_slashes_and_dots() {
        assert_eq!(normalize_rel_folder(r"\2026\Trip\Day 1\"), "2026/Trip/Day 1");
        assert_eq!(normalize_rel_folder("/./2026//Beach/"), "2026/Beach");
        assert_eq!(normalize_rel_folder("/"), "");
    }

    #[test]
    fn background_scan_caches_entire_library_and_stops_at_100_percent() {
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

        let folders = discover_library_folders(f_root);
        let rels: Vec<&str> = folders.iter().map(|(r, _)| r.as_str()).collect();
        assert!(!rels.iter().any(|r| r.contains(".recycle_bin")));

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

        // Confirm SQLite databases were written for both real photo folders (and not .recycle_bin)
        assert!(f_beach.join("image_cache.db").exists());
        assert!(f_winter.join("image_cache.db").exists());
        assert!(!f_root.join(".recycle_bin").join("image_cache.db").exists());

        // Confirm freshness map shows both blobs populated
        let beach_map = get_cached_fresh_map(&f_beach);
        assert_eq!(beach_map.len(), 2);
        assert!(beach_map.values().all(|&(_, _, edge, has_blobs)| edge == 1280 && has_blobs));

        invalidate_readonly_conn(&f_beach);
        invalidate_readonly_conn(&f_winter);
    }
}
