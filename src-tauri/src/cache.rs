// SPDX-License-Identifier: GPL-2.0-only
// Per-directory SQLite cache (`image_cache.db`) powered by rusqlite + image crate.
// Engineered for fast responsiveness on BOTH local SSDs AND Windows SMB network shares (\\server\share):
//   - Single-pass `read_dir` listing with zero per-file opens over SMB.
//   - Read-only SQLite opens when only reading metadata/thumbnails (avoids SMB write locks).
//   - Per-directory Mutex + SQLite busy_timeout + synchronous=NORMAL prevent lock stalls.
//   - Single-file DELETE journal mode ensures one clean `image_cache.db` per directory.

use crate::exif::{read_exif_metadata, ExifMetadata};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, ImageEncoder};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CACHE_DB_FILENAME: &str = "image_cache.db";
const SMALL_THUMB_MAX_EDGE: u32 = 360;
const SMALL_THUMB_QUALITY: u8 = 78;
const SCHEMA_VERSION: &str = "1";

/// Applies EXIF IFD0 Orientation (tag `0x0112`, values 1..=8) to decoded pixel data
/// so resized JPEG cache entries (which omit EXIF segments) always display upright.
pub fn apply_exif_orientation(img: DynamicImage, orientation: Option<u16>) -> DynamicImage {
    match orientation {
        Some(2) => img.fliph(),
        Some(3) => img.rotate180(),
        Some(4) => img.flipv(),
        Some(5) => img.rotate90().fliph(),
        Some(6) => img.rotate90(),
        Some(7) => img.rotate270().fliph(),
        Some(8) => img.rotate270(),
        _ => img,
    }
}

/// Returns true when a cached entry has a non-normal EXIF orientation (2..=8) that
/// has not yet been physically rotated into the cached JPEG pixels.
pub fn needs_orientation_rebake(exif: &ExifMetadata) -> bool {
    !exif.orientation_baked && matches!(exif.orientation, Some(2..=8))
}

fn needs_orientation_rebake_json(exif_str: &str) -> bool {
    // Fast skip when no orientation tag is present at all (most landscape/stripped files).
    if !exif_str.contains("\"orientation\"") {
        return false;
    }
    serde_json::from_str::<ExifMetadata>(exif_str)
        .map(|exif| needs_orientation_rebake(&exif))
        .unwrap_or(false)
}

// Allow up to 512 MB of SQLite page cache per pooled read-only connection so an entire
// 1,000-photo directory (~250–450 MB) fits in RAM once read without re-fetching over SMB.
// SQLite only allocates RAM for pages actually accessed.
pub const READONLY_CACHE_SIZE_KB: i64 = 524_288; // 512 MiB
pub const READONLY_MMAP_BYTES: i64 = 536_870_912; // 512 MiB (local drives only)
pub const WRITE_CACHE_SIZE_KB: i64 = 131_072; // 128 MiB
const MAX_CONCURRENT_BG_ENCODES: usize = 1;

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

fn pending_cache_jobs() -> &'static Mutex<HashSet<PathBuf>> {
    static JOBS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub struct CacheJobGuard {
    key: PathBuf,
}

impl Drop for CacheJobGuard {
    fn drop(&mut self) {
        let mut set = pending_cache_jobs().lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.key);
    }
}

/// Ensures at most one background transcode runs at a time per photo path.
pub fn try_claim_cache_job(full_path: &Path) -> Option<CacheJobGuard> {
    let mut set = pending_cache_jobs().lock().unwrap_or_else(|e| e.into_inner());
    let key = full_path.to_path_buf();
    if set.contains(&key) {
        return None;
    }
    set.insert(key.clone());
    Some(CacheJobGuard { key })
}

static LAST_FOREGROUND_ACTIVITY_MS: AtomicI64 = AtomicI64::new(0);
static ACTIVE_BG_ENCODES: AtomicUsize = AtomicUsize::new(0);

/// Marks recent interactive browsing so the background scanner yields CPU and SMB bandwidth.
pub fn record_foreground_activity() {
    LAST_FOREGROUND_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
}

/// Returns true if the user navigated or requested a photo within the last `window_ms`.
pub fn is_foreground_busy(window_ms: i64) -> bool {
    let last = LAST_FOREGROUND_ACTIVITY_MS.load(Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    now_ms().saturating_sub(last) < window_ms
}

pub struct EncodeSlotGuard {
    counter: &'static AtomicUsize,
}

impl Drop for EncodeSlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

fn try_claim_slot_from(counter: &'static AtomicUsize, max_slots: usize) -> Option<EncodeSlotGuard> {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        if cur >= max_slots {
            return None;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Some(EncodeSlotGuard { counter }),
            Err(actual) => cur = actual,
        }
    }
}

/// Limits concurrent full-resolution JPEG decode+resize jobs across foreground miss-transcodes
/// and the background scanner so navigation never hits a CPU thrash storm.
pub fn try_claim_encode_slot() -> Option<EncodeSlotGuard> {
    try_claim_slot_from(&ACTIVE_BG_ENCODES, MAX_CONCURRENT_BG_ENCODES)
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

fn metadata_mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_supported_image_name(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp")
}

/// Single-pass directory read (uses cached Win32 FindNextFileW data on NTFS/SMB).
pub fn list_image_entries_fast(dir_path: &Path) -> Vec<(String, u64, i64)> {
    let Ok(entries) = fs::read_dir(dir_path) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !is_supported_image_name(name) {
            continue;
        }
        let (fsize, mtime) = entry
            .metadata()
            .map(|m| (m.len(), metadata_mtime_ms(&m)))
            .unwrap_or((0, 0));
        files.push((name.to_string(), fsize, mtime));
    }
    files.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    files
}

pub fn list_image_files_on_disk(dir_path: &Path) -> Vec<String> {
    list_image_entries_fast(dir_path)
        .into_iter()
        .map(|(n, _, _)| n)
        .collect()
}

