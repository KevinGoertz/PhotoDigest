// SPDX-License-Identifier: GPL-2.0-only
// Per-directory SQLite cache (`image_cache.db`) powered by rusqlite + image crate.
// Designed to NEVER block the UI thread:
//   - Per-directory Mutex + SQLite busy_timeout prevent lock contention across worker threads.
//   - Listing a folder only reads filenames + cached metadata (zero pixel decoding upfront).
//   - Thumbnail/preview blobs are generated lazily on demand when a photo is viewed, then persisted.
//   - Single-file DELETE journal mode ensures one clean `image_cache.db` per directory.

use crate::exif::{read_exif_metadata, ExifMetadata};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, ImageEncoder};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CACHE_DB_FILENAME: &str = "image_cache.db";
const SMALL_THUMB_MAX_EDGE: u32 = 360;
const SMALL_THUMB_QUALITY: u8 = 78;
const SCHEMA_VERSION: &str = "1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedImageRecord {
    pub file_name: String,
    pub file_size: u64,
    pub modified_at: i64,
    pub rating: u8,
    pub width: u32,
    pub height: u32,
    pub date_taken: String,
    pub exif: ExifMetadata,
    pub cache_max_edge: u32,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryCacheStats {
    pub folder: String,
    pub db_exists: bool,
    pub db_size_bytes: u64,
    pub indexed_count: usize,
    pub disk_photo_count: usize,
    pub stale_count: usize,
    pub cache_max_edge: Option<u32>,
    pub target_max_edge: u32,
    pub last_synced_at: Option<i64>,
}

fn dir_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_dir_lock(dir_path: &Path) -> Arc<Mutex<()>> {
    let mut map = dir_locks().lock().unwrap_or_else(|e| e.into_inner());
    let key = dir_path.to_path_buf();
    map.entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn file_mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_supported_image(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp")
}

pub fn list_image_files_on_disk(dir_path: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir_path) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && is_supported_image(&p) {
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                files.push(name.to_string());
            }
        }
    }
    files.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    files
}

fn open_db(dir_path: &Path, directory_label: &str) -> Result<Connection, String> {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let conn = Connection::open(&db_path).map_err(|e| format!("Failed opening cache DB: {e}"))?;
    let _ = conn.busy_timeout(Duration::from_secs(10));
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         CREATE TABLE IF NOT EXISTS images (
           file_name TEXT PRIMARY KEY,
           file_size INTEGER NOT NULL,
           modified_at INTEGER NOT NULL,
           rating INTEGER NOT NULL DEFAULT 0,
           width INTEGER NOT NULL DEFAULT 0,
           height INTEGER NOT NULL DEFAULT 0,
           date_taken TEXT DEFAULT '',
           exif_json TEXT DEFAULT '{}',
           thumb_small BLOB,
           thumb_view BLOB,
           cache_max_edge INTEGER NOT NULL DEFAULT 1600,
           updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS meta (
           key TEXT PRIMARY KEY,
           value TEXT NOT NULL
         );",
    )
    .map_err(|e| format!("Failed initializing cache schema: {e}"))?;

    let _ = conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)",
        params![SCHEMA_VERSION],
    );
    let _ = conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('directory_path', ?1)",
        params![directory_label],
    );
    Ok(conn)
}

fn open_db_readonly_if_exists(dir_path: &Path) -> Option<Connection> {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    if !db_path.exists() {
        return None;
    }
    let conn = Connection::open(&db_path).ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(10));
    Some(conn)
}

pub fn encode_resized_jpeg(img: &DynamicImage, max_edge: u32, quality: u8) -> Result<Vec<u8>, String> {
    let w = img.width();
    let h = img.height();
    let resized = if w > max_edge || h > max_edge {
        img.resize(max_edge, max_edge, FilterType::Triangle)
    } else {
        img.clone()
    };
    let rgb = resized.to_rgb8();
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(out)
}

