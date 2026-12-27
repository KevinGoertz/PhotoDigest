// SPDX-License-Identifier: GPL-2.0-only
// Native Tauri 2 command backend for PhotoDigest on Windows.
// Every filesystem / SQLite / image command is `async` and executed via
// `tauri::async_runtime::spawn_blocking` so the WebView2 UI thread NEVER freezes,
// even when pointed at massive multi-terabyte photo archives.

use crate::cache::{
    apply_exif_orientation, encode_and_store_from_bytes, encode_resized_jpeg, file_mtime_ms,
    get_cached_thumbnail_and_meta, get_directory_cache_stats, list_folder_fast,
    list_image_files_on_disk, lookup_cached_blob_fast, lookup_cached_thumbnail_and_meta,
    prune_missing_cache_entries, record_foreground_activity, remove_cache_entry,
    sync_directory_cache, try_claim_cache_job, try_claim_encode_slot, update_cache_rating,
    CachedImageRecord, DirectoryCacheStats, CACHE_DB_FILENAME,
};
use crate::exif::{read_exif_metadata, read_exif_metadata_from_bytes, write_exif_rating, ExifMetadata};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
    pub recycle_id: Option<String>,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateResponse {
    pub exif: ExifMetadata,
    pub previous_rating: u8,
    pub undo_action: UndoAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResponse {
    pub entry: RecycleBinEntry,
    pub undo_action: UndoAction,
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

/// Single-pass child folder summary: counts supported images, checks for `image_cache.db`,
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

/// Fast non-decoding folder listing: never decodes pixel data upfront!
/// Thumbnails/previews are generated lazily on demand as each photo is displayed.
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
        let (records, db_size_bytes) = list_folder_fast(&abs_dir, label, cfg.view_max_edge)?;
        let total_in_folder = records.len();

        let mask = parse_rating_filter(&rating);
        let photos: Vec<CachedImageRecord> = records
            .into_iter()
            .filter(|r| matches_rating_filter(r.rating, mask))
            .collect();

        Ok(FolderPhotosResponse {
            folder: rel,
            photos,
            total_in_folder,
            db_size_bytes,
            rebuilt_count: 0,
            cache_max_edge: cfg.view_max_edge,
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
        let (abs_dir, abs_file, rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }

        if variant == "original" {
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let ext = abs_file
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("jpg")
                .to_ascii_lowercase();
            let mime = match ext.as_str() {
                "png" => "image/png",
                "webp" => "image/webp",
                _ => "image/jpeg",
            };
            return Ok(format!("data:{mime};base64,{}", BASE64.encode(&bytes)));
        }

        let label = if rel.is_empty() { "/" } else { &rel };
        let v = if variant == "small" { "small" } else { "view" };
        let (blob, _) = get_cached_thumbnail_and_meta(
            &abs_dir,
            label,
            &file_name,
            v,
            cfg.view_max_edge,
            cfg.thumb_quality,
        )?;
        Ok(format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)))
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
/// Hot cached path: cached AppConfig -> pooled read-only SQLite connection ->
/// `prepare_cached` BLOB-only query -> raw JPEG bytes straight into WebView2.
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
        let expected_size = params.get("s").and_then(|s| s.parse::<u64>().ok());
        let expected_mtime = params.get("m").and_then(|m| m.parse::<i64>().ok());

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

        // 2. FAST PATH: serve cached BLOB directly from pooled read-only SQLite connection
        //    with ZERO base64 encoding, ZERO JSON serialization, and ZERO per-file SMB stat()!
        let t_req = Instant::now();
        let norm_variant = if variant == "small" { "small" } else { "view" };
        let t_lookup = Instant::now();
        if let Some(blob) = lookup_cached_blob_fast(
            &abs_dir,
            file_name,
            norm_variant,
            cfg.view_max_edge,
            expected_size,
            expected_mtime,
        ) {
            let lookup_ms = t_lookup.elapsed().as_millis();
            let blob_len = blob.len();
            crate::perf_log::log_lazy("pdimg.photo", || {
                format!(
                    "variant={} status=hit folder={:?} file={:?} lookup_ms={} total_ms={} bytes={}",
                    norm_variant,
                    rel,
                    file_name,
                    lookup_ms,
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
        let lookup_ms = t_lookup.elapsed().as_millis();

        let label = if rel.is_empty() { "/" } else { &rel };

        // 3. Cache miss for Viewer (`view`): return raw image bytes immediately and transcode
        //    small+view previews to `image_cache.db` in the background from the same bytes.
        if norm_variant == "view" {
            let t_read = Instant::now();
            let fs_meta = match fs::metadata(&abs_file) {
                Ok(m) => m,
                Err(e) => {
                    return text_error_response(StatusCode::NOT_FOUND, &format!("File not found: {e}"))
                }
            };
            let fsize = fs_meta.len();
            let mtime = fs_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let bytes = match fs::read(&abs_file) {
                Ok(b) => b,
                Err(e) => {
                    return text_error_response(StatusCode::NOT_FOUND, &format!("Read failed: {e}"))
                }
            };
            let read_ms = t_read.elapsed().as_millis();
            let raw_len = bytes.len();
            let mime = image_mime_for_path(&abs_file);
            let resp_bytes = bytes.clone();

            let mut encode_queued = false;
            if let (Some(guard), Some(encode_slot)) =
                (try_claim_cache_job(&abs_file), try_claim_encode_slot())
            {
                encode_queued = true;
                let bg_dir = abs_dir;
                let bg_label = label.to_string();
                let bg_file = file_name.clone();
                let bg_path = abs_file;
                let bg_max_edge = cfg.view_max_edge;
                let bg_quality = cfg.thumb_quality;
                tauri::async_runtime::spawn_blocking(move || {
                    let _guard = guard;
                    let _slot = encode_slot;
                    let t_enc = Instant::now();
                    let exif = read_exif_metadata_from_bytes(&bg_path, &bytes);
                    let res = encode_and_store_from_bytes(
                        &bg_dir,
                        &bg_label,
                        &bg_file,
                        &bytes,
                        fsize,
                        mtime,
                        exif,
                        bg_max_edge,
                        bg_quality,
                    );
                    let (ok, err_msg) = match res {
                        Ok(_) => (true, String::new()),
                        Err(e) => (false, e),
                    };
                    crate::perf_log::log_lazy("pdimg.encode_bg", || {
                        format!(
                            "folder={:?} file={:?} ok={} ms={} err={:?}",
                            bg_label,
                            bg_file,
                            ok,
                            t_enc.elapsed().as_millis(),
                            err_msg
                        )
                    });
                });
            }

            crate::perf_log::log_lazy("pdimg.photo", || {
                format!(
                    "variant=view status=miss folder={:?} file={:?} lookup_ms={} read_ms={} total_ms={} bytes={} encode_queued={}",
                    rel,
                    file_name,
                    lookup_ms,
                    read_ms,
                    t_req.elapsed().as_millis(),
                    raw_len,
                    encode_queued
                )
            });

            return binary_response(
                StatusCode::OK,
                mime,
                "public, max-age=300",
                resp_bytes,
            );
        }

        // 4. Cache miss for Grid thumbnail (`small`): generate & store tiny 360px JPEG
        match get_cached_thumbnail_and_meta(
            &abs_dir,
            label,
            file_name,
            "small",
            cfg.view_max_edge,
            cfg.thumb_quality,
        ) {
            Ok((blob, _)) => binary_response(
                StatusCode::OK,
                "image/jpeg",
                "public, max-age=31536000, immutable",
                blob,
            ),
            Err(e) => text_error_response(StatusCode::NOT_FOUND, &e),
        }
    } else {
        text_error_response(StatusCode::NOT_FOUND, "Unknown pdimg route")
    }
}

/// Lightweight metadata-only command for uncached photos (streams only JPEG APP1 headers).
#[tauri::command]
pub async fn get_photo_meta(
    folder: String,
    file_name: String,
) -> Result<CachedImageRecord, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let (abs_dir, abs_file, _) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        let fs_meta = fs::metadata(&abs_file).map_err(|e| format!("Stat failed: {e}"))?;
        let fsize = fs_meta.len();
        let mtime = fs_meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        if let Some((_, rec)) = lookup_cached_thumbnail_and_meta(
            &abs_dir,
            &file_name,
            fsize,
            mtime,
            "view",
            cfg.view_max_edge,
        ) {
            return Ok(rec);
        }

        let exif = read_exif_metadata(&abs_file);
        let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
                .map(|d| d.to_rfc3339())
                .unwrap_or_default()
        });
        Ok(CachedImageRecord {
            file_name,
            file_size: fsize,
            modified_at: mtime,
            rating: exif.rating,
            width: 0,
            height: 0,
            date_taken,
            exif,
            cache_max_edge: cfg.view_max_edge,
            updated_at: 0,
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
        let (abs_dir, abs_file, rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }

        if variant == "original" {
            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            return Ok(PhotoPayload {
                data_url: format!("data:{mime};base64,{}", BASE64.encode(&bytes)),
                meta: None,
            });
        }

        let label = if rel.is_empty() { "/" } else { &rel };

        // Fast path for Single-Image Viewer:
        //   1. Serve cached blob instantly if present and fresh.
        //   2. On cache miss, send the raw image immediately (decoded natively by WebView2 GPU)
        //      and transcode small+view previews to image_cache.db in the background from the
        //      exact same in-memory bytes (zero second SMB read!).
        if variant != "small" {
            let fs_meta = fs::metadata(&abs_file).map_err(|e| format!("Stat failed: {e}"))?;
            let fsize = fs_meta.len();
            let mtime = fs_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);

            if let Some((blob, rec)) = lookup_cached_thumbnail_and_meta(
                &abs_dir,
                &file_name,
                fsize,
                mtime,
                "view",
                cfg.view_max_edge,
            ) {
                return Ok(PhotoPayload {
                    data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)),
                    meta: Some(rec),
                });
            }

            let bytes = fs::read(&abs_file).map_err(|e| format!("Failed reading image: {e}"))?;
            let mime = image_mime_for_path(&abs_file);
            let exif = read_exif_metadata_from_bytes(&abs_file, &bytes);
            let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_default()
            });
            let data_url = format!("data:{mime};base64,{}", BASE64.encode(&bytes));

            let prelim_rec = CachedImageRecord {
                file_name: file_name.clone(),
                file_size: fsize,
                modified_at: mtime,
                rating: exif.rating,
                width: 0,
                height: 0,
                date_taken,
                exif: exif.clone(),
                cache_max_edge: cfg.view_max_edge,
                updated_at: 0,
            };

            if let Some(guard) = try_claim_cache_job(&abs_file) {
                let bg_dir = abs_dir;
                let bg_label = label.to_string();
                let bg_file_name = file_name;
                let bg_max_edge = cfg.view_max_edge;
                let bg_quality = cfg.thumb_quality;
                tauri::async_runtime::spawn_blocking(move || {
                    let _guard = guard;
                    let _ = encode_and_store_from_bytes(
                        &bg_dir,
                        &bg_label,
                        &bg_file_name,
                        &bytes,
                        fsize,
                        mtime,
                        exif,
                        bg_max_edge,
                        bg_quality,
                    );
                });
            }

            return Ok(PhotoPayload {
                data_url,
                meta: Some(prelim_rec),
            });
        }

        let (blob, rec) = get_cached_thumbnail_and_meta(
            &abs_dir,
            label,
            &file_name,
            "small",
            cfg.view_max_edge,
            cfg.thumb_quality,
        )?;
        Ok(PhotoPayload {
            data_url: format!("data:image/jpeg;base64,{}", BASE64.encode(&blob)),
            meta: Some(rec),
        })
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
        let (abs_dir, abs_file, rel) =
            resolve_safe_file(Path::new(&cfg.library_path), &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }
        let before = read_exif_metadata(&abs_file);
        let clamped = rating.min(5);
        let updated = write_exif_rating(&abs_file, clamped)?;
        let label = if rel.is_empty() { "/" } else { &rel };
        let _ = update_cache_rating(&abs_dir, label, &file_name, &updated);

        let ts = now_ms();
        let undo_action = push_undo_action(UndoAction {
            id: format!("{ts}-r"),
            action_type: "rate".into(),
            folder: rel,
            file_name,
            previous_rating: before.rating,
            new_rating: Some(clamped),
            recycle_id: None,
            timestamp: ts,
        });

        Ok(RateResponse {
            exif: updated,
            previous_rating: before.rating,
            undo_action,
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
) -> Result<BulkRateResponse, String> {
    let clamped = rating.min(5);
    let mask = parse_rating_filter(rating_filter);
    let (records, _) = list_folder_fast(abs_dir, label, max_edge)?;
    let mut updated_count = 0usize;
    let mut failed_count = 0usize;

    for rec in records {
        if !matches_rating_filter(rec.rating, mask) {
            continue;
        }
        let abs_file = abs_dir.join(&rec.file_name);
        if !abs_file.exists() {
            failed_count += 1;
            continue;
        }
        match write_exif_rating(&abs_file, clamped) {
            Ok(updated_exif) => {
                let _ = update_cache_rating(abs_dir, label, &rec.file_name, &updated_exif);
                updated_count += 1;
            }
            Err(_) => {
                failed_count += 1;
            }
        }
    }

    Ok(BulkRateResponse {
        updated_count,
        failed_count,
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
        bulk_rate_photos_inner(&abs_dir, label, &rating_filter, rating, cfg.view_max_edge)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_photo(folder: String, file_name: String) -> Result<DeleteResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        let (abs_dir, abs_file, rel) = resolve_safe_file(lib_root, &folder, &file_name)?;
        if !abs_file.exists() {
            return Err(format!("File not found: {file_name}"));
        }

        let file_size = fs::metadata(&abs_file).map(|m| m.len()).unwrap_or(0);
        let before = read_exif_metadata(&abs_file);
        let bin = ensure_recycle_bin(lib_root)?;
        let ts = now_ms();
        let recycle_id = format!("{ts}_{}", std::process::id());
        let stored_file_name = format!("{recycle_id}__{file_name}");
        let dest = bin.join(&stored_file_name);

        fs::rename(&abs_file, &dest).or_else(|_| {
            fs::copy(&abs_file, &dest).map_err(|e| format!("Copy to recycle bin failed: {e}"))?;
            fs::remove_file(&abs_file).map_err(|e| format!("Remove original failed: {e}"))
        })?;

        let label = if rel.is_empty() { "/" } else { &rel };
        let _ = remove_cache_entry(&abs_dir, label, &file_name);

        let entry = RecycleBinEntry {
            recycle_id: recycle_id.clone(),
            stored_file_name,
            original_folder: rel.clone(),
            original_file_name: file_name.clone(),
            previous_rating: before.rating,
            deleted_at: ts,
            file_size,
        };

        let mut manifest = load_manifest(lib_root);
        manifest.insert(0, entry.clone());
        save_manifest(lib_root, &manifest)?;

        let undo_action = push_undo_action(UndoAction {
            id: format!("{ts}-d"),
            action_type: "delete".into(),
            folder: rel,
            file_name,
            previous_rating: before.rating,
            new_rating: None,
            recycle_id: Some(recycle_id),
            timestamp: ts,
        });

        Ok(DeleteResponse { entry, undo_action })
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
            let (abs_dir, abs_file, rel) =
                resolve_safe_file(Path::new(&cfg.library_path), &action.folder, &action.file_name)?;
            if !abs_file.exists() {
                return Err(format!("Cannot revert rating: {} not found", action.file_name));
            }
            let reverted = write_exif_rating(&abs_file, action.previous_rating)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            let _ = update_cache_rating(&abs_dir, label, &action.file_name, &reverted);
            Ok(UndoResponse {
                empty: false,
                folder: Some(rel),
                file_name: Some(action.file_name.clone()),
                restored_rating: Some(action.previous_rating),
                remaining_undo: Some(stack.len()),
                action: Some(action),
            })
        } else {
            let Some(ref rid) = action.recycle_id else {
                return Err("Missing recycle bin reference".into());
            };
            let restored = restore_inner(rid)?;
            Ok(UndoResponse {
                empty: false,
                folder: Some(restored.folder),
                file_name: Some(restored.file_name),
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
    rel: &str,
    max_edge: u32,
    quality: u8,
    folders_rebuilt: &mut usize,
    photos_rebuilt: &mut usize,
) {
    let photos = list_image_files_on_disk(dir);
    if !photos.is_empty() || dir.join(CACHE_DB_FILENAME).exists() {
        let label = if rel.is_empty() { "/" } else { rel };
        if let Ok((_, _, cnt)) = sync_directory_cache(dir, label, max_edge, quality, true) {
            *folders_rebuilt += 1;
            *photos_rebuilt += cnt;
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
            let child_rel = if rel.is_empty() {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            };
            rebuild_all_recursive(&p, &child_rel, max_edge, quality, folders_rebuilt, photos_rebuilt);
        }
    }
}

#[tauri::command]
pub async fn rebuild_cache(folder: Option<String>) -> Result<RebuildResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config_inner();
        let lib_root = Path::new(&cfg.library_path);
        if let Some(f) = folder {
            let (abs, rel) = resolve_safe_folder(lib_root, &f)?;
            let label = if rel.is_empty() { "/" } else { &rel };
            let (_, _, count) =
                sync_directory_cache(&abs, label, cfg.view_max_edge, cfg.thumb_quality, true)?;
            return Ok(RebuildResponse {
                folders_rebuilt: 1,
                photos_rebuilt: count,
            });
        }
        let mut folders_rebuilt = 0usize;
        let mut photos_rebuilt = 0usize;
        rebuild_all_recursive(
            lib_root,
            "",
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
            description: "Native Windows Rust backend (async spawn_blocking, lazy per-folder image_cache.db, lossless EXIF/XMP)".into(),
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
    let label = if rel.is_empty() { "/" } else { rel };
    if dir.join(CACHE_DB_FILENAME).exists() {
        *folders_reconciled += 1;
        if let Ok(pruned) = prune_missing_cache_entries(dir, label) {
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
    use crate::cache::encode_and_store_from_bytes;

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
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("Trip");
        fs::create_dir_all(&sub).expect("mkdir Trip");

        let img = image::RgbImage::from_pixel(320, 240, image::Rgb([10, 90, 180]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        let bytes = cursor.into_inner();
        let file_path = sub.join("pic.jpg");
        fs::write(&file_path, &bytes).expect("write jpeg");
        let meta = fs::metadata(&file_path).expect("stat jpeg");
        let fsize = meta.len();
        let mtime = file_mtime_ms(&file_path);

        encode_and_store_from_bytes(
            &sub,
            "Trip",
            "pic.jpg",
            &bytes,
            fsize,
            mtime,
            ExifMetadata::default(),
            1600,
            85,
        )
        .expect("cache jpeg");

        let cfg = AppConfig {
            library_path: dir.path().to_string_lossy().to_string(),
            view_max_edge: 1600,
            thumb_quality: 85,
            dir_sort_order: "name-asc".into(),
            python_rename_script_path: String::new(),
            perf_log_enabled: false,
        };

        let query = format!("folder=Trip&file=pic.jpg&variant=view&s={fsize}&m={mtime}");
        let ok_resp = handle_pdimg_request_with_config(&cfg, "/photo", &query);
        assert_eq!(ok_resp.status(), StatusCode::OK);
        assert_eq!(
            ok_resp.headers().get("Content-Type").and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(
            ok_resp.headers().get("Cache-Control").and_then(|v| v.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        assert!(ok_resp.body().starts_with(&[0xff, 0xd8]));

        let bad_resp = handle_pdimg_request_with_config(&cfg, "/photo", "folder=..&file=pic.jpg");
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let missing_resp = handle_pdimg_request_with_config(&cfg, "/unknown", "");
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);

        crate::cache::invalidate_readonly_conn(&sub);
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
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path();

        let make_jpg = |name: &str, rating: u8| {
            let img = image::RgbImage::from_pixel(120, 80, image::Rgb([50, 100, 150]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut cursor, image::ImageFormat::Jpeg)
                .expect("encode jpeg");
            let bytes = cursor.into_inner();
            let path = folder.join(name);
            fs::write(&path, &bytes).expect("write jpeg");
            let meta = fs::metadata(&path).expect("stat");
            let fsize = meta.len();
            let mtime = file_mtime_ms(&path);
            let mut exif = ExifMetadata::default();
            exif.rating = rating;
            encode_and_store_from_bytes(folder, "Test", name, &bytes, fsize, mtime, exif, 1600, 80)
                .expect("cache jpeg");
            if rating > 0 {
                write_exif_rating(&path, rating).expect("write initial rating");
                let _ = update_cache_rating(
                    folder,
                    "Test",
                    name,
                    &read_exif_metadata(&path),
                );
            }
        };

        make_jpg("one.jpg", 0);
        make_jpg("two.jpg", 1);
        make_jpg("three.jpg", 4);

        let res = bulk_rate_photos_inner(folder, "Test", "unrated,1", 2, 1600).expect("bulk rate");
        assert_eq!(res.updated_count, 2);
        assert_eq!(res.failed_count, 0);
        assert_eq!(res.rating, 2);

        assert_eq!(read_exif_metadata(&folder.join("one.jpg")).rating, 2);
        assert_eq!(read_exif_metadata(&folder.join("two.jpg")).rating, 2);
        assert_eq!(read_exif_metadata(&folder.join("three.jpg")).rating, 4);

        // Simulate a rename removing "one.jpg" -> prune_missing_cache_entries cleans it up
        fs::rename(folder.join("one.jpg"), folder.join("one_renamed.jpg")).expect("rename");
        let pruned = prune_missing_cache_entries(folder, "Test").expect("prune");
        assert_eq!(pruned, 1);

        crate::cache::invalidate_readonly_conn(folder);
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