fn open_db(dir_path: &Path, directory_label: &str) -> Result<Connection, String> {
    let t0 = Instant::now();
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let existed = db_path.exists();
    let conn = Connection::open(&db_path).map_err(|e| format!("Failed opening cache DB: {e}"))?;
    let _ = conn.busy_timeout(Duration::from_secs(10));
    let setup_sql = if !existed {
        format!(
            "PRAGMA journal_mode = DELETE;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -{WRITE_CACHE_SIZE_KB};
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS images (
               file_name TEXT PRIMARY KEY,
               file_size INTEGER NOT NULL,
               modified_at INTEGER NOT NULL,
               rating INTEGER NOT NULL DEFAULT 0,
               width INTEGER NOT NULL DEFAULT 0,
               height INTEGER NOT NULL DEFAULT 0,
               date_taken TEXT DEFAULT '',
               exif_json TEXT DEFAULT '{{}}',
               thumb_small BLOB,
               thumb_view BLOB,
               cache_max_edge INTEGER NOT NULL DEFAULT 1600,
               updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS meta (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );"
        )
    } else {
        format!(
            "PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -{WRITE_CACHE_SIZE_KB};
             PRAGMA temp_store = MEMORY;"
        )
    };
    let _ = conn.execute_batch(&setup_sql);

    if !existed {
        let _ = conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)",
            params![SCHEMA_VERSION],
        );
        let _ = conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('directory_path', ?1)",
            params![directory_label],
        );
    }
    crate::perf_log::log_lazy("db.open_rw", || {
        format!(
            "dir={:?} existed={} unc={} ms={}",
            dir_path,
            existed,
            is_unc_path(dir_path),
            t0.elapsed().as_millis()
        )
    });
    Ok(conn)
}

const MAX_READONLY_CONNS: usize = 8;
const MAX_WRITE_CONNS: usize = 2;

struct PooledConn {
    dir: PathBuf,
    conn: Arc<Mutex<Connection>>,
    last_used: u64,
}

struct ConnPool {
    entries: Vec<PooledConn>,
    clock: u64,
}

fn readonly_pool() -> &'static Mutex<ConnPool> {
    static POOL: OnceLock<Mutex<ConnPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(ConnPool {
            entries: Vec::new(),
            clock: 0,
        })
    })
}

fn write_pool() -> &'static Mutex<ConnPool> {
    static POOL: OnceLock<Mutex<ConnPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(ConnPool {
            entries: Vec::new(),
            clock: 0,
        })
    })
}

/// Drops pooled read-only and read-write connections for `dir_path`
/// (e.g. after a full rebuild, query error, or before removing a test tempdir on Windows).
pub fn invalidate_readonly_conn(dir_path: &Path) {
    {
        let mut pool = readonly_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.entries.retain(|e| e.dir != dir_path);
    }
    {
        let mut pool = write_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.entries.retain(|e| e.dir != dir_path);
    }
}

fn is_unc_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with("\\\\") || s.starts_with("//")
}

fn open_db_readonly_raw(dir_path: &Path) -> Option<Connection> {
    let t0 = Instant::now();
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&db_path, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    // Keep up to 512 MB of hot SQLite B-tree pages in RAM (fits 1,000+ cached photos/dir).
    // Use mmap only on local drives to avoid Windows in-page errors if an SMB share drops.
    let unc = is_unc_path(dir_path);
    let pragmas = if unc {
        format!(
            "PRAGMA cache_size = -{READONLY_CACHE_SIZE_KB};
             PRAGMA temp_store = MEMORY;"
        )
    } else {
        format!(
            "PRAGMA cache_size = -{READONLY_CACHE_SIZE_KB};
             PRAGMA mmap_size = {READONLY_MMAP_BYTES};
             PRAGMA temp_store = MEMORY;"
        )
    };
    let _ = conn.execute_batch(&pragmas);
    crate::perf_log::log_lazy("db.open_ro", || {
        format!("dir={:?} unc={} ms={}", dir_path, unc, t0.elapsed().as_millis())
    });
    Some(conn)
}

/// Executes a write closure against a pooled read-write SQLite connection so caching
/// hundreds of photos over SMB doesn't reopen the file and break oplocks on every photo.
fn with_write_conn<T, F>(dir_path: &Path, directory_label: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&mut Connection) -> Result<T, String>,
{
    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let conn_arc = {
        let mut pool = write_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.clock = pool.clock.wrapping_add(1);
        let tick = pool.clock;
        if let Some(entry) = pool.entries.iter_mut().find(|e| e.dir == dir_path) {
            entry.last_used = tick;
            Some(entry.conn.clone())
        } else {
            None
        }
    };

    let arc = if let Some(existing) = conn_arc {
        existing
    } else {
        let conn = open_db(dir_path, directory_label)?;
        let created = Arc::new(Mutex::new(conn));
        let mut pool = write_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.clock = pool.clock.wrapping_add(1);
        let tick = pool.clock;
        if pool.entries.len() >= MAX_WRITE_CONNS {
            if let Some((idx, _)) = pool
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
            {
                pool.entries.remove(idx);
            }
        }
        pool.entries.push(PooledConn {
            dir: dir_path.to_path_buf(),
            conn: created.clone(),
            last_used: tick,
        });
        created
    };

    let res = {
        let mut conn = arc.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut conn)
    };
    if res.is_err() {
        let mut pool = write_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.entries.retain(|e| e.dir != dir_path);
    }
    res
}

/// Returns a persistent, pooled read-only SQLite connection so browsing a folder never
/// pays SMB open/stat/schema-read overhead per thumbnail.
fn get_readonly_conn(dir_path: &Path) -> Option<Arc<Mutex<Connection>>> {
    {
        let mut pool = readonly_pool().lock().unwrap_or_else(|e| e.into_inner());
        pool.clock = pool.clock.wrapping_add(1);
        let tick = pool.clock;
        if let Some(entry) = pool.entries.iter_mut().find(|e| e.dir == dir_path) {
            entry.last_used = tick;
            return Some(entry.conn.clone());
        }
    }

    let conn = open_db_readonly_raw(dir_path)?;
    let arc = Arc::new(Mutex::new(conn));

    let mut pool = readonly_pool().lock().unwrap_or_else(|e| e.into_inner());
    pool.clock = pool.clock.wrapping_add(1);
    let tick = pool.clock;
    if let Some(entry) = pool.entries.iter_mut().find(|e| e.dir == dir_path) {
        entry.last_used = tick;
        return Some(entry.conn.clone());
    }
    if pool.entries.len() >= MAX_READONLY_CONNS {
        if let Some((idx, _)) = pool
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
        {
            pool.entries.remove(idx);
        }
    }
    pool.entries.push(PooledConn {
        dir: dir_path.to_path_buf(),
        conn: arc.clone(),
        last_used: tick,
    });
    Some(arc)
}

