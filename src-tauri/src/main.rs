// SPDX-License-Identifier: GPL-2.0-only
// Native Windows desktop entry point for PhotoDigest (Tauri 2).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cache;
mod commands;
mod exif;
mod perf_log;
mod scanner;

use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let version = &app.package_info().version;
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title(&format!("PhotoDigest v{version}"));
            }
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("pdimg", |_ctx, request, responder| {
            let path = request.uri().path().to_string();
            let query = request.uri().query().unwrap_or("").to_string();
            tauri::async_runtime::spawn_blocking(move || {
                let response = commands::handle_pdimg_request(&path, &query);
                responder.respond(response);
            });
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::pick_library_folder,
            commands::list_tree,
            commands::list_folder_children,
            commands::list_folder_photos,
            commands::get_photo_meta,
            commands::get_photo_data_url,
            commands::get_photo_thumb_and_meta,
            commands::rate_photo,
            commands::bulk_rate_photos,
            commands::rename_photo,
            commands::delete_photo,
            commands::apply_pending_changes,
            commands::get_apply_progress,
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
            commands::start_background_scan,
            commands::pause_background_scan,
            commands::set_background_scan_focus,
            commands::get_background_scan_status,
            commands::get_perf_log_info,
            commands::clear_perf_log,
            commands::log_perf_event,
        ])
        .on_window_event(|_window, event| {
            if matches!(
                event,
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
            ) {
                cache::flush_active_folder_if_dirty();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running PhotoDigest");
}