/// Fast non-decoding folder listing:
/// Returns all supported photos on disk immediately using cached metadata when fresh,
/// and reading only lightweight EXIF/file-stat headers for uncached files.
/// Heavy thumbnail/preview resizing happens lazily per image in `get_cached_thumbnail_blob`.
pub fn list_folder_fast(
    dir_path: &Path,
    _directory_label: &str,
    target_max_edge: u32,
) -> Result<(Vec<CachedImageRecord>, u64), String> {
    let disk_files = list_image_files_on_disk(dir_path);
    let db_path = dir_path.join(CACHE_DB_FILENAME);

    let mut cached_map: HashMap<String, CachedImageRecord> = HashMap::new();
    if let Some(conn) = open_db_readonly_if_exists(dir_path) {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT file_name, file_size, modified_at, rating, width, height,
                    date_taken, exif_json, cache_max_edge, updated_at
             FROM images",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                let exif_str: String = row.get(7)?;
                let rating_val: i64 = row.get(3)?;
                let exif: ExifMetadata = serde_json::from_str(&exif_str).unwrap_or(ExifMetadata {
                    rating: rating_val as u8,
                    ..Default::default()
                });
                Ok(CachedImageRecord {
                    file_name: row.get(0)?,
                    file_size: row.get::<_, i64>(1)? as u64,
                    modified_at: row.get(2)?,
                    rating: rating_val as u8,
                    width: row.get(4)?,
                    height: row.get(5)?,
                    date_taken: row.get(6)?,
                    exif,
                    cache_max_edge: row.get(8)?,
                    updated_at: row.get(9)?,
                })
            }) {
                for r in rows.flatten() {
                    cached_map.insert(r.file_name.clone(), r);
                }
            }
        }
    }

    let mut records = Vec::with_capacity(disk_files.len());
    for file_name in disk_files {
        let full_path = dir_path.join(&file_name);
        let Ok(meta) = fs::metadata(&full_path) else {
            continue;
        };
        let fsize = meta.len();
        let mtime = file_mtime_ms(&full_path);

        if let Some(existing) = cached_map.remove(&file_name) {
            if existing.file_size == fsize && existing.modified_at == mtime {
                records.push(existing);
                continue;
            }
        }

        // Uncached or modified: read ONLY lightweight EXIF header (no pixel decode!)
        let (width, height) = image::image_dimensions(&full_path).unwrap_or((0, 0));
        let exif = read_exif_metadata(&full_path);
        let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
                .map(|d| d.to_rfc3339())
                .unwrap_or_default()
        });

        records.push(CachedImageRecord {
            file_name,
            file_size: fsize,
            modified_at: mtime,
            rating: exif.rating,
            width,
            height,
            date_taken,
            exif,
            cache_max_edge: target_max_edge,
            updated_at: mtime,
        });
    }

    let db_size_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    Ok((records, db_size_bytes))
}

fn generate_entry_data(
    full_path: &Path,
    max_edge: u32,
    quality: u8,
) -> Result<(u64, i64, ExifMetadata, u32, u32, String, Vec<u8>, Vec<u8>), String> {
    let meta = fs::metadata(full_path).map_err(|e| format!("Stat failed: {e}"))?;
    let file_size = meta.len();
    let modified_at = file_mtime_ms(full_path);
    let exif = read_exif_metadata(full_path);

    let img = image::open(full_path).map_err(|e| format!("Image decode failed: {e}"))?;
    let (width, height) = (img.width(), img.height());
    let thumb_small = encode_resized_jpeg(&img, SMALL_THUMB_MAX_EDGE, SMALL_THUMB_QUALITY)?;
    let thumb_view = encode_resized_jpeg(&img, max_edge, quality)?;

    let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(modified_at)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default()
    });

    Ok((
        file_size,
        modified_at,
        exif,
        width,
        height,
        date_taken,
        thumb_small,
        thumb_view,
    ))
}

