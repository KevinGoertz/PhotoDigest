// SPDX-License-Identifier: GPL-2.0-only
// Native Tauri 2 command backend for PhotoDigest on Windows.
// Every filesystem / binary cache / image command is `async` and executed via
// `tauri::async_runtime::spawn_blocking` so the WebView2 UI thread NEVER freezes,
// even when pointed at massive multi-terabyte photo archives.

use crate::cache::{
    apply_exif_orientation, build_folder_cache_atomic, commit_applied_delete,
    commit_applied_rating, commit_applied_renames_batch, drop_active_folder_if_matches,
    encode_resized_jpeg, file_mtime_ms, flush_active_folder_force, flush_active_folder_if_dirty,
    get_directory_cache_stats, list_image_files_on_disk, lookup_blob_in_memory,
    lookup_meta_in_memory, open_folder_into_memory, prune_missing_cache_entries,
    read_single_view_from_disk, record_foreground_activity, revert_staged_rating,
    snapshot_pending_ops, stage_bulk_rate, stage_delete_photo, stage_rate_photo,
    stage_rename_photo, CachedImageRecord, DirectoryCacheStats, CACHE_DB_FILENAME,
};
use crate::exif::{read_exif_metadata, read_exif_metadata_from_bytes, write_exif_rating, ExifMetadata};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::http::{Response, StatusCode};
use tauri_plugin_dialog::DialogExt;

