// SPDX-License-Identifier: GPL-2.0-only
// Native Windows desktop entry point for PhotoDigest (Tauri 2).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cache;
mod commands;
mod exif;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::pick_library_folder,
            commands::list_tree,
            commands::list_folder_children,
            commands::list_folder_photos,
            commands::get_photo_data_url,
            commands::get_photo_thumb_and_meta,
            commands::rate_photo,
            commands::delete_photo,
            commands::undo_last_action,
            commands::get_undo_history,
            commands::list_recycle_bin,
            commands::get_recycle_bin_data_url,
            commands::restore_from_recycle_bin,
            commands::delete_recycle_bin_permanently,
            commands::empty_recycle_bin,
            commands::get_cache_stats,
            commands::rebuild_cache,
            commands::get_repo_info,
            commands::run_python_bulk_rename,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PhotoDigest");
}