fn open_db_readonly_if_exists(dir_path: &Path) -> Option<Connection> {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    if !db_path.exists() {
        return None;
    }
    open_db_readonly_raw(dir_path)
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

/// Ultra-fast folder listing:
/// NEVER opens individual photo files over disk/SMB!
/// Uses cached SQLite rows when present, otherwise returns lightweight placeholders whose
/// thumbnails, ratings, dimensions, and EXIF tags populate lazily as each visible card loads.
pub fn list_folder_fast(
    dir_path: &Path,
    directory_label: &str,
    target_max_edge: u32,
) -> Result<(Vec<CachedImageRecord>, u64), String> {
    let t_total = Instant::now();
    let t_dir = Instant::now();
    let disk_entries = list_image_entries_fast(dir_path);
    let read_dir_ms = t_dir.elapsed().as_millis();

    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let mut cached_map: HashMap<String, CachedImageRecord> = HashMap::new();
    let t_stat = Instant::now();
    let db_size_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let db_stat_ms = t_stat.elapsed().as_millis();

    let t_sql = Instant::now();
    // Skip opening SQLite entirely when `image_cache.db` does not exist — avoids a wasted
    // SMB metadata/open round trip on every parent folder and uncached directory.
    if db_size_bytes > 0 {
        if let Some(conn_arc) = get_readonly_conn(dir_path) {
            let mut ok = false;
            if let Ok(conn) = conn_arc.lock() {
                if let Ok(mut stmt) = conn.prepare_cached(
                    "SELECT file_name, file_size, modified_at, rating, width, height,
                            date_taken, exif_json, cache_max_edge, updated_at
                     FROM images",
                ) {
                    if let Ok(rows) = stmt.query_map([], |row| {
                        let exif_str: String = row.get(7)?;
                        let rating_val: i64 = row.get(3)?;
                        let exif: ExifMetadata =
                            serde_json::from_str(&exif_str).unwrap_or(ExifMetadata {
                                rating: rating_val as u8,
                                ..Default::default()
                            });
                        let raw_updated_at: i64 = row.get(9)?;
                        let updated_at = if needs_orientation_rebake(&exif) {
                            0
                        } else {
                            raw_updated_at
                        };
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
                            updated_at,
                        })
                    }) {
                        for r in rows.flatten() {
                            cached_map.insert(r.file_name.clone(), r);
                        }
                        ok = true;
                    }
                }
            }
            if !ok {
                invalidate_readonly_conn(dir_path);
            }
        }
    }
    let sqlite_ms = t_sql.elapsed().as_millis();

    let mut records = Vec::with_capacity(disk_entries.len());
    let mut cached_fresh_count = 0usize;
    for (file_name, fsize, mtime) in disk_entries {
        if let Some(existing) = cached_map.remove(&file_name) {
            if existing.file_size == fsize && existing.modified_at == mtime {
                if existing.cache_max_edge == target_max_edge && existing.updated_at > 0 {
                    cached_fresh_count += 1;
                }
                records.push(existing);
                continue;
            }
        }

        // Uncached or modified: return immediately without touching file bytes over SMB!
        let date_taken = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default();

        records.push(CachedImageRecord {
            file_name,
            file_size: fsize,
            modified_at: mtime,
            rating: 0,
            width: 0,
            height: 0,
            date_taken,
            exif: ExifMetadata::default(),
            cache_max_edge: target_max_edge,
            updated_at: 0,
        });
    }

    crate::perf_log::log_lazy("folder.open", || {
        format!(
            "folder={:?} files={} cached_fresh={} db_bytes={} read_dir_ms={} db_stat_ms={} sqlite_ms={} total_ms={}",
            directory_label,
            records.len(),
            cached_fresh_count,
            db_size_bytes,
            read_dir_ms,
            db_stat_ms,
            sqlite_ms,
            t_total.elapsed().as_millis()
        )
    });

    Ok((records, db_size_bytes))
}

fn generate_entry_data(
    full_path: &Path,
    file_name: &str,
    max_edge: u32,
    quality: u8,
) -> Result<(CachedImageRecord, Vec<u8>, Vec<u8>), String> {
    let meta = fs::metadata(full_path).map_err(|e| format!("Stat failed: {e}"))?;
    let file_size = meta.len();
    let modified_at = metadata_mtime_ms(&meta);
    let mut exif = read_exif_metadata(full_path);

    let raw_img = image::open(full_path).map_err(|e| format!("Image decode failed: {e}"))?;
    let img = apply_exif_orientation(raw_img, exif.orientation);
    exif.orientation_baked = true;
    let (width, height) = (img.width(), img.height());
    let thumb_small = encode_resized_jpeg(&img, SMALL_THUMB_MAX_EDGE, SMALL_THUMB_QUALITY)?;
    let thumb_view = encode_resized_jpeg(&img, max_edge, quality)?;

    let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(modified_at)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default()
    });
    let updated_at = now_ms();

    let record = CachedImageRecord {
        file_name: file_name.to_string(),
        file_size,
        modified_at,
        rating: exif.rating,
        width,
        height,
        date_taken,
        exif,
        cache_max_edge: max_edge,
        updated_at,
    };

    Ok((record, thumb_small, thumb_view))
}

