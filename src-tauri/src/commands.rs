// SPDX-License-Identifier: GPL-2.0-only
// Native Tauri 2 command signatures matching the React frontend API contract.
// Intended backend crates:
//   - rusqlite (bundled): per-directory `image_cache.db`
//   - image + rayon: parallel multi-core thumbnail decoding & resizing
//   - lossless JPEG APP1 EXIF (0x4746 Rating, 0x4749 RatingPercent) + XMP (xmp:Rating) writer
//   - atomic NTFS/same-volume rename into `<libraryRoot>/.recycle_bin/`

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub library_path: String,
    pub view_max_edge: u32,
    pub thumb_quality: u8,
    pub dir_sort_order: String,
    pub python_rename_script_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoResult {
    pub empty: bool,
    pub folder: Option<String>,
    pub file_name: Option<String>,
    pub restored_rating: Option<u8>,
}

/// Windows Explorer rating percent mapping (0..=5 stars).
pub fn rating_to_percent(rating: u8) -> u16 {
    match rating.min(5) {
        1 => 1,
        2 => 25,
        3 => 50,
        4 => 75,
        5 => 99,
        _ => 0,
    }
}

#[tauri::command]
pub fn get_config() -> Result<AppConfig, String> {
    Ok(AppConfig {
        library_path: String::new(),
        view_max_edge: 1600,
        thumb_quality: 88,
        dir_sort_order: "name-asc".into(),
        python_rename_script_path: String::new(),
    })
}

#[tauri::command]
pub fn save_config(config: AppConfig) -> Result<AppConfig, String> {
    Ok(config)
}

#[tauri::command]
pub fn list_tree(_sort: Option<String>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "root": null, "recycleBinCount": 0 }))
}

#[tauri::command]
pub fn list_folder_photos(_folder: String, _rating: String) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "photos": [], "totalInFolder": 0 }))
}

#[tauri::command]
pub fn rate_photo(folder: String, file_name: String, rating: u8) -> Result<serde_json::Value, String> {
    let pct = rating_to_percent(rating);
    Ok(serde_json::json!({
        "folder": folder,
        "fileName": file_name,
        "rating": rating.min(5),
        "ratingPercent": pct
    }))
}

#[tauri::command]
pub fn delete_photo(folder: String, file_name: String) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "folder": folder, "fileName": file_name, "movedTo": ".recycle_bin" }))
}

#[tauri::command]
pub fn undo_last_action() -> Result<UndoResult, String> {
    Ok(UndoResult {
        empty: true,
        folder: None,
        file_name: None,
        restored_rating: None,
    })
}

#[tauri::command]
pub fn restore_from_recycle_bin(_recycle_id: String) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "restored": true }))
}

#[tauri::command]
pub fn rebuild_cache(_folder: Option<String>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "foldersRebuilt": 0, "photosRebuilt": 0 }))
}

/// Hook to invoke the user's existing Python bulk-rename script on the active folder,
/// after which FolioLens reconciles `<folder>/image_cache.db`.
#[tauri::command]
pub fn run_python_bulk_rename(script_path: String, target_folder: String) -> Result<String, String> {
    if script_path.trim().is_empty() {
        return Err("No Python bulk-rename script path configured in Settings.".into());
    }
    let output = Command::new("python")
        .arg(&script_path)
        .arg(&target_folder)
        .output()
        .map_err(|e| format!("Failed to launch python script: {e}"))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