const RECYCLE_BIN_DIR: &str = ".recycle_bin";
const MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub library_path: String,
    pub view_max_edge: u32,
    pub thumb_quality: u8,
    pub dir_sort_order: String,
    pub python_rename_script_path: String,
    #[serde(default)]
    pub perf_log_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryNode {
    pub name: String,
    pub path: String,
    pub photo_count: usize,
    pub total_photo_count: usize,
    pub modified_at: i64,
    pub has_cache_db: bool,
    pub has_children: bool,
    pub children: Vec<DirectoryNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoPayload {
    pub data_url: String,
    pub meta: Option<CachedImageRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeResponse {
    pub root: DirectoryNode,
    pub recycle_bin_count: usize,
    pub library_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderPhotosResponse {
    pub folder: String,
    pub photos: Vec<CachedImageRecord>,
    pub total_in_folder: usize,
    pub db_size_bytes: u64,
    pub rebuilt_count: usize,
    pub cache_max_edge: u32,
    pub indexing: bool,
    pub views_loaded: bool,
    pub pending_count: usize,
    pub pending_delete_count: usize,
    pub pending_rating_count: usize,
    pub pending_rename_count: usize,
    pub cached_count: usize,
    pub rating_counts: [usize; 6],
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApplyProgress {
    pub active: bool,
    pub done: usize,
    pub total: usize,
    /// One of: "idle" | "deleting" | "rating" | "renaming" | "saving" | "done"
    pub phase: String,
    pub started_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<f32>,
}

fn apply_progress_store() -> &'static Mutex<ApplyProgress> {
    static STORE: OnceLock<Mutex<ApplyProgress>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(ApplyProgress {
            phase: "idle".into(),
            ..Default::default()
        })
    })
}

fn set_apply_progress(done: usize, total: usize, phase: &str, started_at_ms: i64, active: bool) {
    let eta_seconds = if !active {
        Some(0.0)
    } else if done == 0 || total == 0 {
        None
    } else if done >= total {
        Some(0.0)
    } else {
        let elapsed_s = (now_ms().saturating_sub(started_at_ms)).max(1) as f64 / 1000.0;
        let rate = done as f64 / elapsed_s;
        let rem = total.saturating_sub(done) as f64 / rate.max(0.0001);
        Some(rem.max(0.0) as f32)
    };
    let mut guard = apply_progress_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = ApplyProgress {
        active,
        done,
        total,
        phase: phase.to_string(),
        started_at_ms,
        eta_seconds,
    };
}

#[tauri::command]
pub fn get_apply_progress() -> ApplyProgress {
    let guard = apply_progress_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.clone()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecycleBinEntry {
    pub recycle_id: String,
    pub stored_file_name: String,
    pub original_folder: String,
    pub original_file_name: String,
    pub previous_rating: u8,
    pub deleted_at: i64,
    pub file_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoAction {
    pub id: String,
    #[serde(rename = "type")]
    pub action_type: String,
    pub folder: String,
    pub file_name: String,
    pub previous_rating: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_rating: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recycle_id: Option<String>,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateResponse {
    pub exif: ExifMetadata,
    pub previous_rating: u8,
    pub undo_action: UndoAction,
    #[serde(default)]
    pub staged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenamePhotoResponse {
    pub record: CachedImageRecord,
    pub previous_name: String,
    pub undo_action: UndoAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyChangesResponse {
    pub ratings_applied: usize,
    pub renames_applied: usize,
    pub deletes_applied: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResponse {
    pub entry: RecycleBinEntry,
    pub undo_action: UndoAction,
    #[serde(default)]
    pub staged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoResponse {
    pub empty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<UndoAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored_rating: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_undo: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoHistoryResponse {
    pub count: usize,
    pub top: Option<UndoAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResponse {
    pub folder: String,
    pub file_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebuildResponse {
    pub folders_rebuilt: usize,
    pub photos_rebuilt: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkRateResponse {
    pub updated_count: usize,
    pub failed_count: usize,
    pub rating: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameResponse {
    pub scope: String,
    pub target_path: String,
    pub stdout: String,
    pub folders_reconciled: usize,
    pub rows_pruned: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoFileInfo {
    pub path: String,
    pub description: String,
    pub exists: bool,
    pub preview: String,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn should_skip_dir_name(name: &str) -> bool {
    if name.starts_with('.') || name == RECYCLE_BIN_DIR {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "$recycle.bin" | "system volume information" | "$winreagent" | "recovery" | "msocache"
    )
}

fn app_data_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("PhotoDigest");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn config_file_path() -> PathBuf {
    app_data_dir().join("config.json")
}

fn undo_file_path() -> PathBuf {
    app_data_dir().join("undo.json")
}

fn default_library_dir() -> PathBuf {
    if let Some(pic) = dirs::picture_dir() {
        if pic.exists() {
            return pic;
        }
    }
    let fallback = app_data_dir().join("Library");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

fn config_cache() -> &'static RwLock<Option<AppConfig>> {
    static CACHE: OnceLock<RwLock<Option<AppConfig>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

pub(crate) fn load_config_inner() -> AppConfig {
    if let Ok(guard) = config_cache().read() {
        if let Some(ref cfg) = *guard {
            return cfg.clone();
        }
    }

    let cfg_path = config_file_path();
    let loaded = if let Ok(text) = fs::read_to_string(&cfg_path) {
        if let Ok(parsed) = serde_json::from_str::<AppConfig>(&text) {
            if Path::new(&parsed.library_path).is_dir() {
                Some(parsed)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let cfg = loaded.unwrap_or_else(|| {
        let default_cfg = AppConfig {
            library_path: default_library_dir().to_string_lossy().to_string(),
            view_max_edge: 1600,
            thumb_quality: 88,
            dir_sort_order: "name-asc".into(),
            python_rename_script_path: String::new(),
            perf_log_enabled: false,
        };
        let _ = ensure_recycle_bin(Path::new(&default_cfg.library_path));
        if let Ok(json) = serde_json::to_string_pretty(&default_cfg) {
            let _ = fs::write(&cfg_path, json);
        }
        default_cfg
    });

    crate::perf_log::init(
        app_data_dir().join(crate::perf_log::PERF_LOG_FILENAME),
        cfg.perf_log_enabled,
    );

    if let Ok(mut guard) = config_cache().write() {
        *guard = Some(cfg.clone());
    }
    cfg
}

fn ensure_recycle_bin(library_root: &Path) -> Result<PathBuf, String> {
    let bin = library_root.join(RECYCLE_BIN_DIR);
    if !bin.exists() {
        fs::create_dir_all(&bin).map_err(|e| format!("Failed creating .recycle_bin: {e}"))?;
    }
    let manifest = bin.join(MANIFEST_FILE);
    if !manifest.exists() {
        fs::write(&manifest, "[]").map_err(|e| format!("Failed creating manifest.json: {e}"))?;
    }
    Ok(bin)
}

fn load_manifest(library_root: &Path) -> Vec<RecycleBinEntry> {
    let manifest_path = library_root.join(RECYCLE_BIN_DIR).join(MANIFEST_FILE);
    let Ok(text) = fs::read_to_string(&manifest_path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_manifest(library_root: &Path, entries: &[RecycleBinEntry]) -> Result<(), String> {
    let bin = ensure_recycle_bin(library_root)?;
    let manifest_path = bin.join(MANIFEST_FILE);
    let tmp_path = bin.join(format!(".tmp_{}_{}", now_ms(), MANIFEST_FILE));
    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| format!("Failed serializing manifest: {e}"))?;
    fs::write(&tmp_path, json).map_err(|e| format!("Failed writing manifest: {e}"))?;
    fs::rename(&tmp_path, &manifest_path)
        .map_err(|e| format!("Failed replacing manifest: {e}"))?;
    Ok(())
}

fn load_undo_stack() -> Vec<UndoAction> {
    let Ok(text) = fs::read_to_string(undo_file_path()) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_undo_stack(stack: &[UndoAction]) {
    let start = stack.len().saturating_sub(100);
    if let Ok(json) = serde_json::to_string_pretty(&stack[start..]) {
        let _ = fs::write(undo_file_path(), json);
    }
}

fn push_undo_action(action: UndoAction) -> UndoAction {
    let mut stack = load_undo_stack();
    stack.push(action.clone());
    save_undo_stack(&stack);
    action
}

fn resolve_safe_folder(library_root: &Path, relative_folder: &str) -> Result<(PathBuf, String), String> {
    let cleaned = relative_folder
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    let mut out = library_root.to_path_buf();
    if !cleaned.is_empty() {
        for part in Path::new(&cleaned).components() {
            match part {
                Component::Normal(seg) => out.push(seg),
                Component::CurDir => {}
                _ => return Err("Invalid folder path".into()),
            }
        }
    }
    Ok((out, cleaned))
}

fn resolve_safe_file(
    library_root: &Path,
    relative_folder: &str,
    file_name: &str,
) -> Result<(PathBuf, PathBuf, String), String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name == "."
        || file_name == ".."
    {
        return Err("Invalid file name".into());
    }
    let (dir, rel) = resolve_safe_folder(library_root, relative_folder)?;
    let file = dir.join(file_name);
    Ok((dir, file, rel))
}

fn sort_nodes(nodes: &mut [DirectoryNode], sort_order: &str) {
    nodes.sort_by(|a, b| match sort_order {
        "name-desc" => b.name.to_ascii_lowercase().cmp(&a.name.to_ascii_lowercase()),
        "date-desc" => b.modified_at.cmp(&a.modified_at),
        "date-asc" => a.modified_at.cmp(&b.modified_at),
        _ => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
    });
}

/// Single-pass child folder summary: counts supported images, checks for `photodigest.cache`,
/// and detects non-skipped subdirectories in ONE `read_dir` call (3x fewer SMB round trips!).
fn summarize_child_folder(dir: &Path) -> (usize, bool, bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, false, false);
    };
    let mut photo_count = 0usize;
    let mut has_cache_db = false;
    let mut has_children = false;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if ft.is_dir() {
            if !has_children && !should_skip_dir_name(name) {
                has_children = true;
            }
        } else if ft.is_file() {
            if name.eq_ignore_ascii_case(CACHE_DB_FILENAME) {
                has_cache_db = true;
            } else if crate::cache::is_supported_image_name(name) {
                photo_count += 1;
            }
        }
    }
    (photo_count, has_cache_db, has_children)
}

const MAX_TREE_CHILD_WORKERS: usize = 6;

fn build_child_node(name: String, path: PathBuf, child_rel: String) -> DirectoryNode {
    let t_child = Instant::now();
    let (photo_count, has_cache_db, has_children) = summarize_child_folder(&path);
    let modified_at = fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let child_ms = t_child.elapsed().as_millis();
    if child_ms >= 50 {
        crate::perf_log::log_lazy("tree.child_slow", || {
            format!("folder={:?} photos={} ms={}", child_rel, photo_count, child_ms)
        });
    }

    DirectoryNode {
        name,
        path: child_rel,
        photo_count,
        total_photo_count: photo_count,
        modified_at,
        has_cache_db,
        has_children,
        children: Vec::new(),
    }
}

/// Fast single-level directory listing — never recursively crawls a whole drive!
/// Uses bounded parallelism (`MAX_TREE_CHILD_WORKERS`) so opening parent folders over SMB
/// overlaps child directory round trips instead of blocking serially.
fn read_direct_children(abs_dir: &Path, rel_posix: &str, sort_order: &str) -> Vec<DirectoryNode> {
    let t_total = Instant::now();
    let mut pending: Vec<(String, PathBuf, String)> = Vec::new();
    let Ok(entries) = fs::read_dir(abs_dir) else {
        return Vec::new();
    };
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
        let child_rel = if rel_posix.is_empty() {
            name.to_string()
        } else {
            format!("{rel_posix}/{name}")
        };
        pending.push((name.to_string(), entry.path(), child_rel));
    }

    let mut children = if pending.len() <= 1 {
        pending
            .into_iter()
            .map(|(name, p, child_rel)| build_child_node(name, p, child_rel))
            .collect()
    } else {
        let next_idx = AtomicUsize::new(0);
        let out = Mutex::new(Vec::with_capacity(pending.len()));
        let worker_count = pending.len().min(MAX_TREE_CHILD_WORKERS);
        let items = &pending;
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some((name, path, child_rel)) = items.get(idx) else {
                        break;
                    };
                    let node = build_child_node(name.clone(), path.clone(), child_rel.clone());
                    out.lock().unwrap_or_else(|e| e.into_inner()).push(node);
                });
            }
        });
        out.into_inner().unwrap_or_else(|e| e.into_inner())
    };

    sort_nodes(&mut children, sort_order);
    crate::perf_log::log_lazy("tree.children", || {
        format!(
            "parent={:?} count={} total_ms={}",
            if rel_posix.is_empty() { "/" } else { rel_posix },
            children.len(),
            t_total.elapsed().as_millis()
        )
    });
    children
}

#[tauri::command]
pub async fn get_config() -> Result<AppConfig, String> {
    tauri::async_runtime::spawn_blocking(|| Ok(load_config_inner()))
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn save_config(config: AppConfig) -> Result<AppConfig, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let lib_path = Path::new(&config.library_path);
        if !lib_path.exists() || !lib_path.is_dir() {
            return Err(format!("Directory does not exist: {}", config.library_path));
        }
        let sort = match config.dir_sort_order.as_str() {
            "name-asc" | "name-desc" | "date-desc" | "date-asc" => config.dir_sort_order,
            _ => "name-asc".into(),
        };
        let sanitized = AppConfig {
            library_path: lib_path.to_string_lossy().to_string(),
            view_max_edge: config.view_max_edge.clamp(640, 3840),
            thumb_quality: config.thumb_quality.clamp(50, 98),
            dir_sort_order: sort,
            python_rename_script_path: config.python_rename_script_path.trim().to_string(),
            perf_log_enabled: config.perf_log_enabled,
        };
        let prev_cfg = load_config_inner();
        if prev_cfg.library_path != sanitized.library_path {
            flush_active_folder_if_dirty();
        }
        let _ = ensure_recycle_bin(lib_path);
        let json = serde_json::to_string_pretty(&sanitized)
            .map_err(|e| format!("Failed serializing config: {e}"))?;
        fs::write(config_file_path(), json).map_err(|e| format!("Failed saving config: {e}"))?;
        if let Ok(mut guard) = config_cache().write() {
            *guard = Some(sanitized.clone());
        }
        crate::perf_log::init(
            app_data_dir().join(crate::perf_log::PERF_LOG_FILENAME),
            sanitized.perf_log_enabled,
        );
        crate::scanner::stop_background_scan();
        Ok(sanitized)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn pick_library_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .map(|p| p.to_string())
    })
    .await
    .map_err(|e| format!("Folder dialog failed: {e}"))
}

/// Returns ONLY the root node + its immediate child folders (instant even on 100,000+ photos!).
#[tauri::command]
pub async fn list_tree(sort: Option<String>) -> Result<TreeResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        record_foreground_activity();
        let cfg = load_config_inner();
        let sort_order = sort.unwrap_or_else(|| cfg.dir_sort_order.clone());
        let lib_root = Path::new(&cfg.library_path);
        let photo_count = list_image_files_on_disk(lib_root).len();
        let children = read_direct_children(lib_root, "", &sort_order);
        let has_children = !children.is_empty();
        let root = DirectoryNode {
            name: lib_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Library Root")
                .to_string(),
            path: String::new(),
            photo_count,
            total_photo_count: photo_count,
            modified_at: file_mtime_ms(lib_root),
            has_cache_db: lib_root.join(CACHE_DB_FILENAME).exists(),
            has_children,
            children,
        };
        let recycle_bin_count = load_manifest(lib_root).len();
        Ok(TreeResponse {
            root,
            recycle_bin_count,
            library_path: cfg.library_path,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

/// Lazy-load direct child folders when the user expands a directory in the tree.
#[tauri::command]
pub async fn list_folder_children(
    folder: String,
    sort: Option<String>,
) -> Result<Vec<DirectoryNode>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        record_foreground_activity();
        let cfg = load_config_inner();
        let sort_order = sort.unwrap_or_else(|| cfg.dir_sort_order.clone());
        let (abs_dir, rel) = resolve_safe_folder(Path::new(&cfg.library_path), &folder)?;
        if !abs_dir.exists() || !abs_dir.is_dir() {
            return Err(format!("Folder not found: {folder}"));
        }
        Ok(read_direct_children(&abs_dir, &rel, &sort_order))
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

/// Instant in-memory folder listing backed by `photodigest.cache`:
/// - Cached folder: loads Header + Meta + Small Thumbs in one sequential burst and streams Views in background.
/// - New folder: returns blank placeholders immediately and populates thumbnails in parallel.
#[tauri::command]
pub async fn list_folder_photos(
    folder: String,
    rating: String,
) -> Result<FolderPhotosResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        record_foreground_activity();
        let cfg = load_config_inner();
        let (abs_dir, rel) = resolve_safe_folder(Path::new(&cfg.library_path), &folder)?;
        if !abs_dir.exists() || !abs_dir.is_dir() {
            return Err(format!("Folder not found: {folder}"));
        }
        let label = if rel.is_empty() { "/" } else { &rel };
        let snap = open_folder_into_memory(
            &abs_dir,
            label,
            cfg.view_max_edge,
            cfg.thumb_quality,
            false,
        )?;

        let mask = parse_rating_filter(&rating);
        let photos: Vec<CachedImageRecord> = snap
            .records
            .into_iter()
            .filter(|r| !r.pending_delete && matches_rating_filter(r.rating, mask))
            .collect();

        Ok(FolderPhotosResponse {
            folder: rel,
            photos,
            total_in_folder: snap.total_in_folder,
            db_size_bytes: snap.db_size_bytes,
            rebuilt_count: 0,
            cache_max_edge: snap.cache_max_edge,
            indexing: snap.indexing,
            views_loaded: snap.views_loaded,
            pending_count: snap.pending_count,
            pending_delete_count: snap.pending_delete_count,
            pending_rating_count: snap.pending_rating_count,
            pending_rename_count: snap.pending_rename_count,
            cached_count: snap.cached_count,
            rating_counts: snap.rating_counts,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn get_photo_data_url(
    folder: String,
    file_name: String,
    variant: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, abs_file, _rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }

        if variant == "original" {
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            return Ok(format!("data:{mime};base64,{}", BASE64.encode(&bytes)));
        }

        let norm_variant = if variant == "small" { "small" } else { "view" };
        if let Some(blob) = lookup_blob_in_memory(&abs_dir, &file_name, norm_variant) {
            return Ok(format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)));
        }

        if norm_variant == "view" {
            if let Some(blob) = read_single_view_from_disk(&abs_dir, &file_name) {
                return Ok(format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)));
            }
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            return Ok(format!("data:{mime};base64,{}", BASE64.encode(&bytes)));
        }

        Err("Thumbnail not ready yet".into())
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

fn image_mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        } else {
            map.insert(percent_decode(pair), String::new());
        }
    }
    map
}

fn binary_response(status: StatusCode, content_type: &str, cache_control: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .header("Cache-Control", cache_control)
        .header("Access-Control-Allow-Origin", "*")
        .body(body)
        .unwrap_or_else(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Vec::new())
                .unwrap()
        })
}

fn text_error_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    binary_response(
        status,
        "text/plain; charset=utf-8",
        "no-store",
        msg.as_bytes().to_vec(),
    )
}

/// Zero-base64 binary protocol handler for `http://pdimg.localhost/...`.
/// Hot cached path serves raw JPEG bytes directly from the in-memory active folder store
/// (zero disk I/O, zero SQLite locks, zero base64 encoding).
pub fn handle_pdimg_request(path: &str, query: &str) -> Response<Vec<u8>> {
    let cfg = load_config_inner();
    handle_pdimg_request_with_config(&cfg, path, query)
}

fn handle_pdimg_request_with_config(cfg: &AppConfig, path: &str, query: &str) -> Response<Vec<u8>> {
    let params = parse_query_params(query);
    let lib_root = Path::new(&cfg.library_path);

    if path == "/bin" {
        let Some(recycle_id) = params.get("id") else {
            return text_error_response(StatusCode::BAD_REQUEST, "Missing recycle bin id");
        };
        let bin = lib_root.join(RECYCLE_BIN_DIR);
        let Some(entry) = load_manifest(lib_root)
            .into_iter()
            .find(|e| &e.recycle_id == recycle_id)
        else {
            return text_error_response(StatusCode::NOT_FOUND, "Recycle bin entry not found");
        };
        let full = bin.join(&entry.stored_file_name);
        let orientation = read_exif_metadata(&full).orientation;
        match image::open(&full).and_then(|raw_img| {
            let img = apply_exif_orientation(raw_img, orientation);
            encode_resized_jpeg(&img, 360, 78).map_err(|_| {
                image::ImageError::IoError(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "JPEG encode failed",
                ))
            })
        }) {
            Ok(bytes) => binary_response(
                StatusCode::OK,
                "image/jpeg",
                "public, max-age=3600",
                bytes,
            ),
            Err(e) => text_error_response(StatusCode::NOT_FOUND, &format!("Preview failed: {e}")),
        }
    } else if path == "/photo" {
        record_foreground_activity();
        let folder = params.get("folder").map(String::as_str).unwrap_or("");
        let Some(file_name) = params.get("file") else {
            return text_error_response(StatusCode::BAD_REQUEST, "Missing file");
        };
        let variant = params.get("variant").map(String::as_str).unwrap_or("view");

        let Ok((abs_dir, abs_file, rel)) = resolve_safe_file(lib_root, folder, file_name) else {
            return text_error_response(StatusCode::BAD_REQUEST, "Invalid path");
        };

        // 1. Original image requested directly
        if variant == "original" {
            return match fs::read(&abs_file) {
                Ok(bytes) => binary_response(
                    StatusCode::OK,
                    image_mime_for_path(&abs_file),
                    "public, max-age=300",
                    bytes,
                ),
                Err(e) => text_error_response(StatusCode::NOT_FOUND, &format!("Read failed: {e}")),
            };
        }

        // 2. HOT PATH: serve raw JPEG bytes directly from in-memory active folder store!
        let t_req = Instant::now();
        let norm_variant = if variant == "small" { "small" } else { "view" };
        if let Some(blob) = lookup_blob_in_memory(&abs_dir, file_name, norm_variant) {
            let blob_len = blob.len();
            crate::perf_log::log_lazy("pdimg.photo", || {
                format!(
                    "variant={} status=mem_hit folder={:?} file={:?} total_ms={} bytes={}",
                    norm_variant,
                    rel,
                    file_name,
                    t_req.elapsed().as_millis(),
                    blob_len
                )
            });
            return binary_response(
                StatusCode::OK,
                "image/jpeg",
                "public, max-age=31536000, immutable",
                blob,
            );
        }

        // 3. Viewer (`view`) fallback: if background view stream hasn't finished yet, read just
        //    this one slice from `photodigest.cache`; otherwise stream the original file directly.
        if norm_variant == "view" {
            if let Some(blob) = read_single_view_from_disk(&abs_dir, file_name) {
                let blob_len = blob.len();
                crate::perf_log::log_lazy("pdimg.photo", || {
                    format!(
                        "variant=view status=disk_cache_hit folder={:?} file={:?} total_ms={} bytes={}",
                        rel,
                        file_name,
                        t_req.elapsed().as_millis(),
                        blob_len
                    )
                });
                return binary_response(
                    StatusCode::OK,
                    "image/jpeg",
                    "public, max-age=31536000, immutable",
                    blob,
                );
            }

            return match fs::read(&abs_file) {
                Ok(bytes) => {
                    let raw_len = bytes.len();
                    crate::perf_log::log_lazy("pdimg.photo", || {
                        format!(
                            "variant=view status=raw_disk folder={:?} file={:?} total_ms={} bytes={}",
                            rel,
                            file_name,
                            t_req.elapsed().as_millis(),
                            raw_len
                        )
                    });
                    binary_response(
                        StatusCode::OK,
                        image_mime_for_path(&abs_file),
                        "public, max-age=300",
                        bytes,
                    )
                }
                Err(e) => text_error_response(StatusCode::NOT_FOUND, &format!("Read failed: {e}")),
            };
        }

        // 4. Grid thumbnail (`small`) not indexed yet: return 404 no-store so UI keeps blank tile
        //    until parallel active-folder workers finish encoding this photo.
        text_error_response(StatusCode::NOT_FOUND, "Thumbnail not ready yet")
    } else {
        text_error_response(StatusCode::NOT_FOUND, "Unknown pdimg route")
    }
}

/// Lightweight metadata-only command backed by the in-memory active folder store.
#[tauri::command]
pub async fn get_photo_meta(
    folder: String,
    file_name: String,
) -> Result<CachedImageRecord, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, abs_file, _) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if let Some(rec) = lookup_meta_in_memory(&abs_dir, &file_name) {
            return Ok(rec);
        }

        let fs_meta = fs::metadata(&abs_file).map_err(|e| format!("Stat failed: {e}"))?;
        let fsize = fs_meta.len();
        let mtime = fs_meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let exif = read_exif_metadata(&abs_file);
        let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
                .map(|d| d.to_rfc3339())
                .unwrap_or_default()
        });
        Ok(CachedImageRecord {
            file_name,
            pending_file_name: None,
            file_size: fsize,
            modified_at: mtime,
            rating: exif.rating,
            committed_rating: exif.rating,
            pending_rating: None,
            pending_delete: false,
            width: 0,
            height: 0,
            date_taken,
            exif,
            cache_max_edge: cfg.view_max_edge,
            updated_at: 0,
            has_thumb: false,
            has_view: false,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn get_photo_thumb_and_meta(
    folder: String,
    file_name: String,
    variant: String,
) -> Result<PhotoPayload, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, abs_file, _rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }

        if variant == "original" {
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            return Ok(PhotoPayload {
                data_url: format!("data:{mime};base64,{}", BASE64.encode(&bytes)),
                meta: lookup_meta_in_memory(&abs_dir, &file_name),
            });
        }

        let norm_variant = if variant == "small" { "small" } else { "view" };
        if let Some(blob) = lookup_blob_in_memory(&abs_dir, &file_name, norm_variant) {
            return Ok(PhotoPayload {
                data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)),
                meta: lookup_meta_in_memory(&abs_dir, &file_name),
            });
        }

        if norm_variant == "view" {
            if let Some(blob) = read_single_view_from_disk(&abs_dir, &file_name) {
                return Ok(PhotoPayload {
                    data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)),
                    meta: lookup_meta_in_memory(&abs_dir, &file_name),
                });
            }
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            let meta = lookup_meta_in_memory(&abs_dir, &file_name).or_else(|| {
                let fs_meta = fs::metadata(&abs_file).ok()?;
                let fsize = fs_meta.len();
                let mtime = fs_meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let exif = read_exif_metadata_from_bytes(&abs_file, &bytes);
                let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
                    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
                        .map(|d| d.to_rfc3339())
                        .unwrap_or_default()
                });
                Some(CachedImageRecord {
                    file_name,
                    pending_file_name: None,
                    file_size: fsize,
                    modified_at: mtime,
                    rating: exif.rating,
                    committed_rating: exif.rating,
                    pending_rating: None,
                    pending_delete: false,
                    width: 0,
                    height: 0,
                    date_taken,
                    exif,
                    cache_max_edge: cfg.view_max_edge,
                    updated_at: 0,
                    has_thumb: false,
                    has_view: false,
                })
            });
            return Ok(PhotoPayload {
                data_url: format!("data:{mime};base64,{}", BASE64.encode(&bytes)),
                meta,
            });
        }

        Err("Thumbnail not ready yet".into())
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn rate_photo(
    folder: String,
    file_name: String,
    rating: u8,
) -> Result<RateResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, _abs_file, rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        let label = if rel.is_empty() { "/" } else { &rel };
        let clamped = rating.min(5);
        let (prev_rating, _, rec) = stage_rate_photo(
            &abs_dir,
            label,
            &file_name,
            clamped,
            cfg.view_max_edge,
            cfg.thumb_quality,
        )?;

        let ts = now_ms();
        let undo_action = push_undo_action(UndoAction {
            id: format!("{ts}-r"),
            action_type: "rate".into(),
            folder: rel,
            file_name,
            previous_rating: prev_rating,
            new_rating: Some(clamped),
            previous_name: None,
            recycle_id: None,
            timestamp: ts,
        });

        Ok(RateResponse {
            exif: rec.exif,
            previous_rating: prev_rating,
            undo_action,
            staged: true,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

/// Parses `"all"` (or `""`) into `None` (match all ratings), or a comma-separated list
/// such as `"unrated,1,2"` into `Some(mask)` where `mask[r]` enables rating `r` (0..=5).
pub(crate) fn parse_rating_filter(raw: &str) -> Option<[bool; 6]> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "all" {
        return None;
    }
    let mut mask = [false; 6];
    let mut any = false;
    for token in trimmed.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if token == "all" {
            return None;
        } else if token == "unrated" || token == "0" {
            mask[0] = true;
            any = true;
        } else if let Ok(n) = token.parse::<usize>() {
            if (1..=5).contains(&n) {
                mask[n] = true;
                any = true;
            }
        }
    }
    if any {
        if mask.iter().all(|&b| b) {
            None
        } else {
            Some(mask)
        }
    } else {
        Some([false; 6])
    }
}