/// Full synchronous rebuild for an explicit user-triggered "Rebuild Cache" action.
pub fn sync_directory_cache(
    dir_path: &Path,
    directory_label: &str,
    max_edge: u32,
    quality: u8,
    force_rebuild: bool,
) -> Result<(Vec<CachedImageRecord>, u64, usize), String> {
    let disk_entries = list_image_entries_fast(dir_path);
    let disk_set: HashSet<String> = disk_entries.iter().map(|e| e.0.clone()).collect();

    if force_rebuild {
        invalidate_readonly_conn(dir_path);
    }
    let mut existing: HashMap<String, (u64, i64, u32)> = HashMap::new();
    {
        let lock = get_dir_lock(dir_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let conn = open_db(dir_path, directory_label)?;
        if force_rebuild {
            conn.execute("DELETE FROM images", [])
                .map_err(|e| format!("Failed clearing cache: {e}"))?;
        } else {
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
        for cached_name in existing.keys() {
            if !disk_set.contains(cached_name) {
                let _ = conn.execute("DELETE FROM images WHERE file_name = ?1", params![cached_name]);
            }
        }
    }

    let mut rebuilt_count = 0usize;
    for (file_name, fsize, mtime) in &disk_entries {
        let needs_update = match existing.get(file_name) {
            None => true,
            Some(&(c_size, c_mtime, c_edge)) => {
                force_rebuild || c_size != *fsize || c_mtime != *mtime || c_edge != max_edge
            }
        };
        if !needs_update {
            continue;
        }
        let full_path = dir_path.join(file_name);
        if let Ok((rec, ts, tv)) = generate_entry_data(&full_path, file_name, max_edge, quality) {
            let exif_json = serde_json::to_string(&rec.exif).unwrap_or_else(|_| "{}".into());
            let lock = get_dir_lock(dir_path);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let conn = open_db(dir_path, directory_label)?;
            conn.execute(
                "INSERT OR REPLACE INTO images (
                   file_name, file_size, modified_at, rating, width, height,
                   date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    rec.file_name,
                    rec.file_size as i64,
                    rec.modified_at,
                    rec.rating as i64,
                    rec.width,
                    rec.height,
                    rec.date_taken,
                    exif_json,
                    ts,
                    tv,
                    max_edge,
                    rec.updated_at
                ],
            )
            .map_err(|e| format!("Failed inserting cache row: {e}"))?;
            rebuilt_count += 1;
        }
    }

    if rebuilt_count > 0 || force_rebuild {
        let lock = get_dir_lock(dir_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(conn) = open_db(dir_path, directory_label) {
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

    let (records, db_size_bytes) = list_folder_fast(dir_path, directory_label, max_edge)?;
    Ok((records, db_size_bytes, rebuilt_count))
}

/// Ultra-fast cached BLOB-only read for the binary custom protocol (`pdimg://`).
/// Reuses the pooled read-only SQLite connection and compiled statement (`prepare_cached`),
/// selects only the requested image BLOB (never parsing EXIF JSON), and skips per-file SMB
/// `stat()` calls when `expected_size` / `expected_mtime` come from `list_folder_photos`.
pub fn lookup_cached_blob_fast(
    dir_path: &Path,
    file_name: &str,
    variant: &str,
    max_edge: u32,
    expected_size: Option<u64>,
    expected_mtime: Option<i64>,
) -> Option<Vec<u8>> {
    let conn_arc = get_readonly_conn(dir_path)?;
    let sql = if variant == "small" {
        "SELECT thumb_small, file_size, modified_at, cache_max_edge, exif_json FROM images WHERE file_name = ?1"
    } else {
        "SELECT thumb_view, file_size, modified_at, cache_max_edge, exif_json FROM images WHERE file_name = ?1"
    };

    let mut failed = false;
    let result = {
        let conn = conn_arc.lock().unwrap_or_else(|e| e.into_inner());
        let query_res = conn.prepare_cached(sql).and_then(|mut stmt| {
            stmt.query_row(params![file_name], |row| {
                let blob: Option<Vec<u8>> = row.get(0)?;
                let c_size: i64 = row.get(1)?;
                let c_mtime: i64 = row.get(2)?;
                let c_edge: u32 = row.get(3)?;
                let exif_str: String = row.get(4)?;
                Ok((blob, c_size as u64, c_mtime, c_edge, exif_str))
            })
            .optional()
        });

        match query_res {
            Ok(Some((Some(blob), c_size, c_mtime, c_edge, exif_str))) => {
                if blob.is_empty() || needs_orientation_rebake_json(&exif_str) {
                    None
                } else if variant != "small" && c_edge != max_edge {
                    None
                } else if let (Some(es), Some(em)) = (expected_size, expected_mtime) {
                    if c_size == es && c_mtime == em {
                        Some(blob)
                    } else {
                        None
                    }
                } else {
                    Some(blob)
                }
            }
            Ok(_) => None,
            Err(_) => {
                failed = true;
                None
            }
        }
    };

    if failed {
        invalidate_readonly_conn(dir_path);
    }
    result
}

/// Returns `(file_size, modified_at, cache_max_edge, has_both_blobs)` for every row in `dir_path`'s
/// `image_cache.db` without pulling any JPEG BLOB bytes over disk/SMB.
pub fn get_cached_fresh_map(dir_path: &Path) -> HashMap<String, (u64, i64, u32, bool)> {
    let mut map = HashMap::new();
    let Some(conn_arc) = get_readonly_conn(dir_path) else {
        return map;
    };

    let mut failed = false;
    {
        let conn = conn_arc.lock().unwrap_or_else(|e| e.into_inner());
        let res = conn
            .prepare_cached(
                "SELECT file_name, file_size, modified_at, cache_max_edge,
                        (thumb_small IS NOT NULL AND length(thumb_small) > 0
                         AND thumb_view IS NOT NULL AND length(thumb_view) > 0),
                        exif_json
                 FROM images",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |row| {
                    let has_blobs: bool = row.get(4)?;
                    let exif_str: String = row.get(5)?;
                    let fresh_blobs = has_blobs && !needs_orientation_rebake_json(&exif_str);
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)?,
                        row.get::<_, u32>(3)?,
                        fresh_blobs,
                    ))
                })?;
                for r in rows.flatten() {
                    map.insert(r.0, (r.1, r.2, r.3, r.4));
                }
                Ok(())
            });
        if res.is_err() {
            failed = true;
        }
    }

    if failed {
        invalidate_readonly_conn(dir_path);
    }
    map
}