/// Full synchronous rebuild for an explicit user-triggered "Rebuild Cache" action
/// or restoring a deleted photo into its folder cache.
pub fn sync_directory_cache(
    dir_path: &Path,
    directory_label: &str,
    max_edge: u32,
    quality: u8,
    force_rebuild: bool,
) -> Result<(Vec<CachedImageRecord>, u64, usize), String> {
    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let conn = open_db(dir_path, directory_label)?;
    if force_rebuild {
        conn.execute("DELETE FROM images", [])
            .map_err(|e| format!("Failed clearing cache: {e}"))?;
    }

    let disk_files = list_image_files_on_disk(dir_path);
    let disk_set: HashSet<&String> = disk_files.iter().collect();

    let mut existing: HashMap<String, (u64, i64, u32)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT file_name, file_size, modified_at, cache_max_edge FROM images")
            .map_err(|e| format!("Query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)?,
                    row.get::<_, u32>(3)?,
                ))
            })
            .map_err(|e| format!("Query map failed: {e}"))?;
        for r in rows.flatten() {
            existing.insert(r.0, (r.1, r.2, r.3));
        }
    }

    let mut dirty = force_rebuild;
    let mut rebuilt_count = 0usize;

    for cached_name in existing.keys() {
        if !disk_set.contains(cached_name) {
            let _ = conn.execute("DELETE FROM images WHERE file_name = ?1", params![cached_name]);
            dirty = true;
        }
    }

    for file_name in &disk_files {
        let full_path = dir_path.join(file_name);
        let Ok(meta) = fs::metadata(&full_path) else {
            continue;
        };
        let fsize = meta.len();
        let mtime = file_mtime_ms(&full_path);

        let needs_update = match existing.get(file_name) {
            None => true,
            Some(&(c_size, c_mtime, c_edge)) => {
                force_rebuild || c_size != fsize || c_mtime != mtime || c_edge != max_edge
            }
        };

        if needs_update {
            if let Ok((fsz, mt, exif, w, h, dt, ts, tv)) =
                generate_entry_data(&full_path, max_edge, quality)
            {
                let exif_json = serde_json::to_string(&exif).unwrap_or_else(|_| "{}".into());
                conn.execute(
                    "INSERT OR REPLACE INTO images (
                       file_name, file_size, modified_at, rating, width, height,
                       date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        file_name,
                        fsz as i64,
                        mt,
                        exif.rating as i64,
                        w,
                        h,
                        dt,
                        exif_json,
                        ts,
                        tv,
                        max_edge,
                        now_ms()
                    ],
                )
                .map_err(|e| format!("Failed inserting cache row: {e}"))?;
                dirty = true;
                rebuilt_count += 1;
            }
        }
    }

    if dirty {
        let _ = conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
            params![now_ms().to_string()],
        );
        let _ = conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('target_max_edge', ?1)",
            params![max_edge.to_string()],
        );
    }

    drop(conn);
    let (records, db_size_bytes) = list_folder_fast(dir_path, directory_label, max_edge)?;
    Ok((records, db_size_bytes, rebuilt_count))
}

/// On-demand cached blob lookup & lazy generation:
/// Check DB first (fast path); decode pixels outside the DB lock so parallel thumbnails stay smooth.
pub fn get_cached_thumbnail_blob(
    dir_path: &Path,
    directory_label: &str,
    file_name: &str,
    variant: &str,
    max_edge: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let full_path = dir_path.join(file_name);
    if !full_path.exists() {
        return Err(format!("File not found: {file_name}"));
    }

    let meta = fs::metadata(&full_path).map_err(|e| format!("Stat failed: {e}"))?;
    let mtime = file_mtime_ms(&full_path);
    let col = if variant == "small" {
        "thumb_small"
    } else {
        "thumb_view"
    };

    // Fast read under per-dir lock
    {
        let lock = get_dir_lock(dir_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conn) = open_db_readonly_if_exists(dir_path) {
            let sql = format!(
                "SELECT {col}, cache_max_edge, file_size, modified_at FROM images WHERE file_name = ?1"
            );
            let cached: Option<(Option<Vec<u8>>, u32, i64, i64)> = conn
                .query_row(&sql, params![file_name], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .optional()
                .ok()
                .flatten();

            if let Some((Some(blob), c_edge, c_size, c_mtime)) = cached {
                if !blob.is_empty()
                    && c_size as u64 == meta.len()
                    && c_mtime == mtime
                    && (variant == "small" || c_edge == max_edge)
                {
                    return Ok(blob);
                }
            }
        }
    }

    // Cache miss: decode & resize OUTSIDE the DB lock so other reads/writes don't wait!
    let (fsz, mt, exif, w, h, dt, ts, tv) = generate_entry_data(&full_path, max_edge, quality)?;
    let exif_json = serde_json::to_string(&exif).unwrap_or_else(|_| "{}".into());

    // Persist to image_cache.db under per-dir lock
    {
        let lock = get_dir_lock(dir_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = open_db(dir_path, directory_label) {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO images (
                   file_name, file_size, modified_at, rating, width, height,
                   date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    file_name,
                    fsz as i64,
                    mt,
                    exif.rating as i64,
                    w,
                    h,
                    dt,
                    exif_json,
                    &ts,
                    &tv,
                    max_edge,
                    now_ms()
                ],
            );
            let _ = conn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
                params![now_ms().to_string()],
            );
            let _ = conn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES('target_max_edge', ?1)",
                params![max_edge.to_string()],
            );
        }
    }

    Ok(if variant == "small" { ts } else { tv })
}