pub(crate) fn matches_rating_filter(rating: u8, mask: Option<[bool; 6]>) -> bool {
    match mask {
        None => true,
        Some(m) => {
            let idx = (rating as usize).min(5);
            m[idx]
        }
    }
}

fn bulk_rate_photos_inner(
    abs_dir: &Path,
    label: &str,
    rating_filter: &str,
    rating: u8,
    max_edge: u32,
    quality: u8,
) -> Result<BulkRateResponse, String> {
    let clamped = rating.min(5);
    let mask = parse_rating_filter(rating_filter);
    let updated_count = stage_bulk_rate(abs_dir, label, mask, clamped, max_edge, quality)?;
    Ok(BulkRateResponse {
        updated_count,
        failed_count: 0,
        rating: clamped,
    })
}

#[tauri::command]
pub async fn bulk_rate_photos(
    folder: String,
    rating_filter: String,
    rating: u8,
) -> Result<BulkRateResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, rel) = resolve_safe_folder(Path::new(&cfg.library_path), &folder)?;
        if !abs_dir.exists() || !abs_dir.is_dir() {
            return Err(format!("Folder not found: {folder}"));
        }
        let label = if rel.is_empty() { "/" } else { &rel };
        bulk_rate_photos_inner(
            &abs_dir,
            label,
            &rating_filter,
            rating,
            cfg.view_max_edge,
            cfg.thumb_quality,
        )
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn rename_photo(
    folder: String,
    file_name: String,
    new_file_name: String,
) -> Result<RenamePhotoResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, _abs_file, rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        let label = if rel.is_empty() { "/" } else { &rel };
        let (previous_name, record) = stage_rename_photo(
            &abs_dir,
            label,
            &file_name,
            &new_file_name,
            cfg.view_max_edge,
            cfg.thumb_quality,
        )?;

        let ts = now_ms();
        let undo_action = push_undo_action(UndoAction {
            id: format!("{ts}-n"),
            action_type: "rename".into(),
            folder: rel,
            file_name,
            previous_rating: record.rating,
            new_rating: None,
            previous_name: Some(previous_name.clone()),
            recycle_id: None,
            timestamp: ts,
        });

        Ok(RenamePhotoResponse {
            record,
            previous_name,
            undo_action,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_photo(folder: String, file_name: String) -> Result<DeleteResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let (abs_dir, _abs_file, rel) = resolve_safe_file(lib_root, &folder, &file_name)?;
        let label = if rel.is_empty() { "/" } else { &rel };
        let (eff_rating, file_size) = stage_delete_photo(
            &abs_dir,
            label,
            &file_name,
            true,
            cfg.view_max_edge,
            cfg.thumb_quality,
        )?;

        let ts = now_ms();
        let entry = RecycleBinEntry {
            recycle_id: String::new(),
            stored_file_name: String::new(),
            original_folder: rel.clone(),
            original_file_name: file_name.clone(),
            previous_rating: eff_rating,
            deleted_at: ts,
            file_size,
        };

        let undo_action = push_undo_action(UndoAction {
            id: format!("{ts}-d"),
            action_type: "delete".into(),
            folder: rel,
            file_name,
            previous_rating: eff_rating,
            new_rating: None,
            previous_name: None,
            recycle_id: None,
            timestamp: ts,
        });

        Ok(DeleteResponse {
            entry,
            undo_action,
            staged: true,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

fn apply_pending_changes_inner(
    lib_root: &Path,
    abs_dir: &Path,
    rel: &str,
) -> Result<ApplyChangesResponse, String> {
    let ops = snapshot_pending_ops(abs_dir);
    let mut ratings_applied = 0usize;
    let mut renames_applied = 0usize;
    let mut deletes_applied = 0usize;
    let mut failed_count = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut committed_delete_names: HashSet<String> = HashSet::new();
    let mut committed_rate_names: HashSet<String> = HashSet::new();
    let mut committed_rename_names: HashSet<String> = HashSet::new();

    // 1. Apply staged deletes (move into .recycle_bin, writing manifest.json once at the end)
    let delete_ops: Vec<_> = ops.iter().filter(|op| op.pending_delete).collect();
    let total_rate_ops = ops
        .iter()
        .filter(|op| !op.pending_delete && op.pending_rating.is_some())
        .count();
    let total_rename_ops = ops
        .iter()
        .filter(|op| !op.pending_delete && op.pending_file_name.is_some())
        .count();
    // +1 step for atomic cache write at the end
    let total_steps = delete_ops.len() + total_rate_ops + total_rename_ops + 1;
    let started_at_ms = now_ms();
    let mut done_steps = 0usize;
    let initial_phase = if !delete_ops.is_empty() {
        "deleting"
    } else if total_rate_ops > 0 {
        "rating"
    } else if total_rename_ops > 0 {
        "renaming"
    } else {
        "saving"
    };
    set_apply_progress(0, total_steps, initial_phase, started_at_ms, true);

    if !delete_ops.is_empty() {
        let bin = match ensure_recycle_bin(lib_root) {
            Ok(b) => b,
            Err(e) => {
                set_apply_progress(total_steps, total_steps, "done", started_at_ms, false);
                return Err(e);
            }
        };
        let mut manifest = load_manifest(lib_root);
        let mut manifest_dirty = false;
        let base_ts = now_ms();

        for (seq, op) in delete_ops.into_iter().enumerate() {
            let src = abs_dir.join(&op.original_file_name);
            if !src.exists() {
                commit_applied_delete(abs_dir, &op.original_file_name);
                committed_delete_names.insert(op.original_file_name.clone());
                done_steps += 1;
                set_apply_progress(done_steps, total_steps, "deleting", started_at_ms, true);
                continue;
            }
            let file_size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            let before = read_exif_metadata(&src);
            let recycle_id = format!("{}_{}_{}", base_ts, std::process::id(), seq);
            let stored_file_name = format!("{recycle_id}__{}", op.original_file_name);
            let dest = bin.join(&stored_file_name);
            let move_res = fs::rename(&src, &dest).or_else(|_| {
                fs::copy(&src, &dest)
                    .map_err(|e| format!("Copy to recycle bin failed: {e}"))?;
                fs::remove_file(&src).map_err(|e| format!("Remove original failed: {e}"))
            });
            match move_res {
                Ok(()) => {
                    manifest.insert(
                        0,
                        RecycleBinEntry {
                            recycle_id,
                            stored_file_name,
                            original_folder: rel.to_string(),
                            original_file_name: op.original_file_name.clone(),
                            previous_rating: before.rating,
                            deleted_at: base_ts,
                            file_size,
                        },
                    );
                    manifest_dirty = true;
                    commit_applied_delete(abs_dir, &op.original_file_name);
                    committed_delete_names.insert(op.original_file_name.clone());
                    deletes_applied += 1;
                }
                Err(e) => {
                    failed_count += 1;
                    errors.push(format!("Delete {} failed: {e}", op.original_file_name));
                }
            }
            done_steps += 1;
            set_apply_progress(done_steps, total_steps, "deleting", started_at_ms, true);
        }
        if manifest_dirty {
            if let Err(e) = save_manifest(lib_root, &manifest) {
                set_apply_progress(total_steps, total_steps, "done", started_at_ms, false);
                return Err(e);
            }
        }
    }

    // 2. Apply staged EXIF/XMP ratings on non-deleted photos before renaming their filenames
    for op in &ops {
        if op.pending_delete {
            continue;
        }
        let Some(target_rating) = op.pending_rating else {
            continue;
        };
        let src = abs_dir.join(&op.original_file_name);
        if !src.exists() {
            failed_count += 1;
            errors.push(format!("Rate {} failed: file not found", op.original_file_name));
            continue;
        }
        match write_exif_rating(&src, target_rating.min(5)) {
            Ok(updated_exif) => {
                let (new_size, new_mtime) = fs::metadata(&src)
                    .map(|m| {
                        let mt = m
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        (m.len(), mt)
                    })
                    .unwrap_or((0, 0));
                commit_applied_rating(
                    abs_dir,
                    &op.original_file_name,
                    updated_exif,
                    new_size,
                    new_mtime,
                );
                committed_rate_names.insert(op.original_file_name.clone());
                ratings_applied += 1;
            }
            Err(e) => {
                failed_count += 1;
                errors.push(format!("Rate {} failed: {e}", op.original_file_name));
            }
        }
        done_steps += 1;
        set_apply_progress(done_steps, total_steps, "rating", started_at_ms, true);
    }

    // 3. Apply staged renames via safe two-phase temp rename (handles swaps and Windows case-only renames)
    let rename_ops: Vec<(String, String)> = ops
        .iter()
        .filter(|op| !op.pending_delete)
        .filter_map(|op| {
            op.pending_file_name
                .as_ref()
                .map(|target| (op.original_file_name.clone(), target.clone()))
        })
        .collect();

    if !rename_ops.is_empty() {
        let batch_sources_lower: HashSet<String> = rename_ops
            .iter()
            .map(|(old_name, _)| old_name.to_ascii_lowercase())
            .collect();
        let disk_lower_set: HashSet<String> = list_image_files_on_disk(abs_dir)
            .into_iter()
            .map(|n| n.to_ascii_lowercase())
            .collect();

        let mut valid_renames: Vec<(String, String, PathBuf)> = Vec::new();
        let ts = now_ms();
        for (idx, (old_name, new_name)) in rename_ops.into_iter().enumerate() {
            if resolve_safe_file(lib_root, rel, &new_name).is_err()
                || !crate::cache::is_supported_image_name(&new_name)
            {
                failed_count += 1;
                errors.push(format!("Rename {old_name} -> {new_name} failed: invalid name"));
                continue;
            }
            let new_lower = new_name.to_ascii_lowercase();
            let old_lower = old_name.to_ascii_lowercase();
            if new_lower != old_lower
                && disk_lower_set.contains(&new_lower)
                && !batch_sources_lower.contains(&new_lower)
            {
                failed_count += 1;
                errors.push(format!(
                    "Rename {old_name} -> {new_name} failed: target already exists"
                ));
                continue;
            }
            let src = abs_dir.join(&old_name);
            if !src.exists() {
                failed_count += 1;
                errors.push(format!("Rename {old_name} failed: file not found"));
                continue;
            }
            let tmp_path = abs_dir.join(format!(".__pd_tmp_{ts}_{idx}_{new_name}"));
            valid_renames.push((old_name, new_name, tmp_path));
        }

        // Phase 1: move sources to unique temporary names
        let mut staged_tmp: Vec<(String, String, PathBuf)> = Vec::new();
        for (old_name, new_name, tmp_path) in valid_renames {
            let src = abs_dir.join(&old_name);
            match fs::rename(&src, &tmp_path) {
                Ok(()) => staged_tmp.push((old_name, new_name, tmp_path)),
                Err(e) => {
                    failed_count += 1;
                    errors.push(format!("Rename {old_name} -> {new_name} failed: {e}"));
                }
            }
        }

        // Phase 2: move temporary names to final destinations
        let mut applied_pairs: Vec<(String, String)> = Vec::with_capacity(staged_tmp.len());
        for (old_name, new_name, tmp_path) in staged_tmp {
            let dest = abs_dir.join(&new_name);
            match fs::rename(&tmp_path, &dest) {
                Ok(()) => {
                    committed_rename_names.insert(old_name.clone());
                    applied_pairs.push((old_name, new_name));
                    renames_applied += 1;
                }
                Err(e) => {
                    // Best-effort rollback to original name
                    let _ = fs::rename(&tmp_path, abs_dir.join(&old_name));
                    failed_count += 1;
                    errors.push(format!("Rename {old_name} -> {new_name} failed: {e}"));
                }
            }
            done_steps += 1;
            set_apply_progress(done_steps, total_steps, "renaming", started_at_ms, true);
        }
        commit_applied_renames_batch(abs_dir, &applied_pairs);
    }

    // 4. Write the updated binary cache file atomically
    set_apply_progress(done_steps, total_steps, "saving", started_at_ms, true);
    if let Err(e) = flush_active_folder_force(abs_dir) {
        failed_count += 1;
        errors.push(format!("Cache flush warning: {e}"));
    }
    set_apply_progress(total_steps, total_steps, "done", started_at_ms, false);

    // 5. Remove committed staged undo actions for this folder
    if !committed_delete_names.is_empty()
        || !committed_rate_names.is_empty()
        || !committed_rename_names.is_empty()
    {
        let remaining: Vec<UndoAction> = load_undo_stack()
            .into_iter()
            .filter(|a| {
                if a.folder != rel {
                    return true;
                }
                match a.action_type.as_str() {
                    "delete" if a.recycle_id.is_none() => {
                        !committed_delete_names.contains(&a.file_name)
                    }
                    "rate" => !committed_rate_names.contains(&a.file_name),
                    "rename" => !committed_rename_names.contains(&a.file_name),
                    _ => true,
                }
            })
            .collect();
        save_undo_stack(&remaining);
    }

    Ok(ApplyChangesResponse {
        ratings_applied,
        renames_applied,
        deletes_applied,
        failed_count,
        errors,
    })
}

#[tauri::command]
pub async fn apply_pending_changes(folder: String) -> Result<ApplyChangesResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let (abs_dir, rel) = resolve_safe_folder(lib_root, &folder)?;
        if !abs_dir.exists() || !abs_dir.is_dir() {
            return Err(format!("Folder not found: {folder}"));
        }
        apply_pending_changes_inner(lib_root, &abs_dir, &rel)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

fn restore_inner(recycle_id: &str) -> Result<RestoreResponse, String> {
    let cfg = load_config_inner();
    let lib_root = Path::new(&cfg.library_path);
    let bin = ensure_recycle_bin(lib_root)?;
    let mut manifest = load_manifest(lib_root);
    let Some(idx) = manifest.iter().position(|e| e.recycle_id == recycle_id) else {
        return Err("Recycle bin entry not found".into());
    };
    let entry = manifest.remove(idx);
    let src = bin.join(&entry.stored_file_name);
    if !src.exists() {
        let _ = save_manifest(lib_root, &manifest);
        return Err("Deleted file is missing from .recycle_bin".into());
    }

    let (target_dir, rel) = resolve_safe_folder(lib_root, &entry.original_folder)?;
    fs::create_dir_all(&target_dir).map_err(|e| format!("Failed creating target folder: {e}"))?;

    let mut restored_name = entry.original_file_name.clone();
    let mut dest = target_dir.join(&restored_name);
    if dest.exists() {
        let p = Path::new(&restored_name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("photo");
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("jpg");
        restored_name = format!("{stem}_restored_{}.{ext}", now_ms() % 10000);
        dest = target_dir.join(&restored_name);
    }

    fs::rename(&src, &dest).or_else(|_| {
        fs::copy(&src, &dest).map_err(|e| format!("Restore copy failed: {e}"))?;
        fs::remove_file(&src).map_err(|e| format!("Recycle cleanup failed: {e}"))
    })?;
    save_manifest(lib_root, &manifest)?;

    // Lazily let the restored file cache when displayed instead of stalling
    Ok(RestoreResponse {
        folder: rel,
        file_name: restored_name,
    })
}

#[tauri::command]
pub async fn undo_last_action() -> Result<UndoResponse, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut stack = load_undo_stack();
        let Some(action) = stack.pop() else {
            return Ok(UndoResponse {
                empty: true,
                action: None,
                folder: None,
                file_name: None,
                restored_rating: None,
                remaining_undo: Some(0),
            });
        };
        save_undo_stack(&stack);
        let cfg = load_config_inner();

        if action.action_type == "rate" {
            let (abs_dir, _abs_file, rel) =
                resolve_safe_file(Path::new(&cfg.library_path), &action.folder, &action.file_name)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            revert_staged_rating(
                &abs_dir,
                label,
                &action.file_name,
                action.previous_rating,
                cfg.view_max_edge,
                cfg.thumb_quality,
            )?;
            Ok(UndoResponse {
                empty: false,
                folder: Some(rel),
                file_name: Some(action.file_name.clone()),
                restored_rating: Some(action.previous_rating),
                remaining_undo: Some(stack.len()),
                action: Some(action),
            })
        } else if action.action_type == "rename" {
            let (abs_dir, _abs_file, rel) =
                resolve_safe_file(Path::new(&cfg.library_path), &action.folder, &action.file_name)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            if let Some(ref prev_name) = action.previous_name {
                let _ = stage_rename_photo(
                    &abs_dir,
                    label,
                    &action.file_name,
                    prev_name,
                    cfg.view_max_edge,
                    cfg.thumb_quality,
                )?;
            }
            Ok(UndoResponse {
                empty: false,
                folder: Some(rel),
                file_name: Some(action.file_name.clone()),
                restored_rating: None,
                remaining_undo: Some(stack.len()),
                action: Some(action),
            })
        } else if let Some(ref rid) = action.recycle_id {
            let restored = restore_inner(rid)?;
            Ok(UndoResponse {
                empty: false,
                folder: Some(restored.folder),
                file_name: Some(restored.file_name),
                restored_rating: Some(action.previous_rating),
                remaining_undo: Some(stack.len()),
                action: Some(action),
            })
        } else {
            // Staged in-memory delete — unstage instantly without touching .recycle_bin!
            let (abs_dir, _abs_file, rel) =
                resolve_safe_file(Path::new(&cfg.library_path), &action.folder, &action.file_name)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            let _ = stage_delete_photo(
                &abs_dir,
                label,
                &action.file_name,
                false,
                cfg.view_max_edge,
                cfg.thumb_quality,
            )?;
            Ok(UndoResponse {
                empty: false,
                folder: Some(rel),
                file_name: Some(action.file_name.clone()),
                restored_rating: Some(action.previous_rating),
                remaining_undo: Some(stack.len()),
                action: Some(action),
            })
        }
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn get_undo_history() -> Result<UndoHistoryResponse, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let stack = load_undo_stack();
        Ok(UndoHistoryResponse {
            count: stack.len(),
            top: stack.last().cloned(),
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn list_recycle_bin() -> Result<Vec<RecycleBinEntry>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let bin = ensure_recycle_bin(lib_root)?;
        let items = load_manifest(lib_root)
            .into_iter()
            .filter(|e| bin.join(&e.stored_file_name).exists())
            .collect();
        Ok(items)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn get_recycle_bin_data_url(recycle_id: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let bin = ensure_recycle_bin(lib_root)?;
        let entry = load_manifest(lib_root)
            .into_iter()
            .find(|e| e.recycle_id == recycle_id)
            .ok_or_else(|| "Recycle bin entry not found".to_string())?;
        let full = bin.join(&entry.stored_file_name);
        let orientation = read_exif_metadata(&full).orientation;
        let raw_img = image::open(&full).map_err(|e| format!("Failed opening image: {e}"))?;
        let img = apply_exif_orientation(raw_img, orientation);
        let bytes = encode_resized_jpeg(&img, 360, 78)?;
        Ok(format!("data:image/jpeg;base64,{}", BASE64.encode(&bytes)))
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn restore_from_recycle_bin(recycle_id: String) -> Result<RestoreResponse, String> {
    tauri::async_runtime::spawn_blocking(move || restore_inner(&recycle_id))
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_recycle_bin_permanently(recycle_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let bin = ensure_recycle_bin(lib_root)?;
        let mut manifest = load_manifest(lib_root);
        if let Some(idx) = manifest.iter().position(|e| e.recycle_id == recycle_id) {
            let entry = manifest.remove(idx);
            let full = bin.join(&entry.stored_file_name);
            if full.exists() {
                let _ = fs::remove_file(full);
            }
            save_manifest(lib_root, &manifest)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn empty_recycle_bin() -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let bin = ensure_recycle_bin(lib_root)?;
        let manifest = load_manifest(lib_root);
        let mut deleted = 0usize;
        for entry in &manifest {
            let full = bin.join(&entry.stored_file_name);
            if full.exists() && fs::remove_file(full).is_ok() {
                deleted += 1;
            }
        }
        save_manifest(lib_root, &[])?;
        let remaining: Vec<UndoAction> = load_undo_stack()
            .into_iter()
            .filter(|a| a.action_type != "delete")
            .collect();
        save_undo_stack(&remaining);
        Ok(deleted)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

fn collect_cache_stats(dir: &Path, rel: &str, max_edge: u32, out: &mut Vec<DirectoryCacheStats>) {
    let photos = list_image_files_on_disk(dir);
    let has_db = dir.join(CACHE_DB_FILENAME).exists();
    if !photos.is_empty() || has_db {
        let label = if rel.is_empty() { "/" } else { rel };
        out.push(get_directory_cache_stats(dir, label, max_edge));
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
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
            collect_cache_stats(&p, &child_rel, max_edge, out);
        }
    }
}

#[tauri::command]
pub async fn get_cache_stats(folder: Option<String>) -> Result<Vec<DirectoryCacheStats>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        if let Some(f) = folder {
            let (abs, rel) = resolve_safe_folder(lib_root, &f)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            return Ok(vec![get_directory_cache_stats(&abs, label, cfg.view_max_edge)]);
        }
        let mut out = Vec::new();
        collect_cache_stats(lib_root, "", cfg.view_max_edge, &mut out);
        Ok(out)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

fn rebuild_all_recursive(
    dir: &Path,
    max_edge: u32,
    quality: u8,
    folders_rebuilt: &mut usize,
    photos_rebuilt: &mut usize,
) {
    let photos = list_image_files_on_disk(dir);
    if !photos.is_empty() || dir.join(CACHE_DB_FILENAME).exists() {
        if let Ok((_total, _bytes, rebuilt)) =
            build_folder_cache_atomic(dir, max_edge, quality, true, || false)
        {
            drop_active_folder_if_matches(dir);
            *folders_rebuilt += 1;
            *photos_rebuilt += rebuilt;
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if should_skip_dir_name(name) {
                continue;
            }
            rebuild_all_recursive(&p, max_edge, quality, folders_rebuilt, photos_rebuilt);
        }
    }
}

#[tauri::command]
pub async fn rebuild_cache(folder: Option<String>) -> Result<RebuildResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        if let Some(f) = folder {
            let (abs, _rel) = resolve_safe_folder(lib_root, &f)?;
            let (_total, _bytes, count) =
                build_folder_cache_atomic(&abs, cfg.view_max_edge, cfg.thumb_quality, true, || false)?;
            drop_active_folder_if_matches(&abs);
            return Ok(RebuildResponse {
                folders_rebuilt: 1,
                photos_rebuilt: count,
            });
        }
        let mut folders_rebuilt = 0usize;
        let mut photos_rebuilt = 0usize;
        rebuild_all_recursive(
            lib_root,
            cfg.view_max_edge,
            cfg.thumb_quality,
            &mut folders_rebuilt,
            &mut photos_rebuilt,
        );
        Ok(RebuildResponse {
            folders_rebuilt,
            photos_rebuilt,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn get_repo_info() -> Result<Vec<RepoFileInfo>, String> {
    Ok(vec![
        RepoFileInfo {
            path: "LICENSE".into(),
            description: "GNU General Public License Version 2 (GPL-2.0-only)".into(),
            exists: true,
            preview: "SPDX-License-Identifier: GPL-2.0-only\nhttps://www.gnu.org/licenses/old-licenses/gpl-2.0.txt".into(),
        },
        RepoFileInfo {
            path: "src-tauri/src/commands.rs".into(),
            description: "Native Windows Rust backend (async spawn_blocking, in-memory binary photodigest.cache, staged edits + Apply Changes, lossless EXIF/XMP)".into(),
            exists: true,
            preview: "Running natively via Tauri 2 + Windows WebView2 (no Node.js required).".into(),
        },
    ])
}

fn reconcile_cache_after_rename(
    dir: &Path,
    rel: &str,
    recursive: bool,
    folders_reconciled: &mut usize,
    rows_pruned: &mut usize,
) {
    if dir.join(CACHE_DB_FILENAME).exists() {
        *folders_reconciled += 1;
        if let Ok(pruned) = prune_missing_cache_entries(dir) {
            *rows_pruned += pruned;
        }
    }
    if !recursive {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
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
            reconcile_cache_after_rename(
                &entry.path(),
                &child_rel,
                true,
                folders_reconciled,
                rows_pruned,
            );
        }
    }
}

#[tauri::command]
pub async fn run_python_bulk_rename(
    scope: String,
    folder: Option<String>,
) -> Result<RenameResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let script_str = cfg.python_rename_script_path.trim();
        if script_str.is_empty() {
            return Err("No Python bulk-rename script path configured yet. Set it in Settings or inside the Rename dialog.".into());
        }
        let script_path = Path::new(script_str);
        if !script_path.exists() || !script_path.is_file() {
            return Err(format!("Python script not found: {script_str}"));
        }
        let is_py = script_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("py"))
            .unwrap_or(false);
        if !is_py {
            return Err("Configured bulk-rename script must be a .py file.".into());
        }

        let lib_root = Path::new(&cfg.library_path);
        let is_library_scope = scope == "library";
        let (target_dir, rel) = if is_library_scope {
            (lib_root.to_path_buf(), String::new())
        } else {
            resolve_safe_folder(lib_root, folder.as_deref().unwrap_or(""))?
        };
        if !target_dir.exists() || !target_dir.is_dir() {
            return Err(format!("Target directory not found: {}", target_dir.display()));
        }

        let target_arg = target_dir.to_string_lossy().to_string();
        let output = match Command::new("python").arg(script_path).arg(&target_arg).output() {
            Ok(out) => out,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Command::new("py")
                .arg(script_path)
                .arg(&target_arg)
                .output()
                .map_err(|e| format!("Failed to launch Python (tried 'python' and 'py'): {e}"))?,
            Err(err) => return Err(format!("Failed to launch Python script: {err}")),
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(if detail.is_empty() {
                format!("Rename script exited with status {}", output.status)
            } else {
                detail
            });
        }

        let mut folders_reconciled = 0usize;
        let mut rows_pruned = 0usize;
        reconcile_cache_after_rename(
            &target_dir,
            &rel,
            is_library_scope,
            &mut folders_reconciled,
            &mut rows_pruned,
        );

        Ok(RenameResponse {
            scope: if is_library_scope { "library".into() } else { "folder".into() },
            target_path: target_arg,
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            folders_reconciled,
            rows_pruned,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn start_background_scan() -> Result<crate::scanner::BackgroundScanStatus, String> {
    let cfg = load_config_inner();
    let scan_cfg = crate::scanner::ScanConfig {
        library_path: PathBuf::from(&cfg.library_path),
        max_edge: cfg.view_max_edge,
        quality: cfg.thumb_quality,
    };
    Ok(crate::scanner::start_background_scan(scan_cfg))
}

#[tauri::command]
pub async fn pause_background_scan() -> Result<crate::scanner::BackgroundScanStatus, String> {
    Ok(crate::scanner::pause_background_scan())
}

#[tauri::command]
pub async fn set_background_scan_focus(
    folder: String,
    file_name: Option<String>,
) -> Result<(), String> {
    crate::scanner::set_background_scan_focus(folder, file_name);
    Ok(())
}

#[tauri::command]
pub async fn get_background_scan_status() -> Result<crate::scanner::BackgroundScanStatus, String> {
    Ok(crate::scanner::get_background_scan_status())
}

#[tauri::command]
pub async fn get_perf_log_info() -> Result<crate::perf_log::PerfLogInfo, String> {
    let _ = load_config_inner();
    Ok(crate::perf_log::get_info())
}

#[tauri::command]
pub async fn clear_perf_log() -> Result<(), String> {
    let _ = load_config_inner();
    crate::perf_log::clear_log()
}

#[tauri::command]
pub async fn log_perf_event(event: String, details: String) -> Result<(), String> {
    crate::perf_log::log_event(&event, &details);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sample_jpeg(path: &Path, w: u32, h: u32) {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([10, 90, 180]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        fs::write(path, cursor.into_inner()).expect("write jpeg");
    }

    #[test]
    fn query_parsing_and_percent_decoding() {
        assert_eq!(percent_decode("hello+world%20%26%23"), "hello world &#");
        assert_eq!(percent_decode("2026%2FTrip%20Photos"), "2026/Trip Photos");
        assert_eq!(percent_decode("bad%ZZvalue"), "bad%ZZvalue");

        let params = parse_query_params("folder=2026%2FMarch+Trip&file=IMG_001.JPG&variant=view&flag");
        assert_eq!(params.get("folder").map(String::as_str), Some("2026/March Trip"));
        assert_eq!(params.get("file").map(String::as_str), Some("IMG_001.JPG"));
        assert_eq!(params.get("variant").map(String::as_str), Some("view"));
        assert_eq!(params.get("flag").map(String::as_str), Some(""));
    }

    #[test]
    fn safe_path_resolution_blocks_traversal() {
        let root = Path::new("C:/Photos");
        let (dir, rel) = resolve_safe_folder(root, r"\2026\March\").expect("valid folder");
        assert_eq!(rel, "2026/March");
        assert!(dir.ends_with("March"));

        assert!(resolve_safe_folder(root, "../secret").is_err());
        assert!(resolve_safe_folder(root, "2026/../../etc").is_err());

        assert!(resolve_safe_file(root, "2026", "ok.jpg").is_ok());
        assert!(resolve_safe_file(root, "2026", "../escape.jpg").is_err());
        assert!(resolve_safe_file(root, "2026", "sub/file.jpg").is_err());
        assert!(resolve_safe_file(root, "2026", "").is_err());
        assert!(resolve_safe_file(root, "2026", "..").is_err());
    }

    #[test]
    fn skip_system_and_hidden_dirs() {
        assert!(should_skip_dir_name(".recycle_bin"));
        assert!(should_skip_dir_name(".git"));
        assert!(should_skip_dir_name("$RECYCLE.BIN"));
        assert!(should_skip_dir_name("System Volume Information"));
        assert!(!should_skip_dir_name("2026-Vacation"));
    }

    #[test]
    fn mime_detection_and_sorting() {
        assert_eq!(image_mime_for_path(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(image_mime_for_path(Path::new("b.png")), "image/png");
        assert_eq!(image_mime_for_path(Path::new("c.webp")), "image/webp");

        let mut nodes = vec![
            DirectoryNode {
                name: "Bravo".into(),
                path: "Bravo".into(),
                photo_count: 1,
                total_photo_count: 1,
                modified_at: 200,
                has_cache_db: false,
                has_children: false,
                children: Vec::new(),
            },
            DirectoryNode {
                name: "alpha".into(),
                path: "alpha".into(),
                photo_count: 1,
                total_photo_count: 1,
                modified_at: 100,
                has_cache_db: false,
                has_children: false,
                children: Vec::new(),
            },
        ];

        sort_nodes(&mut nodes, "name-asc");
        assert_eq!(nodes[0].name, "alpha");
        sort_nodes(&mut nodes, "name-desc");
        assert_eq!(nodes[0].name, "Bravo");
        sort_nodes(&mut nodes, "date-desc");
        assert_eq!(nodes[0].modified_at, 200);
        sort_nodes(&mut nodes, "date-asc");
        assert_eq!(nodes[0].modified_at, 100);
    }

    #[test]
    fn pdimg_handler_serves_cached_binary_and_rejects_bad_requests() {
        let _lock = crate::cache::test_active_folder_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("Trip");
        fs::create_dir_all(&sub).expect("mkdir Trip");

        let file_path = sub.join("pic.jpg");
        write_sample_jpeg(&file_path, 320, 240);
        build_folder_cache_atomic(&sub, 1600, 85, false, || false).expect("build cache");

        let cfg = AppConfig {
            library_path: dir.path().to_string_lossy().to_string(),
            view_max_edge: 1600,
            thumb_quality: 85,
            dir_sort_order: "name-asc".into(),
            python_rename_script_path: String::new(),
            perf_log_enabled: false,
        };

        // 1. Before active folder is opened in memory, view falls back to single-slice disk cache read
        drop_active_folder_if_matches(&sub);
        let disk_view =
            handle_pdimg_request_with_config(&cfg, "/photo", "folder=Trip&file=pic.jpg&variant=view");
        assert_eq!(disk_view.status(), StatusCode::OK);
        assert!(disk_view.body().starts_with(&[0xff, 0xd8]));

        // 2. When opened into memory, both small & view are served straight from RAM
        open_folder_into_memory(&sub, "Trip", 1600, 85, true).expect("open in memory");
        let mem_small =
            handle_pdimg_request_with_config(&cfg, "/photo", "folder=Trip&file=pic.jpg&variant=small");
        assert_eq!(mem_small.status(), StatusCode::OK);
        assert_eq!(
            mem_small.headers().get("Content-Type").and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(
            mem_small.headers().get("Cache-Control").and_then(|v| v.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        assert!(mem_small.body().starts_with(&[0xff, 0xd8]));

        let bad_resp = handle_pdimg_request_with_config(&cfg, "/photo", "folder=..&file=pic.jpg");
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let missing_resp = handle_pdimg_request_with_config(&cfg, "/unknown", "");
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);

        drop_active_folder_if_matches(&sub);
    }

    #[test]
    fn summarize_child_folder_counts_images_db_and_subdirs_single_pass() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        fs::write(root.join("a.jpg"), b"x").expect("write a.jpg");
        fs::write(root.join("b.PNG"), b"x").expect("write b.PNG");
        fs::write(root.join("notes.txt"), b"x").expect("write notes.txt");
        fs::write(root.join(".hidden.jpg"), b"x").expect("write .hidden.jpg");
        fs::write(root.join(CACHE_DB_FILENAME), b"db").expect("write db");
        fs::create_dir_all(root.join(".recycle_bin")).expect("mkdir .recycle_bin");

        let (count_no_sub, has_db, has_children_no_sub) = summarize_child_folder(root);
        assert_eq!(count_no_sub, 2);
        assert!(has_db);
        assert!(!has_children_no_sub);

        fs::create_dir_all(root.join("SubAlbum")).expect("mkdir SubAlbum");
        let (count_with_sub, has_db_2, has_children_with_sub) = summarize_child_folder(root);
        assert_eq!(count_with_sub, 2);
        assert!(has_db_2);
        assert!(has_children_with_sub);
    }

    #[test]
    fn rating_filter_supports_multi_select_and_all() {
        assert_eq!(parse_rating_filter(""), None);
        assert_eq!(parse_rating_filter("all"), None);
        assert_eq!(parse_rating_filter("unrated,1,2,3,4,5"), None);

        let m_12 = parse_rating_filter("1,2");
        assert!(!matches_rating_filter(0, m_12));
        assert!(matches_rating_filter(1, m_12));
        assert!(matches_rating_filter(2, m_12));
        assert!(!matches_rating_filter(3, m_12));

        let m_unrated_5 = parse_rating_filter("unrated, 5");
        assert!(matches_rating_filter(0, m_unrated_5));
        assert!(!matches_rating_filter(1, m_unrated_5));
        assert!(matches_rating_filter(5, m_unrated_5));

        let m_bad = parse_rating_filter("invalid");
        assert!(!matches_rating_filter(0, m_bad));
        assert!(!matches_rating_filter(5, m_bad));
    }

    #[test]
    fn bulk_rate_updates_only_matching_photos_and_prune_removes_renamed_rows() {
        let _lock = crate::cache::test_active_folder_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path();

        write_sample_jpeg(&folder.join("one.jpg"), 120, 80);
        write_sample_jpeg(&folder.join("two.jpg"), 120, 80);
        write_sample_jpeg(&folder.join("three.jpg"), 120, 80);
        write_exif_rating(&folder.join("two.jpg"), 1).expect("rate two");
        write_exif_rating(&folder.join("three.jpg"), 4).expect("rate three");

        build_folder_cache_atomic(folder, 1600, 80, false, || false).expect("build cache");
        open_folder_into_memory(folder, "Test", 1600, 80, true).expect("open cache");

        let res = bulk_rate_photos_inner(folder, "Test", "unrated,1", 2, 1600, 80).expect("bulk rate");
        assert_eq!(res.updated_count, 2);
        assert_eq!(res.failed_count, 0);
        assert_eq!(res.rating, 2);

        // Source files remain untouched until Apply Changes!
        assert_eq!(read_exif_metadata(&folder.join("one.jpg")).rating, 0);
        assert_eq!(read_exif_metadata(&folder.join("two.jpg")).rating, 1);
        assert_eq!(read_exif_metadata(&folder.join("three.jpg")).rating, 4);

        // In-memory store shows updated effective ratings immediately
        assert_eq!(lookup_meta_in_memory(folder, "one.jpg").unwrap().rating, 2);
        assert_eq!(lookup_meta_in_memory(folder, "two.jpg").unwrap().rating, 2);
        assert_eq!(lookup_meta_in_memory(folder, "three.jpg").unwrap().rating, 4);

        // Apply writes EXIF ratings to disk and clears pending flags
        let applied = apply_pending_changes_inner(folder, folder, "").expect("apply");
        assert_eq!(applied.ratings_applied, 2);
        assert_eq!(applied.failed_count, 0);
        assert_eq!(read_exif_metadata(&folder.join("one.jpg")).rating, 2);
        assert_eq!(read_exif_metadata(&folder.join("two.jpg")).rating, 2);
        assert_eq!(read_exif_metadata(&folder.join("three.jpg")).rating, 4);

        drop_active_folder_if_matches(folder);

        // Simulate an external rename removing "one.jpg" -> prune_missing_cache_entries cleans it up
        fs::rename(folder.join("one.jpg"), folder.join("one_renamed.jpg")).expect("rename");
        let pruned = prune_missing_cache_entries(folder).expect("prune");
        assert_eq!(pruned, 1);
    }

    #[test]
    fn stage_and_apply_pending_changes_end_to_end() {
        let _lock = crate::cache::test_active_folder_lock();
        let lib = tempfile::tempdir().expect("tempdir");
        let album = lib.path().join("Weekend");
        fs::create_dir_all(&album).expect("mkdir Weekend");

        write_sample_jpeg(&album.join("a.jpg"), 160, 120);
        write_sample_jpeg(&album.join("b.jpg"), 160, 120);
        write_sample_jpeg(&album.join("c.jpg"), 160, 120);

        build_folder_cache_atomic(&album, 1600, 80, false, || false).expect("build cache");
        open_folder_into_memory(&album, "Weekend", 1600, 80, true).expect("open cache");

        // Stage rate + rename + delete purely in memory
        stage_rate_photo(&album, "Weekend", "a.jpg", 5, 1600, 80).expect("stage rate");
        stage_rename_photo(&album, "Weekend", "a.jpg", "sunset_best.jpg", 1600, 80)
            .expect("stage rename");
        stage_delete_photo(&album, "Weekend", "b.jpg", true, 1600, 80).expect("stage delete");
        // Verify validation rejects traversal and unsupported extension
        assert!(stage_rename_photo(&album, "Weekend", "c.jpg", "../bad.jpg", 1600, 80).is_err());
        assert!(stage_rename_photo(&album, "Weekend", "c.jpg", "notes.txt", 1600, 80).is_err());

        // Disk files must still be completely untouched before Apply Changes
        assert!(album.join("a.jpg").exists());
        assert!(!album.join("sunset_best.jpg").exists());
        assert!(album.join("b.jpg").exists());
        assert_eq!(read_exif_metadata(&album.join("a.jpg")).rating, 0);

        let res = apply_pending_changes_inner(lib.path(), &album, "Weekend").expect("apply");
        assert_eq!(res.ratings_applied, 1);
        assert_eq!(res.renames_applied, 1);
        assert_eq!(res.deletes_applied, 1);
        assert_eq!(res.failed_count, 0);

        assert!(!album.join("a.jpg").exists());
        assert!(album.join("sunset_best.jpg").exists());
        assert_eq!(read_exif_metadata(&album.join("sunset_best.jpg")).rating, 5);
        assert!(!album.join("b.jpg").exists());
        assert_eq!(load_manifest(lib.path()).len(), 1);
        assert!(snapshot_pending_ops(&album).is_empty());

        // Cache file exists and reloads cleanly with renamed file & committed rating
        drop_active_folder_if_matches(&album);
        let reloaded = open_folder_into_memory(&album, "Weekend", 1600, 80, true).expect("reload");
        assert_eq!(reloaded.total_in_folder, 2);
        let best = reloaded
            .records
            .iter()
            .find(|r| r.file_name == "sunset_best.jpg")
            .expect("renamed record in cache");
        assert_eq!(best.rating, 5);
        assert!(best.pending_rating.is_none());
        assert!(best.pending_file_name.is_none());

        drop_active_folder_if_matches(&album);
    }

    #[test]
    fn apply_swaps_and_case_only_rename_safely() {
        let _lock = crate::cache::test_active_folder_lock();
        let lib = tempfile::tempdir().expect("tempdir");
        let album = lib.path().join("Swap");
        fs::create_dir_all(&album).expect("mkdir Swap");

        write_sample_jpeg(&album.join("x.jpg"), 100, 100);
        write_sample_jpeg(&album.join("y.jpg"), 100, 100);
        write_sample_jpeg(&album.join("z.jpg"), 100, 100);
        write_exif_rating(&album.join("x.jpg"), 2).expect("rate x");
        write_exif_rating(&album.join("y.jpg"), 4).expect("rate y");
        write_exif_rating(&album.join("z.jpg"), 3).expect("rate z");

        build_folder_cache_atomic(&album, 1600, 80, false, || false).expect("build cache");
        open_folder_into_memory(&album, "Swap", 1600, 80, true).expect("open");

        // Swap x.jpg <-> y.jpg via effective-name staging and do a case-only rename on z.jpg
        stage_rename_photo(&album, "Swap", "x.jpg", "temp_x.jpg", 1600, 80).expect("x -> temp");
        stage_rename_photo(&album, "Swap", "y.jpg", "x.jpg", 1600, 80).expect("y -> x");
        stage_rename_photo(&album, "Swap", "x.jpg", "y.jpg", 1600, 80).expect("x -> y");
        stage_rename_photo(&album, "Swap", "z.jpg", "Z.JPG", 1600, 80).expect("z -> Z");

        let res = apply_pending_changes_inner(lib.path(), &album, "Swap").expect("apply");
        assert_eq!(res.renames_applied, 3);
        assert_eq!(res.failed_count, 0);
        assert_eq!(read_exif_metadata(&album.join("x.jpg")).rating, 4);
        assert_eq!(read_exif_metadata(&album.join("y.jpg")).rating, 2);
        assert_eq!(read_exif_metadata(&album.join("Z.JPG")).rating, 3);
        assert_eq!(lookup_meta_in_memory(&album, "x.jpg").unwrap().rating, 4);
        assert_eq!(lookup_meta_in_memory(&album, "y.jpg").unwrap().rating, 2);
        assert_eq!(lookup_meta_in_memory(&album, "Z.JPG").unwrap().rating, 3);

        let prog = get_apply_progress();
        assert!(!prog.active);
        assert_eq!(prog.phase, "done");
        assert_eq!(prog.done, prog.total);
        assert!(prog.total >= 1);
        assert_eq!(prog.eta_seconds, Some(0.0));

        drop_active_folder_if_matches(&album);
    }

    #[test]
    fn read_direct_children_parallel_collects_and_sorts_all_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["zeta", "alpha", "middle", "beta", "gamma", "delta", "epsilon", "eta"] {
            let sub = dir.path().join(name);
            fs::create_dir(&sub).expect("mkdir");
            fs::write(sub.join("photo.jpg"), b"fake").expect("write photo");
        }
        // Hidden/recycle dirs should still be skipped
        fs::create_dir(dir.path().join(RECYCLE_BIN_DIR)).expect("mkdir bin");

        let asc = read_direct_children(dir.path(), "2026", "name-asc");
        let names: Vec<&str> = asc.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["alpha", "beta", "delta", "epsilon", "eta", "gamma", "middle", "zeta"]
        );
        assert!(asc.iter().all(|n| n.photo_count == 1 && n.path.starts_with("2026/")));

        let desc = read_direct_children(dir.path(), "", "name-desc");
        assert_eq!(desc.first().map(|n| n.name.as_str()), Some("zeta"));
        assert_eq!(desc.last().map(|n| n.name.as_str()), Some("alpha"));
    }
}