/// Fast read-only cache check (zero image decoding, zero SMB write locks).
pub fn lookup_cached_thumbnail_and_meta(
    dir_path: &Path,
    file_name: &str,
    fsize: u64,
    mtime: i64,
    variant: &str,
    max_edge: u32,
) -> Option<(Vec<u8>, CachedImageRecord)> {
    let conn_arc = get_readonly_conn(dir_path)?;
    let sql = if variant == "small" {
        "SELECT thumb_small, cache_max_edge, file_size, modified_at, rating, width, height, date_taken, exif_json, updated_at
         FROM images WHERE file_name = ?1"
    } else {
        "SELECT thumb_view, cache_max_edge, file_size, modified_at, rating, width, height, date_taken, exif_json, updated_at
         FROM images WHERE file_name = ?1"
    };

    let mut failed = false;
    let row_opt = {
        let conn = conn_arc.lock().unwrap_or_else(|e| e.into_inner());
        match conn.prepare_cached(sql).and_then(|mut stmt| {
            stmt.query_row(params![file_name], |row| {
                let blob: Option<Vec<u8>> = row.get(0)?;
                let c_edge: u32 = row.get(1)?;
                let c_size: i64 = row.get(2)?;
                let c_mtime: i64 = row.get(3)?;
                let rating_val: i64 = row.get(4)?;
                let width: u32 = row.get(5)?;
                let height: u32 = row.get(6)?;
                let date_taken: String = row.get(7)?;
                let exif_str: String = row.get(8)?;
                let updated_at: i64 = row.get(9)?;
                Ok((
                    blob, c_edge, c_size, c_mtime, rating_val, width, height, date_taken, exif_str,
                    updated_at,
                ))
            })
            .optional()
        }) {
            Ok(opt) => opt,
            Err(_) => {
                failed = true;
                None
            }
        }
    };

    if failed {
        invalidate_readonly_conn(dir_path);
        return None;
    }

    if let Some((Some(blob), c_edge, c_size, c_mtime, r, w, h, dt, exif_str, updated_at)) = row_opt {
        if !blob.is_empty()
            && c_size as u64 == fsize
            && c_mtime == mtime
            && (variant == "small" || c_edge == max_edge)
        {
            let exif: ExifMetadata = serde_json::from_str(&exif_str).unwrap_or(ExifMetadata {
                rating: r as u8,
                ..Default::default()
            });
            if needs_orientation_rebake(&exif) {
                return None;
            }
            let rec = CachedImageRecord {
                file_name: file_name.to_string(),
                file_size: fsize,
                modified_at: mtime,
                rating: r as u8,
                width: w,
                height: h,
                date_taken: dt,
                exif,
                cache_max_edge: c_edge,
                updated_at,
            };
            return Some((blob, rec));
        }
    }
    None
}

/// Decodes already-read bytes in memory (no second SMB read), resizes small + view previews,
/// and best-effort persists them into `image_cache.db`.
#[allow(clippy::too_many_arguments)]
pub fn encode_and_store_from_bytes(
    dir_path: &Path,
    directory_label: &str,
    file_name: &str,
    bytes: &[u8],
    file_size: u64,
    modified_at: i64,
    mut exif: ExifMetadata,
    max_edge: u32,
    quality: u8,
) -> Result<(CachedImageRecord, Vec<u8>, Vec<u8>), String> {
    let raw_img = image::load_from_memory(bytes).map_err(|e| format!("Image decode failed: {e}"))?;
    let img = apply_exif_orientation(raw_img, exif.orientation);
    exif.orientation_baked = true;
    let (width, height) = (img.width(), img.height());
    let thumb_small = encode_resized_jpeg(&img, SMALL_THUMB_MAX_EDGE, SMALL_THUMB_QUALITY)?;
    let thumb_view = encode_resized_jpeg(&img, max_edge, quality)?;

    let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(modified_at)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default()
    });
    let updated_at = now_ms();

    let rec = CachedImageRecord {
        file_name: file_name.to_string(),
        file_size,
        modified_at,
        rating: exif.rating,
        width,
        height,
        date_taken,
        exif,
        cache_max_edge: max_edge,
        updated_at,
    };

    let exif_json = serde_json::to_string(&rec.exif).unwrap_or_else(|_| "{}".into());

    // Single-transaction write on pooled write connection (avoids 3 SMB journal cycles/photo).
    // Propagate errors so the background scanner and diagnostic log see real write failures.
    with_write_conn(dir_path, directory_label, |conn| {
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed starting transaction: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO images (
               file_name, file_size, modified_at, rating, width, height,
               date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                rec.file_name,
                rec.file_size as i64,
                rec.modified_at,
                rec.rating as i64,
                rec.width,
                rec.height,
                rec.date_taken,
                exif_json,
                &thumb_small,
                &thumb_view,
                max_edge,
                rec.updated_at
            ],
        )
        .map_err(|e| format!("Failed inserting cache row: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
            params![rec.updated_at.to_string()],
        )
        .map_err(|e| format!("Failed updating last_synced_at: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('target_max_edge', ?1)",
            params![max_edge.to_string()],
        )
        .map_err(|e| format!("Failed updating target_max_edge: {e}"))?;
        tx.commit()
            .map_err(|e| format!("Failed committing cache transaction: {e}"))?;
        Ok(())
    })?;

    Ok((rec, thumb_small, thumb_view))
}