pub fn update_cache_rating(
    dir_path: &Path,
    directory_label: &str,
    file_name: &str,
    updated_exif: &ExifMetadata,
) -> Result<(), String> {
    let full_path = dir_path.join(file_name);
    if !full_path.exists() {
        return Ok(());
    }
    let meta = fs::metadata(&full_path).map_err(|e| format!("Stat failed: {e}"))?;
    let mtime = file_mtime_ms(&full_path);

    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let conn = open_db(dir_path, directory_label)?;
    let exif_json = serde_json::to_string(updated_exif).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "UPDATE images SET rating = ?1, exif_json = ?2, file_size = ?3, modified_at = ?4, updated_at = ?5 WHERE file_name = ?6",
        params![
            updated_exif.rating as i64,
            exif_json,
            meta.len() as i64,
            mtime,
            now_ms(),
            file_name
        ],
    )
    .map_err(|e| format!("Failed updating cache rating: {e}"))?;
    Ok(())
}

pub fn remove_cache_entry(dir_path: &Path, directory_label: &str, file_name: &str) -> Result<(), String> {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    if !db_path.exists() {
        return Ok(());
    }
    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let conn = open_db(dir_path, directory_label)?;
    conn.execute("DELETE FROM images WHERE file_name = ?1", params![file_name])
        .map_err(|e| format!("Failed removing cache row: {e}"))?;
    let _ = conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
        params![now_ms().to_string()],
    );
    Ok(())
}

pub fn get_directory_cache_stats(
    dir_path: &Path,
    directory_label: &str,
    target_max_edge: u32,
) -> DirectoryCacheStats {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let disk_files = list_image_files_on_disk(dir_path);

    if !db_path.exists() {
        return DirectoryCacheStats {
            folder: directory_label.to_string(),
            db_exists: false,
            db_size_bytes: 0,
            indexed_count: 0,
            disk_photo_count: disk_files.len(),
            stale_count: disk_files.len(),
            cache_max_edge: None,
            target_max_edge,
            last_synced_at: None,
        };
    }

    let db_size_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(conn) = open_db(dir_path, directory_label) else {
        return DirectoryCacheStats {
            folder: directory_label.to_string(),
            db_exists: true,
            db_size_bytes,
            indexed_count: 0,
            disk_photo_count: disk_files.len(),
            stale_count: disk_files.len(),
            cache_max_edge: None,
            target_max_edge,
            last_synced_at: None,
        };
    };

    let mut existing: HashMap<String, (u64, i64, u32)> = HashMap::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT file_name, file_size, modified_at, cache_max_edge FROM images")
    {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? as u64,
                row.get::<_, i64>(2)?,
                row.get::<_, u32>(3)?,
            ))
        }) {
            for r in rows.flatten() {
                existing.insert(r.0, (r.1, r.2, r.3));
            }
        }
    }

    let mut stale_count = 0usize;
    let disk_set: HashSet<&String> = disk_files.iter().collect();
    for f in &disk_files {
        let p = dir_path.join(f);
        let fsize = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let mtime = file_mtime_ms(&p);
        match existing.get(f) {
            Some(&(cs, cm, ce)) if cs == fsize && cm == mtime && ce == target_max_edge => {}
            _ => stale_count += 1,
        }
    }
    for name in existing.keys() {
        if !disk_set.contains(name) {
            stale_count += 1;
        }
    }

    let last_synced_at: Option<i64> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'last_synced_at'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok());

    let cache_max_edge: Option<u32> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'target_max_edge'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|s| s.parse::<u32>().ok());

    DirectoryCacheStats {
        folder: directory_label.to_string(),
        db_exists: true,
        db_size_bytes,
        indexed_count: existing.len(),
        disk_photo_count: disk_files.len(),
        stale_count,
        cache_max_edge,
        target_max_edge,
        last_synced_at,
    }
}
