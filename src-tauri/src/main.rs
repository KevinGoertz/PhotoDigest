// SPDX-License-Identifier: GPL-2.0-only
// Native Windows desktop entry point for FolioLens (Tauri 2).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::list_tree,
            commands::list_folder_photos,
            commands::rate_photo,
            commands::delete_photo,
            commands::undo_last_action,
            commands::restore_from_recycle_bin,
            commands::rebuild_cache,
            commands::run_python_bulk_rename,
        ])
        .run(tauri::generate_context!())
        .expect("error while running FolioLens");
}