/// On-demand cached blob lookup & lazy generation returning BOTH image bytes and metadata.
/// Decodes outside the DB lock so multiple thumbnails stream smoothly.
pub fn get_cached_thumbnail_and_meta(
    dir_path: &Path,
    directory_label: &str,
    file_name: &str,
    variant: &str,
    max_edge: u32,
    quality: u8,
) -> Result<(Vec<u8>, CachedImageRecord), String> {
    let full_path = dir_path.join(file_name);
    if !full_path.exists() {
        return Err(format!("File not found: {file_name}"));
    }

    let meta = fs::metadata(&full_path).map_err(|e| format!("Stat failed: {e}"))?;
    let fsize = meta.len();
    let mtime = metadata_mtime_ms(&meta);

    if let Some(hit) = lookup_cached_thumbnail_and_meta(dir_path, file_name, fsize, mtime, variant, max_edge) {
        return Ok(hit);
    }

    // Cache miss: decode & resize outside DB lock
    let (rec, ts, tv) = generate_entry_data(&full_path, file_name, max_edge, quality)?;
    let exif_json = serde_json::to_string(&rec.exif).unwrap_or_else(|_| "{}".into());

    // Best-effort write into per-directory image_cache.db (if share is writable)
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
                    rec.file_name,
                    rec.file_size as i64,
                    rec.modified_at,
                    rec.rating as i64,
                    rec.width,
                    rec.height,
                    rec.date_taken,
                    exif_json,
                    &ts,
                    &tv,
                    max_edge,
                    rec.updated_at
                ],
            );
            let _ = conn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
                params![rec.updated_at.to_string()],
            );
            let _ = conn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES('target_max_edge', ?1)",
                params![max_edge.to_string()],
            );
        }
    }

    let chosen = if variant == "small" { ts } else { tv };
    Ok((chosen, rec))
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
    let mtime = metadata_mtime_ms(&meta);

    let lock = get_dir_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let conn = open_db(dir_path, directory_label)?;
    // Preserve `orientation_baked` from the existing cache row when orientation is unchanged
    // so rating a portrait photo does not trigger an unnecessary thumbnail re-encode.
    let mut exif_to_store = updated_exif.clone();
    if let Ok(Some(existing_exif_str)) = conn
        .query_row(
            "SELECT exif_json FROM images WHERE file_name = ?1",
            params![file_name],
            |row| row.get::<_, String>(0),
        )
        .optional()
    {
        if let Ok(existing_exif) = serde_json::from_str::<ExifMetadata>(&existing_exif_str) {
            if existing_exif.orientation_baked
                && existing_exif.orientation == exif_to_store.orientation
            {
                exif_to_store.orientation_baked = true;
            }
        }
    }
    let exif_json = serde_json::to_string(&exif_to_store).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "UPDATE images SET rating = ?1, exif_json = ?2, file_size = ?3, modified_at = ?4, updated_at = ?5 WHERE file_name = ?6",
        params![
            exif_to_store.rating as i64,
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

/// Removes cache rows whose files no longer exist on disk (e.g., after a bulk rename script).
/// Fast single-pass reconciliation with zero image decoding over SMB.
pub fn prune_missing_cache_entries(dir_path: &Path, directory_label: &str) -> Result<usize, String> {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    if !db_path.exists() {
        return Ok(0);
    }
    let disk_set: HashSet<String> = list_image_files_on_disk(dir_path).into_iter().collect();
    let pruned = with_write_conn(dir_path, directory_label, |conn| {
        let mut stale = Vec::new();
        {
            let mut stmt = conn
                .prepare("SELECT file_name FROM images")
                .map_err(|e| format!("Query failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("Query map failed: {e}"))?;
            for name in rows.flatten() {
                if !disk_set.contains(&name) {
                    stale.push(name);
                }
            }
        }
        if stale.is_empty() {
            return Ok(0usize);
        }
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed starting prune transaction: {e}"))?;
        for name in &stale {
            let _ = tx.execute("DELETE FROM images WHERE file_name = ?1", params![name]);
        }
        let _ = tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?1)",
            params![now_ms().to_string()],
        );
        tx.commit()
            .map_err(|e| format!("Failed committing prune transaction: {e}"))?;
        Ok(stale.len())
    })?;
    if pruned > 0 {
        invalidate_readonly_conn(dir_path);
    }
    Ok(pruned)
}

pub fn get_directory_cache_stats(
    dir_path: &Path,
    directory_label: &str,
    target_max_edge: u32,
) -> DirectoryCacheStats {
    let db_path = dir_path.join(CACHE_DB_FILENAME);
    let disk_entries = list_image_entries_fast(dir_path);

    if !db_path.exists() {
        return DirectoryCacheStats {
            folder: directory_label.to_string(),
            db_exists: false,
            db_size_bytes: 0,
            indexed_count: 0,
            disk_photo_count: disk_entries.len(),
            stale_count: disk_entries.len(),
            cache_max_edge: None,
            target_max_edge,
            last_synced_at: None,
        };
    }

    let db_size_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let Some(conn) = open_db_readonly_if_exists(dir_path) else {
        return DirectoryCacheStats {
            folder: directory_label.to_string(),
            db_exists: true,
            db_size_bytes,
            indexed_count: 0,
            disk_photo_count: disk_entries.len(),
            stale_count: disk_entries.len(),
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
    let disk_set: HashSet<&String> = disk_entries.iter().map(|e| &e.0).collect();
    for (f, fsize, mtime) in &disk_entries {
        match existing.get(f) {
            Some(&(cs, cm, ce)) if cs == *fsize && cm == *mtime && ce == target_max_edge => {}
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
        disk_photo_count: disk_entries.len(),
        stale_count,
        cache_max_edge,
        target_max_edge,
        last_synced_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;

    fn sample_jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, image::Rgb([40, 120, 200]));
        let dyn_img = DynamicImage::ImageRgb8(img);
        let mut cursor = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode sample jpeg");
        cursor.into_inner()
    }

    #[test]
    fn supported_image_names_and_unc_detection() {
        assert!(is_supported_image_name("IMG_0001.JPG"));
        assert!(is_supported_image_name("photo.jpeg"));
        assert!(is_supported_image_name("diagram.png"));
        assert!(is_supported_image_name("banner.WebP"));
        assert!(!is_supported_image_name(".hidden.jpg"));
        assert!(!is_supported_image_name("notes.txt"));
        assert!(!is_supported_image_name("image_cache.db"));

        assert!(is_unc_path(Path::new(r"\\taycan\Photos\2026")));
        assert!(is_unc_path(Path::new("//taycan/Photos/2026")));
        assert!(!is_unc_path(Path::new(r"C:\Photos\2026")));
        assert!(!is_unc_path(Path::new("/tmp/photos")));
    }

    #[test]
    fn encode_resized_jpeg_caps_max_edge_without_upscaling() {
        let big = DynamicImage::ImageRgb8(RgbImage::new(800, 400));
        let resized_bytes = encode_resized_jpeg(&big, 360, 80).expect("resize big");
        assert!(resized_bytes.starts_with(&[0xff, 0xd8]));
        let decoded = image::load_from_memory(&resized_bytes).expect("decode resized");
        assert_eq!(decoded.width(), 360);
        assert_eq!(decoded.height(), 180);

        let small = DynamicImage::ImageRgb8(RgbImage::new(120, 80));
        let kept_bytes = encode_resized_jpeg(&small, 360, 80).expect("keep small");
        let kept = image::load_from_memory(&kept_bytes).expect("decode small");
        assert_eq!(kept.width(), 120);
        assert_eq!(kept.height(), 80);
    }

    #[test]
    fn cache_job_guard_deduplicates_until_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("dedupe.jpg");

        let g1 = try_claim_cache_job(&target);
        assert!(g1.is_some());
        assert!(try_claim_cache_job(&target).is_none());

        drop(g1);
        assert!(try_claim_cache_job(&target).is_some());
    }

    #[test]
    fn pooled_blob_lookup_store_update_and_remove() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_name = "test.jpg";
        let full_path = dir.path().join(file_name);
        let bytes = sample_jpeg_bytes(640, 480);
        fs::write(&full_path, &bytes).expect("write image");
        let meta = fs::metadata(&full_path).expect("stat");
        let fsize = meta.len();
        let mtime = metadata_mtime_ms(&meta);

        let exif = ExifMetadata {
            rating: 3,
            rating_percent: 50,
            make: Some("Sony".into()),
            ..Default::default()
        };

        let (rec, thumb_small, thumb_view) = encode_and_store_from_bytes(
            dir.path(),
            "test_dir",
            file_name,
            &bytes,
            fsize,
            mtime,
            exif,
            1600,
            85,
        )
        .expect("store cache");

        assert_eq!(rec.width, 640);
        assert_eq!(rec.height, 480);
        assert_eq!(rec.rating, 3);

        // Fast BLOB-only hits (matching size/mtime)
        let small_hit = lookup_cached_blob_fast(
            dir.path(),
            file_name,
            "small",
            1600,
            Some(fsize),
            Some(mtime),
        );
        assert_eq!(small_hit.as_deref(), Some(thumb_small.as_slice()));

        let view_hit = lookup_cached_blob_fast(
            dir.path(),
            file_name,
            "view",
            1600,
            Some(fsize),
            Some(mtime),
        );
        assert_eq!(view_hit.as_deref(), Some(thumb_view.as_slice()));

        // Mismatched size/mtime or max_edge invalidates hit
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "view", 1600, Some(fsize + 1), Some(mtime)).is_none());
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "view", 1920, Some(fsize), Some(mtime)).is_none());
        // `small` ignores view max_edge
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "small", 1920, Some(fsize), Some(mtime)).is_some());

        // list_folder_fast hydrates from SQLite
        let (rows, db_size) = list_folder_fast(dir.path(), "test_dir", 1600).expect("list fast");
        assert!(db_size > 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rating, 3);
        assert_eq!(rows[0].width, 640);
        assert_eq!(rows[0].exif.make.as_deref(), Some("Sony"));

        // update_cache_rating persists cleanly
        let updated_exif = ExifMetadata {
            rating: 5,
            rating_percent: 99,
            ..Default::default()
        };
        update_cache_rating(dir.path(), "test_dir", file_name, &updated_exif).expect("update rating");
        let (rows_after, _) = list_folder_fast(dir.path(), "test_dir", 1600).expect("list after rating");
        assert_eq!(rows_after[0].rating, 5);

        // stats reflect fresh single entry
        let stats = get_directory_cache_stats(dir.path(), "test_dir", 1600);
        assert!(stats.db_exists);
        assert_eq!(stats.indexed_count, 1);
        assert_eq!(stats.disk_photo_count, 1);
        assert_eq!(stats.stale_count, 0);

        // remove_cache_entry deletes row
        remove_cache_entry(dir.path(), "test_dir", file_name).expect("remove entry");
        let stats_after = get_directory_cache_stats(dir.path(), "test_dir", 1600);
        assert_eq!(stats_after.indexed_count, 0);
        assert_eq!(stats_after.stale_count, 1);

        invalidate_readonly_conn(dir.path());
    }

    #[test]
    fn sync_directory_cache_rebuilds_from_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let full_path = dir.path().join("rebuild.jpg");
        fs::write(&full_path, sample_jpeg_bytes(400, 300)).expect("write image");

        let (records, db_size, rebuilt) =
            sync_directory_cache(dir.path(), "rebuild_dir", 1280, 82, true).expect("sync rebuild");
        assert_eq!(rebuilt, 1);
        assert!(db_size > 0);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].width, 400);
        assert_eq!(records[0].height, 300);

        // Second non-forced sync skips already-fresh files
        let (_, _, rebuilt_again) =
            sync_directory_cache(dir.path(), "rebuild_dir", 1280, 82, false).expect("sync noop");
        assert_eq!(rebuilt_again, 0);

        invalidate_readonly_conn(dir.path());
    }

    #[test]
    fn cache_size_budget_fits_thousand_photo_directory() {
        // 512 MiB fits ~1,000 cached 1600px JPEGs (~250–500 KB each) in RAM without thrashing.
        assert!(READONLY_CACHE_SIZE_KB >= 524_288);
        assert!(READONLY_MMAP_BYTES >= 536_870_912);
        assert!(WRITE_CACHE_SIZE_KB >= 131_072);
    }

    #[test]
    fn encode_slot_limits_concurrency_deterministically() {
        static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let s1 = try_claim_slot_from(&TEST_COUNTER, 1);
        assert!(s1.is_some());
        assert!(try_claim_slot_from(&TEST_COUNTER, 1).is_none());
        drop(s1);
        assert!(try_claim_slot_from(&TEST_COUNTER, 1).is_some());
    }

    #[test]
    fn foreground_activity_marks_scanner_busy() {
        record_foreground_activity();
        assert!(is_foreground_busy(60_000));
    }

    #[test]
    fn pooled_write_conn_persists_across_multiple_images_and_invalidates() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..3 {
            let name = format!("batch_{i}.jpg");
            let full = dir.path().join(&name);
            let bytes = sample_jpeg_bytes(320, 240);
            fs::write(&full, &bytes).expect("write image");
            let meta = fs::metadata(&full).expect("stat");
            encode_and_store_from_bytes(
                dir.path(),
                "batch_dir",
                &name,
                &bytes,
                meta.len(),
                metadata_mtime_ms(&meta),
                ExifMetadata::default(),
                1600,
                85,
            )
            .expect("store image");
        }

        let (rows, _) = list_folder_fast(dir.path(), "batch_dir", 1600).expect("list batch");
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.updated_at > 0));

        invalidate_readonly_conn(dir.path());
    }

    #[test]
    fn apply_exif_orientation_rotates_and_flips_pixels() {
        let mut buf = image::RgbImage::new(4, 2);
        buf.put_pixel(0, 0, image::Rgb([255, 0, 0])); // top-left = red
        buf.put_pixel(3, 1, image::Rgb([0, 0, 255])); // bottom-right = blue
        let src = DynamicImage::ImageRgb8(buf);

        // Orientation 1 / None: unchanged
        let o1 = apply_exif_orientation(src.clone(), Some(1)).to_rgb8();
        assert_eq!(o1.dimensions(), (4, 2));
        assert_eq!(*o1.get_pixel(0, 0), image::Rgb([255, 0, 0]));

        // Orientation 3: rotate 180
        let o3 = apply_exif_orientation(src.clone(), Some(3)).to_rgb8();
        assert_eq!(o3.dimensions(), (4, 2));
        assert_eq!(*o3.get_pixel(0, 0), image::Rgb([0, 0, 255]));
        assert_eq!(*o3.get_pixel(3, 1), image::Rgb([255, 0, 0]));

        // Orientation 6: rotate 90 CW (swaps dimensions 4x2 -> 2x4; top-left moves to top-right)
        let o6 = apply_exif_orientation(src.clone(), Some(6)).to_rgb8();
        assert_eq!(o6.dimensions(), (2, 4));
        assert_eq!(*o6.get_pixel(1, 0), image::Rgb([255, 0, 0]));

        // Orientation 8: rotate 270 CW / 90 CCW (top-left moves to bottom-left)
        let o8 = apply_exif_orientation(src.clone(), Some(8)).to_rgb8();
        assert_eq!(o8.dimensions(), (2, 4));
        assert_eq!(*o8.get_pixel(0, 3), image::Rgb([255, 0, 0]));

        // Orientation 5 & 7 swap dimensions too
        assert_eq!(apply_exif_orientation(src.clone(), Some(5)).to_rgb8().dimensions(), (2, 4));
        assert_eq!(apply_exif_orientation(src, Some(7)).to_rgb8().dimensions(), (2, 4));
    }

    #[test]
    fn legacy_sideways_cache_row_is_invalidated_and_rebaked_upright() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_name = "sideways.jpg";
        let full_path = dir.path().join(file_name);
        let bytes = sample_jpeg_bytes(400, 200);
        fs::write(&full_path, &bytes).expect("write image");
        let meta = fs::metadata(&full_path).expect("stat");
        let fsize = meta.len();
        let mtime = metadata_mtime_ms(&meta);

        // Simulate a legacy cache row written before orientation baking existed
        let legacy_exif = ExifMetadata {
            orientation: Some(6),
            orientation_baked: false,
            ..Default::default()
        };
        assert!(needs_orientation_rebake(&legacy_exif));
        let legacy_json = serde_json::to_string(&legacy_exif).expect("serialize");
        assert!(needs_orientation_rebake_json(&legacy_json));

        {
            let lock = get_dir_lock(dir.path());
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let conn = open_db(dir.path(), "orient_dir").expect("open db");
            conn.execute(
                "INSERT OR REPLACE INTO images (
                   file_name, file_size, modified_at, rating, width, height,
                   date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
                 ) VALUES (?1, ?2, ?3, 0, 400, 200, '', ?4, ?5, ?5, 1600, 12345)",
                params![file_name, fsize as i64, mtime, legacy_json, &bytes],
            )
            .expect("insert legacy row");
        }

        // All read paths treat legacy sideways rows as stale so they auto-refresh upright
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "view", 1600, Some(fsize), Some(mtime)).is_none());
        let (rows, _) = list_folder_fast(dir.path(), "orient_dir", 1600).expect("list fast");
        assert_eq!(rows[0].updated_at, 0);
        let fresh_map = get_cached_fresh_map(dir.path());
        assert_eq!(fresh_map.get(file_name).map(|v| v.3), Some(false));

        // Re-encoding bakes orientation 6 (400x200 -> 200x400) and marks orientation_baked = true
        let (rec, _, _) = encode_and_store_from_bytes(
            dir.path(),
            "orient_dir",
            file_name,
            &bytes,
            fsize,
            mtime,
            legacy_exif,
            1600,
            85,
        )
        .expect("rebake");
        assert_eq!(rec.width, 200);
        assert_eq!(rec.height, 400);
        assert!(rec.exif.orientation_baked);

        // Now fast lookup succeeds and scanner considers it fresh
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "view", 1600, Some(fsize), Some(mtime)).is_some());
        let fresh_after = get_cached_fresh_map(dir.path());
        assert_eq!(fresh_after.get(file_name).map(|v| v.3), Some(true));

        // Rating update preserves orientation_baked so it doesn't force another re-decode
        let rated_exif = ExifMetadata {
            rating: 4,
            rating_percent: 75,
            orientation: Some(6),
            orientation_baked: false,
            ..Default::default()
        };
        update_cache_rating(dir.path(), "orient_dir", file_name, &rated_exif).expect("update rating");
        assert!(lookup_cached_blob_fast(dir.path(), file_name, "view", 1600, Some(fsize), Some(mtime)).is_some());

        invalidate_readonly_conn(dir.path());
    }

    #[test]
    fn list_folder_fast_skips_sqlite_when_db_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("only.jpg"), sample_jpeg_bytes(100, 100)).expect("write");
        let (rows, db_size) = list_folder_fast(dir.path(), "uncached", 1600).expect("list");
        assert_eq!(db_size, 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].updated_at, 0);
        assert!(!dir.path().join(CACHE_DB_FILENAME).exists());
    }
}
