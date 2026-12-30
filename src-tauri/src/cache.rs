// SPDX-License-Identifier: GPL-2.0-only
// Custom high-speed two-section binary cache (`photodigest.cache`) + in-memory active folder store.
// Replaces SQLite so opening, browsing, filtering, rating, renaming, and marking deletes on
// 500–1,000+ photo folders over local SSDs or SMB/NAS shares run purely in memory with zero
// database lock or journal-file churn.
//
// File layout (`photodigest.cache`, little-endian):
//   [0..72]  Header (magic b"PDCACHE\0", version=1, flags, target_max_edge, entry_count,
//                    meta_offset, meta_len, thumb_offset, thumb_len, view_offset, view_len)
//   [meta]   UTF-8 JSON array of DiskCacheEntryMeta (~100–250 KB for 500 photos)
//   [thumbs] Contiguous raw JPEG bytes for all 360px grid thumbnails (~8–10 MB for 500 photos)
//   [views]  Contiguous raw JPEG bytes for all viewing previews (~125–175 MB for 500 photos)
//
// Opening a cached folder reads only Header + Meta + Thumbs sequentially so every grid icon
// renders immediately, then streams Views into RAM in the background. Uncached folders return
// blank placeholders immediately and populate thumbnails in parallel across multiple CPU cores.

use crate::exif::{read_exif_metadata_from_bytes, ExifMetadata};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CACHE_DB_FILENAME: &str = "photodigest.cache";
const CACHE_TMP_FILENAME: &str = "photodigest.cache.tmp";
const CACHE_MAGIC: &[u8; 8] = b"PDCACHE\0";
const CACHE_VERSION: u32 = 1;
const HEADER_SIZE: usize = 72;

const SMALL_THUMB_MAX_EDGE: u32 = 360;
const SMALL_THUMB_QUALITY: u8 = 78;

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

/// Parallel worker count scaled to host CPU cores (2..=16) so uncached folders
/// saturate both CPU decode and SMB/network read pipelining instead of stalling.
pub fn recommended_worker_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1).clamp(2, 16))
        .unwrap_or(8)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedImageRecord {
    /// Stable on-disk filename (`original_file_name`) used as the record key.
    pub file_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_file_name: Option<String>,
    pub file_size: u64,
    pub modified_at: i64,
    /// Effective rating shown in UI/filtering (`pending_rating.unwrap_or(committed_rating)`).
    pub rating: u8,
    #[serde(default)]
    pub committed_rating: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rating: Option<u8>,
    #[serde(default)]
    pub pending_delete: bool,
    pub width: u32,
    pub height: u32,
    pub date_taken: String,
    pub exif: ExifMetadata,
    pub cache_max_edge: u32,
    pub updated_at: i64,
    #[serde(default)]
    pub has_thumb: bool,
    #[serde(default)]
    pub has_view: bool,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskCacheEntryMeta {
    original_file_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_file_name: Option<String>,
    file_size: u64,
    modified_at: i64,
    rating: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_rating: Option<u8>,
    #[serde(default)]
    pending_delete: bool,
    width: u32,
    height: u32,
    date_taken: String,
    exif: ExifMetadata,
    cache_max_edge: u32,
    updated_at: i64,
    thumb_offset: u64,
    thumb_len: u32,
    view_offset: u64,
    view_len: u32,
}

#[derive(Debug, Clone)]
pub struct FolderEntry {
    pub original_file_name: String,
    pub pending_file_name: Option<String>,
    pub file_size: u64,
    pub modified_at: i64,
    pub rating: u8,
    pub pending_rating: Option<u8>,
    pub pending_delete: bool,
    pub width: u32,
    pub height: u32,
    pub date_taken: String,
    pub exif: ExifMetadata,
    pub cache_max_edge: u32,
    pub updated_at: i64,
    pub thumb_small: Option<Vec<u8>>,
    pub thumb_view: Option<Vec<u8>>,
}

impl FolderEntry {
    pub fn placeholder(file_name: String, file_size: u64, modified_at: i64, max_edge: u32) -> Self {
        let date_taken = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(modified_at)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default();
        Self {
            original_file_name: file_name,
            pending_file_name: None,
            file_size,
            modified_at,
            rating: 0,
            pending_rating: None,
            pending_delete: false,
            width: 0,
            height: 0,
            date_taken,
            exif: ExifMetadata::default(),
            cache_max_edge: max_edge,
            updated_at: 0,
            thumb_small: None,
            thumb_view: None,
        }
    }

    pub fn effective_rating(&self) -> u8 {
        self.pending_rating.unwrap_or(self.rating)
    }

    pub fn effective_name(&self) -> &str {
        self.pending_file_name.as_deref().unwrap_or(&self.original_file_name)
    }

    pub fn is_pending_edit(&self) -> bool {
        self.pending_delete || self.pending_rating.is_some() || self.pending_file_name.is_some()
    }

    pub fn to_record(&self) -> CachedImageRecord {
        let eff_rating = self.effective_rating();
        let mut exif = self.exif.clone();
        if self.pending_rating.is_some() {
            exif.rating = eff_rating;
            exif.rating_percent = crate::exif::rating_to_percent(eff_rating);
        }
        CachedImageRecord {
            file_name: self.original_file_name.clone(),
            pending_file_name: self.pending_file_name.clone(),
            file_size: self.file_size,
            modified_at: self.modified_at,
            rating: eff_rating,
            committed_rating: self.rating,
            pending_rating: self.pending_rating,
            pending_delete: self.pending_delete,
            width: self.width,
            height: self.height,
            date_taken: self.date_taken.clone(),
            exif,
            cache_max_edge: self.cache_max_edge,
            updated_at: self.updated_at,
            has_thumb: self.thumb_small.as_ref().map(|b| !b.is_empty()).unwrap_or(false),
            has_view: self.thumb_view.as_ref().map(|b| !b.is_empty()).unwrap_or(false),
        }
    }
}

pub struct FolderSnapshot {
    pub records: Vec<CachedImageRecord>,
    pub total_in_folder: usize,
    pub db_size_bytes: u64,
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

#[derive(Debug, Clone)]
pub struct PendingEntryOp {
    pub original_file_name: String,
    pub pending_file_name: Option<String>,
    pub pending_rating: Option<u8>,
    pub pending_delete: bool,
}

struct ActiveFolderState {
    dir_path: PathBuf,
    rel_label: String,
    target_max_edge: u32,
    requested_max_edge: u32,
    generation: u64,
    change_rev: u64,
    db_size_bytes: u64,
    dirty_cache: bool,
    views_loaded: bool,
    indexing: bool,
    entries: Vec<FolderEntry>,
    index_by_name: HashMap<String, usize>,
}

impl ActiveFolderState {
    fn rebuild_index(&mut self) {
        self.index_by_name.clear();
        self.index_by_name.reserve(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            self.index_by_name.insert(e.original_file_name.clone(), i);
        }
    }

    fn sort_entries(&mut self) {
        self.entries.sort_by(|a, b| {
            a.original_file_name
                .to_ascii_lowercase()
                .cmp(&b.original_file_name.to_ascii_lowercase())
        });
        self.rebuild_index();
    }

    fn pending_counts(&self) -> (usize, usize, usize, usize) {
        let mut del = 0usize;
        let mut rate = 0usize;
        let mut ren = 0usize;
        for e in &self.entries {
            if e.pending_delete {
                del += 1;
            } else {
                if e.pending_rating.is_some() {
                    rate += 1;
                }
                if e.pending_file_name.is_some() {
                    ren += 1;
                }
            }
        }
        (del + rate + ren, del, rate, ren)
    }

    fn snapshot_all(&self) -> FolderSnapshot {
        let (pending_count, pending_delete_count, pending_rating_count, pending_rename_count) =
            self.pending_counts();
        let mut records = Vec::with_capacity(self.entries.len());
        let mut cached_count = 0usize;
        let mut rating_counts = [0usize; 6];
        let mut total_in_folder = 0usize;
        for e in &self.entries {
            if e.thumb_small.as_ref().map(|b| !b.is_empty()).unwrap_or(false) {
                cached_count += 1;
            }
            if !e.pending_delete {
                total_in_folder += 1;
                let r = e.effective_rating().min(5) as usize;
                rating_counts[r] += 1;
            }
            records.push(e.to_record());
        }
        FolderSnapshot {
            records,
            total_in_folder,
            db_size_bytes: self.db_size_bytes,
            cache_max_edge: self.target_max_edge,
            indexing: self.indexing,
            views_loaded: self.views_loaded,
            pending_count,
            pending_delete_count,
            pending_rating_count,
            pending_rename_count,
            cached_count,
            rating_counts,
        }
    }
}

static ACTIVE_FOLDER_GEN: AtomicU64 = AtomicU64::new(1);
static LAST_FOREGROUND_ACTIVITY_MS: AtomicI64 = AtomicI64::new(0);

fn active_folder() -> &'static RwLock<Option<ActiveFolderState>> {
    static STORE: OnceLock<RwLock<Option<ActiveFolderState>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(None))
}

fn dir_write_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_dir_write_lock(dir_path: &Path) -> Arc<Mutex<()>> {
    let mut map = dir_write_locks().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(dir_path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub fn record_foreground_activity() {
    LAST_FOREGROUND_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
}

pub fn is_foreground_busy(window_ms: i64) -> bool {
    let last = LAST_FOREGROUND_ACTIVITY_MS.load(Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    now_ms().saturating_sub(last) < window_ms
}

fn is_active_generation(generation: u64) -> bool {
    ACTIVE_FOLDER_GEN.load(Ordering::Acquire) == generation
}

pub fn is_active_folder_path(dir_path: &Path) -> bool {
    let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|s| s.dir_path == dir_path).unwrap_or(false)
}

/// Returns true while the currently open folder is still decoding thumbnails or streaming views,
/// so the background scanner yields SMB bandwidth and CPU cores to the foreground folder.
pub fn is_active_folder_indexing() -> bool {
    let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(|s| s.indexing || !s.views_loaded)
        .unwrap_or(false)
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

/// Single-pass directory read (uses cached Win32 FindNextFileW metadata on NTFS/SMB).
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

pub fn encode_resized_jpeg(img: &DynamicImage, max_edge: u32, quality: u8) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width(), img.height());
    let resized = if w > max_edge || h > max_edge {
        img.resize(max_edge, max_edge, FilterType::Triangle)
    } else {
        img.clone()
    };
    let rgb = resized.to_rgb8();
    let mut out = Vec::with_capacity(64 * 1024);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality.clamp(50, 98));
    encoder
        .encode(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(out)
}

fn encode_header(
    target_max_edge: u32,
    entry_count: u32,
    meta_offset: u64,
    meta_len: u64,
    thumb_offset: u64,
    thumb_len: u64,
    view_offset: u64,
    view_len: u64,
) -> [u8; HEADER_SIZE] {
    let mut h = [0u8; HEADER_SIZE];
    h[0..8].copy_from_slice(CACHE_MAGIC);
    h[8..12].copy_from_slice(&CACHE_VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&0u32.to_le_bytes());
    h[16..20].copy_from_slice(&target_max_edge.to_le_bytes());
    h[20..24].copy_from_slice(&entry_count.to_le_bytes());
    h[24..32].copy_from_slice(&meta_offset.to_le_bytes());
    h[32..40].copy_from_slice(&meta_len.to_le_bytes());
    h[40..48].copy_from_slice(&thumb_offset.to_le_bytes());
    h[48..56].copy_from_slice(&thumb_len.to_le_bytes());
    h[56..64].copy_from_slice(&view_offset.to_le_bytes());
    h[64..72].copy_from_slice(&view_len.to_le_bytes());
    h
}

#[derive(Debug, Clone)]
struct ParsedHeader {
    target_max_edge: u32,
    meta_offset: u64,
    meta_len: u64,
    thumb_offset: u64,
    thumb_len: u64,
    view_offset: u64,
    view_len: u64,
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn parse_and_validate_header(buf: &[u8; HEADER_SIZE], file_len: u64) -> Option<ParsedHeader> {
    if &buf[0..8] != CACHE_MAGIC {
        return None;
    }
    let version = read_u32_le(buf, 8);
    if version != CACHE_VERSION {
        return None;
    }
    let target_max_edge = read_u32_le(buf, 16);
    let meta_offset = read_u64_le(buf, 24);
    let meta_len = read_u64_le(buf, 32);
    let thumb_offset = read_u64_le(buf, 40);
    let thumb_len = read_u64_le(buf, 48);
    let view_offset = read_u64_le(buf, 56);
    let view_len = read_u64_le(buf, 64);

    if meta_offset < HEADER_SIZE as u64 {
        return None;
    }
    if meta_offset.checked_add(meta_len)? > file_len {
        return None;
    }
    if thumb_offset.checked_add(thumb_len)? > file_len {
        return None;
    }
    if view_offset.checked_add(view_len)? > file_len {
        return None;
    }

    Some(ParsedHeader {
        target_max_edge,
        meta_offset,
        meta_len,
        thumb_offset,
        thumb_len,
        view_offset,
        view_len,
    })
}

fn atomic_write_cache_entries(
    dir_path: &Path,
    target_max_edge: u32,
    entries: &[FolderEntry],
) -> Result<u64, String> {
    let lock = get_dir_write_lock(dir_path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let dest = dir_path.join(CACHE_DB_FILENAME);
    let tmp = dir_path.join(CACHE_TMP_FILENAME);

    let mut meta_list = Vec::with_capacity(entries.len());
    let mut thumb_cursor = 0u64;
    let mut view_cursor = 0u64;

    for e in entries {
        let t_len = e.thumb_small.as_ref().map(|b| b.len()).unwrap_or(0);
        let v_len = e.thumb_view.as_ref().map(|b| b.len()).unwrap_or(0);
        let t_len_u32 = u32::try_from(t_len).unwrap_or(0);
        let v_len_u32 = u32::try_from(v_len).unwrap_or(0);
        meta_list.push(DiskCacheEntryMeta {
            original_file_name: e.original_file_name.clone(),
            pending_file_name: e.pending_file_name.clone(),
            file_size: e.file_size,
            modified_at: e.modified_at,
            rating: e.rating,
            pending_rating: e.pending_rating,
            pending_delete: e.pending_delete,
            width: e.width,
            height: e.height,
            date_taken: e.date_taken.clone(),
            exif: e.exif.clone(),
            cache_max_edge: e.cache_max_edge,
            updated_at: e.updated_at,
            thumb_offset: thumb_cursor,
            thumb_len: t_len_u32,
            view_offset: view_cursor,
            view_len: v_len_u32,
        });
        thumb_cursor = thumb_cursor.saturating_add(t_len_u32 as u64);
        view_cursor = view_cursor.saturating_add(v_len_u32 as u64);
    }

    let meta_bytes = serde_json::to_vec(&meta_list)
        .map_err(|e| format!("Failed serializing cache metadata: {e}"))?;
    let meta_offset = HEADER_SIZE as u64;
    let meta_len = meta_bytes.len() as u64;
    let thumb_offset = meta_offset + meta_len;
    let thumb_len = thumb_cursor;
    let view_offset = thumb_offset + thumb_len;
    let view_len = view_cursor;

    let header = encode_header(
        target_max_edge,
        meta_list.len() as u32,
        meta_offset,
        meta_len,
        thumb_offset,
        thumb_len,
        view_offset,
        view_len,
    );

    let t0 = Instant::now();
    let file = File::create(&tmp).map_err(|e| format!("Failed creating cache temp file: {e}"))?;
    let mut writer = BufWriter::with_capacity(4 * 1024 * 1024, file);

    let write_res: Result<(), String> = (|| {
        writer
            .write_all(&header)
            .map_err(|e| format!("Failed writing cache header: {e}"))?;
        writer
            .write_all(&meta_bytes)
            .map_err(|e| format!("Failed writing cache metadata: {e}"))?;
        for e in entries {
            if let Some(ref b) = e.thumb_small {
                if !b.is_empty() && u32::try_from(b.len()).is_ok() {
                    writer
                        .write_all(b)
                        .map_err(|err| format!("Failed writing thumbnail bytes: {err}"))?;
                }
            }
        }
        for e in entries {
            if let Some(ref b) = e.thumb_view {
                if !b.is_empty() && u32::try_from(b.len()).is_ok() {
                    writer
                        .write_all(b)
                        .map_err(|err| format!("Failed writing view bytes: {err}"))?;
                }
            }
        }
        writer
            .flush()
            .map_err(|e| format!("Failed flushing cache file: {e}"))?;
        Ok(())
    })();

    drop(writer);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    if fs::rename(&tmp, &dest).is_err() {
        let _ = fs::remove_file(&dest);
        if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("Failed replacing cache file: {e}"));
        }
    }

    let total_bytes = header.len() as u64 + meta_len + thumb_len + view_len;
    crate::perf_log::log_lazy("cache.write_atomic", || {
        format!(
            "dir={:?} entries={} bytes={} ms={}",
            dir_path,
            entries.len(),
            total_bytes,
            t0.elapsed().as_millis()
        )
    });
    Ok(total_bytes)
}

struct PartialLoadedCache {
    target_max_edge: u32,
    db_size_bytes: u64,
    view_section_offset: u64,
    view_section_len: u64,
    entries: Vec<FolderEntry>,
    view_slices: Vec<(String, u64, u32)>,
}

fn read_cache_meta_only(dir_path: &Path) -> Option<(ParsedHeader, u64, Vec<DiskCacheEntryMeta>)> {
    let cache_path = dir_path.join(CACHE_DB_FILENAME);
    let mut file = File::open(&cache_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < HEADER_SIZE as u64 {
        return None;
    }
    let mut hdr_buf = [0u8; HEADER_SIZE];
    file.read_exact(&mut hdr_buf).ok()?;
    let hdr = parse_and_validate_header(&hdr_buf, file_len)?;
    if hdr.meta_offset != HEADER_SIZE as u64 {
        file.seek(SeekFrom::Start(hdr.meta_offset)).ok()?;
    }
    let mut meta_buf = vec![0u8; hdr.meta_len as usize];
    file.read_exact(&mut meta_buf).ok()?;
    let metas: Vec<DiskCacheEntryMeta> = serde_json::from_slice(&meta_buf).ok()?;
    Some((hdr, file_len, metas))
}

fn read_cache_header_and_thumbs(dir_path: &Path) -> Option<PartialLoadedCache> {
    let t0 = Instant::now();
    let cache_path = dir_path.join(CACHE_DB_FILENAME);
    let mut file = File::open(&cache_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < HEADER_SIZE as u64 {
        return None;
    }
    let mut hdr_buf = [0u8; HEADER_SIZE];
    file.read_exact(&mut hdr_buf).ok()?;
    let hdr = parse_and_validate_header(&hdr_buf, file_len)?;

    if hdr.meta_offset != HEADER_SIZE as u64 {
        file.seek(SeekFrom::Start(hdr.meta_offset)).ok()?;
    }
    let mut meta_buf = vec![0u8; hdr.meta_len as usize];
    file.read_exact(&mut meta_buf).ok()?;
    let metas: Vec<DiskCacheEntryMeta> = serde_json::from_slice(&meta_buf).ok()?;

    if hdr.thumb_offset != hdr.meta_offset + hdr.meta_len {
        file.seek(SeekFrom::Start(hdr.thumb_offset)).ok()?;
    }
    let mut thumb_buf = vec![0u8; hdr.thumb_len as usize];
    if hdr.thumb_len > 0 {
        file.read_exact(&mut thumb_buf).ok()?;
    }

    let mut entries = Vec::with_capacity(metas.len());
    let mut view_slices = Vec::with_capacity(metas.len());

    for m in metas {
        let t_start = m.thumb_offset as usize;
        let t_end = t_start.saturating_add(m.thumb_len as usize);
        let thumb_small = if m.thumb_len > 0 && t_end <= thumb_buf.len() {
            Some(thumb_buf[t_start..t_end].to_vec())
        } else {
            None
        };
        if m.view_len > 0 {
            view_slices.push((m.original_file_name.clone(), m.view_offset, m.view_len));
        }
        entries.push(FolderEntry {
            original_file_name: m.original_file_name,
            pending_file_name: m.pending_file_name,
            file_size: m.file_size,
            modified_at: m.modified_at,
            rating: m.rating,
            pending_rating: m.pending_rating,
            pending_delete: m.pending_delete,
            width: m.width,
            height: m.height,
            date_taken: m.date_taken,
            exif: m.exif,
            cache_max_edge: m.cache_max_edge,
            updated_at: m.updated_at,
            thumb_small,
            thumb_view: None,
        });
    }

    crate::perf_log::log_lazy("cache.read_thumbs", || {
        format!(
            "dir={:?} entries={} thumb_bytes={} file_bytes={} ms={}",
            dir_path,
            entries.len(),
            hdr.thumb_len,
            file_len,
            t0.elapsed().as_millis()
        )
    });

    Some(PartialLoadedCache {
        target_max_edge: hdr.target_max_edge,
        db_size_bytes: file_len,
        view_section_offset: hdr.view_offset,
        view_section_len: hdr.view_len,
        entries,
        view_slices,
    })
}

/// Reads a single view preview directly from `photodigest.cache` on disk before the full
/// background view-section stream has completed.
pub fn read_single_view_from_disk(dir_path: &Path, file_name: &str) -> Option<Vec<u8>> {
    let (hdr, file_len, metas) = read_cache_meta_only(dir_path)?;
    let meta = metas.into_iter().find(|m| m.original_file_name == file_name)?;
    if meta.view_len == 0 || needs_orientation_rebake(&meta.exif) {
        return None;
    }
    let abs_off = hdr.view_offset.checked_add(meta.view_offset)?;
    let abs_end = abs_off.checked_add(meta.view_len as u64)?;
    if abs_end > file_len {
        return None;
    }
    let mut file = File::open(dir_path.join(CACHE_DB_FILENAME)).ok()?;
    file.seek(SeekFrom::Start(abs_off)).ok()?;
    let mut buf = vec![0u8; meta.view_len as usize];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_full_cache(dir_path: &Path) -> Option<(u32, u64, Vec<FolderEntry>)> {
    let partial = read_cache_header_and_thumbs(dir_path)?;
    let mut entries = partial.entries;
    if partial.view_section_len > 0 && !partial.view_slices.is_empty() {
        let mut file = File::open(dir_path.join(CACHE_DB_FILENAME)).ok()?;
        file.seek(SeekFrom::Start(partial.view_section_offset)).ok()?;
        let mut view_buf = vec![0u8; partial.view_section_len as usize];
        file.read_exact(&mut view_buf).ok()?;
        let mut map: HashMap<String, usize> = HashMap::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            map.insert(e.original_file_name.clone(), i);
        }
        for (name, off, len) in partial.view_slices {
            if let Some(&idx) = map.get(&name) {
                let s = off as usize;
                let e = s.saturating_add(len as usize);
                if e <= view_buf.len() {
                    entries[idx].thumb_view = Some(view_buf[s..e].to_vec());
                }
            }
        }
    }
    Some((partial.target_max_edge, partial.db_size_bytes, entries))
}

/// Decodes an image file from disk once, applies EXIF orientation, and encodes both small + view JPEGs.
fn decode_and_encode_entry(
    full_path: &Path,
    file_name: &str,
    fsize: u64,
    mtime: i64,
    max_edge: u32,
    quality: u8,
) -> Result<FolderEntry, String> {
    let bytes = fs::read(full_path).map_err(|e| format!("Read failed: {e}"))?;
    let mut exif = read_exif_metadata_from_bytes(full_path, &bytes);
    let raw_img = image::load_from_memory(&bytes).map_err(|e| format!("Decode failed: {e}"))?;
    let img = apply_exif_orientation(raw_img, exif.orientation);
    exif.orientation_baked = true;
    let (width, height) = (img.width(), img.height());
    let thumb_small = encode_resized_jpeg(&img, SMALL_THUMB_MAX_EDGE, SMALL_THUMB_QUALITY)?;
    let thumb_view = encode_resized_jpeg(&img, max_edge, quality)?;
    let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(mtime)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default()
    });
    let updated_at = now_ms();
    Ok(FolderEntry {
        original_file_name: file_name.to_string(),
        pending_file_name: None,
        file_size: fsize,
        modified_at: mtime,
        rating: exif.rating,
        pending_rating: None,
        pending_delete: false,
        width,
        height,
        date_taken,
        exif,
        cache_max_edge: max_edge,
        updated_at,
        thumb_small: Some(thumb_small),
        thumb_view: Some(thumb_view),
    })
}

/// Serializes the active folder (if dirty) outside the RwLock and writes `photodigest.cache` atomically.
pub fn flush_active_folder_if_dirty() {
    let prepared = {
        let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
        let Some(ref state) = *guard else {
            return;
        };
        if !state.dirty_cache || !state.views_loaded {
            return;
        }
        (
            state.generation,
            state.change_rev,
            state.dir_path.clone(),
            state.target_max_edge,
            state.entries.clone(),
        )
    };
    let (gen, rev, dir_path, target_max_edge, entries) = prepared;
    if let Ok(written_bytes) = atomic_write_cache_entries(&dir_path, target_max_edge, &entries) {
        let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut state) = *guard {
            if state.generation == gen {
                state.db_size_bytes = written_bytes;
                if state.change_rev == rev {
                    state.dirty_cache = false;
                }
            }
        }
    }
}

/// Flushes the active folder unconditionally if it matches `dir_path` (even if `views_loaded`
/// is forced by finishing a stream). Used by Apply Changes and folder switching.
pub fn flush_active_folder_force(dir_path: &Path) -> Result<u64, String> {
    // Wait briefly if views are still streaming from disk so we never write a cache missing views.
    for _ in 0..40 {
        let views_ready = {
            let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
            match *guard {
                Some(ref s) if s.dir_path == dir_path => s.views_loaded,
                _ => return Ok(0),
            }
        };
        if views_ready {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let prepared = {
        let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
        let Some(ref state) = *guard else {
            return Ok(0);
        };
        if state.dir_path != dir_path {
            return Ok(0);
        }
        if !state.views_loaded {
            // Avoid overwriting an existing view section with empty views if stream is still busy.
            return Err("Still loading previews from cache file — try again in a moment.".into());
        }
        (
            state.generation,
            state.change_rev,
            state.dir_path.clone(),
            state.target_max_edge,
            state.entries.clone(),
        )
    };
    let (gen, rev, path, target_max_edge, entries) = prepared;
    let written = atomic_write_cache_entries(&path, target_max_edge, &entries)?;
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut state) = *guard {
        if state.generation == gen {
            state.db_size_bytes = written;
            if state.change_rev == rev {
                state.dirty_cache = false;
            }
        }
    }
    Ok(written)
}

fn spawn_view_stream_thread(
    generation: u64,
    dir_path: PathBuf,
    view_section_offset: u64,
    view_section_len: u64,
    view_slices: Vec<(String, u64, u32)>,
) {
    thread::Builder::new()
        .name("photodigest-view-stream".into())
        .spawn(move || {
            if !is_active_generation(generation) {
                return;
            }
            let t0 = Instant::now();
            let read_res: Option<Vec<u8>> = (|| {
                let mut file = File::open(dir_path.join(CACHE_DB_FILENAME)).ok()?;
                file.seek(SeekFrom::Start(view_section_offset)).ok()?;
                let mut buf = vec![0u8; view_section_len as usize];
                file.read_exact(&mut buf).ok()?;
                Some(buf)
            })();

            if !is_active_generation(generation) {
                return;
            }

            let Some(view_buf) = read_res else {
                let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
                if let Some(ref mut state) = *guard {
                    if state.generation == generation {
                        state.views_loaded = true;
                    }
                }
                return;
            };

            let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut state) = *guard {
                if state.generation != generation {
                    return;
                }
                for (name, off, len) in view_slices {
                    if let Some(&idx) = state.index_by_name.get(&name) {
                        let entry = &mut state.entries[idx];
                        if entry.thumb_view.is_none() {
                            let s = off as usize;
                            let e = s.saturating_add(len as usize);
                            if e <= view_buf.len() {
                                entry.thumb_view = Some(view_buf[s..e].to_vec());
                            }
                        }
                    }
                }
                state.views_loaded = true;
            }
            drop(guard);

            crate::perf_log::log_lazy("cache.read_views", || {
                format!(
                    "dir={:?} view_bytes={} ms={}",
                    dir_path,
                    view_section_len,
                    t0.elapsed().as_millis()
                )
            });
        })
        .ok();
}

fn spawn_active_folder_indexer(
    generation: u64,
    dir_path: PathBuf,
    max_edge: u32,
    quality: u8,
    jobs: Vec<(String, u64, i64)>,
) {
    thread::Builder::new()
        .name("photodigest-folder-index".into())
        .spawn(move || {
            let t0 = Instant::now();
            let total = jobs.len();
            let worker_count = total.min(recommended_worker_count());
            let next_idx = AtomicUsize::new(0);
            let done_ok = AtomicUsize::new(0);
            let items = &jobs;
            let dir_ref = &dir_path;

            thread::scope(|scope| {
                for _ in 0..worker_count {
                    scope.spawn(|| loop {
                        if !is_active_generation(generation) {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some((file_name, fsize, mtime)) = items.get(idx) else {
                            break;
                        };
                        let full = dir_ref.join(file_name);
                        // Two-phase per photo: decode once, publish `thumb_small` + EXIF right away
                        // so grid tiles render immediately, then encode `thumb_view` for the viewer.
                        let decode_res = (|| -> Result<(DynamicImage, ExifMetadata, String, Vec<u8>), String> {
                            let bytes = fs::read(&full).map_err(|e| format!("Read failed: {e}"))?;
                            let mut exif = read_exif_metadata_from_bytes(&full, &bytes);
                            let raw_img = image::load_from_memory(&bytes)
                                .map_err(|e| format!("Decode failed: {e}"))?;
                            let img = apply_exif_orientation(raw_img, exif.orientation);
                            exif.orientation_baked = true;
                            let thumb_small =
                                encode_resized_jpeg(&img, SMALL_THUMB_MAX_EDGE, SMALL_THUMB_QUALITY)?;
                            let date_taken = exif.date_time_original.clone().unwrap_or_else(|| {
                                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*mtime)
                                    .map(|d| d.to_rfc3339())
                                    .unwrap_or_default()
                            });
                            Ok((img, exif, date_taken, thumb_small))
                        })();

                        match decode_res {
                            Ok((img, exif, date_taken, thumb_small)) => {
                                if !is_active_generation(generation) {
                                    break;
                                }
                                let (width, height) = (img.width(), img.height());
                                let updated_at = now_ms();
                                // Phase 1: publish small thumbnail immediately before encoding view!
                                {
                                    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
                                    if let Some(ref mut state) = *guard {
                                        if state.generation != generation {
                                            break;
                                        }
                                        if let Some(&pos) = state.index_by_name.get(file_name) {
                                            let slot = &mut state.entries[pos];
                                            slot.file_size = *fsize;
                                            slot.modified_at = *mtime;
                                            // Never clobber an in-memory staged rating/rename/delete!
                                            if slot.pending_rating.is_none() {
                                                slot.rating = exif.rating;
                                            }
                                            slot.width = width;
                                            slot.height = height;
                                            slot.date_taken = date_taken;
                                            slot.exif = exif;
                                            slot.cache_max_edge = max_edge;
                                            slot.updated_at = updated_at;
                                            slot.thumb_small = Some(thumb_small);
                                            state.dirty_cache = true;
                                            state.change_rev = state.change_rev.wrapping_add(1);
                                        }
                                    }
                                }

                                // Phase 2: encode larger view preview without holding any lock.
                                if let Ok(thumb_view) = encode_resized_jpeg(&img, max_edge, quality) {
                                    if !is_active_generation(generation) {
                                        break;
                                    }
                                    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
                                    if let Some(ref mut state) = *guard {
                                        if state.generation != generation {
                                            break;
                                        }
                                        if let Some(&pos) = state.index_by_name.get(file_name) {
                                            state.entries[pos].thumb_view = Some(thumb_view);
                                            state.dirty_cache = true;
                                            state.change_rev = state.change_rev.wrapping_add(1);
                                            done_ok.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                crate::perf_log::log_lazy("cache.index_err", || {
                                    format!("file={:?} err={:?}", file_name, err)
                                });
                            }
                        }
                    });
                }
            });

            if !is_active_generation(generation) {
                return;
            }

            {
                let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
                if let Some(ref mut state) = *guard {
                    if state.generation == generation {
                        state.indexing = false;
                    }
                }
            }

            crate::perf_log::log_lazy("cache.index_done", || {
                format!(
                    "dir={:?} workers={} total={} ok={} ms={}",
                    dir_path,
                    worker_count,
                    total,
                    done_ok.load(Ordering::Relaxed),
                    t0.elapsed().as_millis()
                )
            });

            // Once all views are present in RAM, persist the entire folder cache in ONE atomic write.
            if is_active_generation(generation) {
                flush_active_folder_if_dirty();
            }
        })
        .ok();
}

/// Opens `dir_path` into the in-memory `ACTIVE_FOLDER` store (flushing any previous dirty folder),
/// returning an immediate snapshot:
/// - Cached folder: loads Header + Meta + Small Thumbs in one sequential burst (~0.1s over SMB),
///   reconciles strictly by filename presence, streams Views in background, and indexes only new files.
/// - New folder: populates blank placeholders immediately (<50 ms) and launches parallel workers.
pub fn open_folder_into_memory(
    dir_path: &Path,
    rel_label: &str,
    target_max_edge: u32,
    quality: u8,
    force_reload: bool,
) -> Result<FolderSnapshot, String> {
    if !force_reload {
        let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
        if let Some(ref state) = *guard {
            if state.dir_path == dir_path && state.requested_max_edge == target_max_edge {
                return Ok(state.snapshot_all());
            }
        }
    }

    let t_total = Instant::now();
    // Flush previous folder (if dirty) before replacing it in memory.
    let switching_folder = {
        let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|s| s.dir_path != dir_path).unwrap_or(false)
    };
    if switching_folder {
        flush_active_folder_if_dirty();
    }

    let generation = ACTIVE_FOLDER_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let disk_entries = list_image_entries_fast(dir_path);

    let loaded_opt = read_cache_header_and_thumbs(dir_path);

    let (state, view_stream_job, index_jobs) = if let Some(partial) = loaded_opt {
        let mut by_name: HashMap<String, FolderEntry> = partial
            .entries
            .into_iter()
            .map(|e| (e.original_file_name.clone(), e))
            .collect();
        let initial_len = by_name.len();
        let mut entries = Vec::with_capacity(disk_entries.len());
        let mut missing_jobs: Vec<(String, u64, i64)> = Vec::new();
        let mut dirty_cache = false;

        for (file_name, fsize, mtime) in disk_entries {
            if let Some(existing) = by_name.remove(&file_name) {
                // Reconcile by filename presence only (per design): if thumb exists and is not an
                // unbaked legacy sideways photo, show it immediately without checking source bytes!
                let needs_rebake = needs_orientation_rebake(&existing.exif)
                    || existing.thumb_small.as_ref().map(|b| b.is_empty()).unwrap_or(true);
                if needs_rebake {
                    missing_jobs.push((file_name.clone(), fsize, mtime));
                }
                entries.push(existing);
            } else {
                missing_jobs.push((file_name.clone(), fsize, mtime));
                entries.push(FolderEntry::placeholder(file_name, fsize, mtime, target_max_edge));
                dirty_cache = true;
            }
        }
        if !by_name.is_empty() || entries.len() != initial_len {
            dirty_cache = true;
        }

        let has_views_on_disk = partial.view_section_len > 0 && !partial.view_slices.is_empty();
        let mut st = ActiveFolderState {
            dir_path: dir_path.to_path_buf(),
            rel_label: rel_label.to_string(),
            target_max_edge: if partial.target_max_edge > 0 {
                partial.target_max_edge
            } else {
                target_max_edge
            },
            requested_max_edge: target_max_edge,
            generation,
            change_rev: 0,
            db_size_bytes: partial.db_size_bytes,
            dirty_cache,
            views_loaded: !has_views_on_disk,
            indexing: !missing_jobs.is_empty(),
            entries,
            index_by_name: HashMap::new(),
        };
        st.rebuild_index();

        let stream_job = if has_views_on_disk {
            Some((
                partial.view_section_offset,
                partial.view_section_len,
                partial.view_slices,
            ))
        } else {
            None
        };
        (st, stream_job, missing_jobs)
    } else {
        // Brand-new / uncached folder: blank placeholders immediately, parallel workers fill live!
        let mut entries = Vec::with_capacity(disk_entries.len());
        let mut missing_jobs = Vec::with_capacity(disk_entries.len());
        for (file_name, fsize, mtime) in disk_entries {
            missing_jobs.push((file_name.clone(), fsize, mtime));
            entries.push(FolderEntry::placeholder(file_name, fsize, mtime, target_max_edge));
        }
        let mut st = ActiveFolderState {
            dir_path: dir_path.to_path_buf(),
            rel_label: rel_label.to_string(),
            target_max_edge,
            requested_max_edge: target_max_edge,
            generation,
            change_rev: 0,
            db_size_bytes: 0,
            dirty_cache: false,
            views_loaded: true,
            indexing: !missing_jobs.is_empty(),
            entries,
            index_by_name: HashMap::new(),
        };
        st.rebuild_index();
        (st, None, missing_jobs)
    };

    let snapshot = state.snapshot_all();
    let rel_copy = state.rel_label.clone();
    {
        let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(state);
    }

    crate::perf_log::log_lazy("folder.open", || {
        format!(
            "folder={:?} files={} cached={} missing={} db_bytes={} views_streaming={} total_ms={}",
            rel_copy,
            snapshot.records.len(),
            snapshot.cached_count,
            index_jobs.len(),
            snapshot.db_size_bytes,
            view_stream_job.is_some(),
            t_total.elapsed().as_millis()
        )
    });

    if let Some((v_off, v_len, v_slices)) = view_stream_job {
        spawn_view_stream_thread(generation, dir_path.to_path_buf(), v_off, v_len, v_slices);
    }
    if !index_jobs.is_empty() {
        spawn_active_folder_indexer(generation, dir_path.to_path_buf(), target_max_edge, quality, index_jobs);
    }

    Ok(snapshot)
}

/// Fast in-memory blob lookup for `pdimg://` (zero disk I/O when loaded in RAM).
pub fn lookup_blob_in_memory(dir_path: &Path, file_name: &str, variant: &str) -> Option<Vec<u8>> {
    let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
    let state = guard.as_ref()?;
    if state.dir_path != dir_path {
        return None;
    }
    let &idx = state.index_by_name.get(file_name)?;
    let entry = state.entries.get(idx)?;
    if variant == "small" {
        entry.thumb_small.clone().filter(|b| !b.is_empty())
    } else {
        entry.thumb_view.clone().filter(|b| !b.is_empty())
    }
}

/// Lightweight in-memory metadata lookup (falls back to `None` if folder isn't active).
pub fn lookup_meta_in_memory(dir_path: &Path, file_name: &str) -> Option<CachedImageRecord> {
    let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
    let state = guard.as_ref()?;
    if state.dir_path != dir_path {
        return None;
    }
    let &idx = state.index_by_name.get(file_name)?;
    Some(state.entries[idx].to_record())
}

/// Ensures `dir_path` is loaded in memory before staging an edit.
fn ensure_active_for_edit(dir_path: &Path, rel_label: &str, max_edge: u32, quality: u8) -> Result<(), String> {
    if is_active_folder_path(dir_path) {
        return Ok(());
    }
    open_folder_into_memory(dir_path, rel_label, max_edge, quality, false)?;
    Ok(())
}

/// Stages a rating change purely in memory (zero source-JPEG disk write until Apply Changes).
/// Returns `(previous_effective_rating, previous_pending_rating, updated_record)`.
pub fn stage_rate_photo(
    dir_path: &Path,
    rel_label: &str,
    file_name: &str,
    rating: u8,
    max_edge: u32,
    quality: u8,
) -> Result<(u8, Option<u8>, CachedImageRecord), String> {
    ensure_active_for_edit(dir_path, rel_label, max_edge, quality)?;
    let clamped = rating.min(5);
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    let state = guard
        .as_mut()
        .filter(|s| s.dir_path == dir_path)
        .ok_or_else(|| "Folder is not loaded in memory".to_string())?;
    let &idx = state
        .index_by_name
        .get(file_name)
        .ok_or_else(|| format!("Photo not found in folder: {file_name}"))?;
    let entry = &mut state.entries[idx];
    let prev_eff = entry.effective_rating();
    let prev_pending = entry.pending_rating;
    entry.pending_rating = if clamped == entry.rating {
        None
    } else {
        Some(clamped)
    };
    let rec = entry.to_record();
    state.dirty_cache = true;
    state.change_rev = state.change_rev.wrapping_add(1);
    Ok((prev_eff, prev_pending, rec))
}

/// Reverts a single photo's staged rating in memory (used by Undo).
pub fn revert_staged_rating(
    dir_path: &Path,
    rel_label: &str,
    file_name: &str,
    restore_rating: u8,
    max_edge: u32,
    quality: u8,
) -> Result<(), String> {
    ensure_active_for_edit(dir_path, rel_label, max_edge, quality)?;
    let clamped = restore_rating.min(5);
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    let state = guard
        .as_mut()
        .filter(|s| s.dir_path == dir_path)
        .ok_or_else(|| "Folder is not loaded in memory".to_string())?;
    let Some(&idx) = state.index_by_name.get(file_name) else {
        return Ok(());
    };
    let entry = &mut state.entries[idx];
    entry.pending_rating = if clamped == entry.rating {
        None
    } else {
        Some(clamped)
    };
    state.dirty_cache = true;
    state.change_rev = state.change_rev.wrapping_add(1);
    Ok(())
}

/// Stages a rating change across all non-deleted photos matching `filter_mask` purely in memory.
pub fn stage_bulk_rate(
    dir_path: &Path,
    rel_label: &str,
    filter_mask: Option<[bool; 6]>,
    rating: u8,
    max_edge: u32,
    quality: u8,
) -> Result<usize, String> {
    ensure_active_for_edit(dir_path, rel_label, max_edge, quality)?;
    let clamped = rating.min(5);
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    let state = guard
        .as_mut()
        .filter(|s| s.dir_path == dir_path)
        .ok_or_else(|| "Folder is not loaded in memory".to_string())?;
    let mut updated = 0usize;
    for entry in &mut state.entries {
        if entry.pending_delete {
            continue;
        }
        let eff = entry.effective_rating();
        let matches = match filter_mask {
            None => true,
            Some(m) => m[(eff as usize).min(5)],
        };
        if !matches {
            continue;
        }
        entry.pending_rating = if clamped == entry.rating {
            None
        } else {
            Some(clamped)
        };
        updated += 1;
    }
    if updated > 0 {
        state.dirty_cache = true;
        state.change_rev = state.change_rev.wrapping_add(1);
    }
    Ok(updated)
}

/// Stages a filename rename purely in memory (validates safety & uniqueness).
/// Returns `(previous_effective_name, updated_record)`.
pub fn stage_rename_photo(
    dir_path: &Path,
    rel_label: &str,
    original_file_name: &str,
    new_file_name: &str,
    max_edge: u32,
    quality: u8,
) -> Result<(String, CachedImageRecord), String> {
    let trimmed = new_file_name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || !is_supported_image_name(trimmed)
    {
        return Err("Invalid file name (must keep a supported extension like .jpg, .png, or .webp).".into());
    }
    ensure_active_for_edit(dir_path, rel_label, max_edge, quality)?;
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    let state = guard
        .as_mut()
        .filter(|s| s.dir_path == dir_path)
        .ok_or_else(|| "Folder is not loaded in memory".to_string())?;
    let &idx = state
        .index_by_name
        .get(original_file_name)
        .ok_or_else(|| format!("Photo not found in folder: {original_file_name}"))?;

    let target_lower = trimmed.to_ascii_lowercase();
    for (i, other) in state.entries.iter().enumerate() {
        if i == idx || other.pending_delete {
            continue;
        }
        if other.effective_name().to_ascii_lowercase() == target_lower {
            return Err(format!("Another photo already uses the name '{trimmed}'."));
        }
    }

    let entry = &mut state.entries[idx];
    let prev_name = entry.effective_name().to_string();
    entry.pending_file_name = if trimmed == entry.original_file_name {
        None
    } else {
        Some(trimmed.to_string())
    };
    let rec = entry.to_record();
    state.dirty_cache = true;
    state.change_rev = state.change_rev.wrapping_add(1);
    Ok((prev_name, rec))
}

/// Stages or unstages deletion purely in memory (zero disk move until Apply Changes).
pub fn stage_delete_photo(
    dir_path: &Path,
    rel_label: &str,
    file_name: &str,
    deleted: bool,
    max_edge: u32,
    quality: u8,
) -> Result<(u8, u64), String> {
    ensure_active_for_edit(dir_path, rel_label, max_edge, quality)?;
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    let state = guard
        .as_mut()
        .filter(|s| s.dir_path == dir_path)
        .ok_or_else(|| "Folder is not loaded in memory".to_string())?;
    let &idx = state
        .index_by_name
        .get(file_name)
        .ok_or_else(|| format!("Photo not found in folder: {file_name}"))?;
    let entry = &mut state.entries[idx];
    entry.pending_delete = deleted;
    let eff_rating = entry.effective_rating();
    let fsize = entry.file_size;
    state.dirty_cache = true;
    state.change_rev = state.change_rev.wrapping_add(1);
    Ok((eff_rating, fsize))
}

/// Snapshots all staged pending operations for `dir_path` so `commands::apply_pending_changes`
/// can commit them to the actual files on disk outside the RwLock.
pub fn snapshot_pending_ops(dir_path: &Path) -> Vec<PendingEntryOp> {
    let guard = active_folder().read().unwrap_or_else(|e| e.into_inner());
    let Some(ref state) = *guard else {
        return Vec::new();
    };
    if state.dir_path != dir_path {
        return Vec::new();
    }
    state
        .entries
        .iter()
        .filter(|e| e.is_pending_edit())
        .map(|e| PendingEntryOp {
            original_file_name: e.original_file_name.clone(),
            pending_file_name: e.pending_file_name.clone(),
            pending_rating: e.pending_rating,
            pending_delete: e.pending_delete,
        })
        .collect()
}

/// Updates the in-memory store after committing a delete to `.recycle_bin`.
pub fn commit_applied_delete(dir_path: &Path, original_file_name: &str) {
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut state) = *guard {
        if state.dir_path == dir_path {
            state.entries.retain(|e| e.original_file_name != original_file_name);
            state.rebuild_index();
            state.dirty_cache = true;
            state.change_rev = state.change_rev.wrapping_add(1);
        }
    }
}

/// Updates the in-memory store after committing an EXIF/XMP rating write to disk.
pub fn commit_applied_rating(
    dir_path: &Path,
    original_file_name: &str,
    mut updated_exif: ExifMetadata,
    new_size: u64,
    new_mtime: i64,
) {
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut state) = *guard {
        if state.dir_path == dir_path {
            if let Some(&idx) = state.index_by_name.get(original_file_name) {
                let entry = &mut state.entries[idx];
                if entry.exif.orientation_baked && entry.exif.orientation == updated_exif.orientation {
                    updated_exif.orientation_baked = true;
                }
                entry.rating = updated_exif.rating;
                entry.pending_rating = None;
                entry.exif = updated_exif;
                entry.file_size = new_size;
                entry.modified_at = new_mtime;
                state.dirty_cache = true;
                state.change_rev = state.change_rev.wrapping_add(1);
            }
        }
    }
}

/// Updates the in-memory store after committing a batch of file renames to disk.
/// Resolves all indices before mutating any names so swaps (`a.jpg <-> b.jpg`) never
/// collide or attach cached thumbnails/EXIF to the wrong photo.
pub fn commit_applied_renames_batch(dir_path: &Path, pairs: &[(String, String)]) {
    if pairs.is_empty() {
        return;
    }
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut state) = *guard {
        if state.dir_path == dir_path {
            let resolved: Vec<(usize, String)> = pairs
                .iter()
                .filter_map(|(old_name, new_name)| {
                    state
                        .index_by_name
                        .get(old_name)
                        .copied()
                        .map(|idx| (idx, new_name.clone()))
                })
                .collect();
            for (idx, new_name) in resolved {
                let entry = &mut state.entries[idx];
                entry.original_file_name = new_name;
                entry.pending_file_name = None;
            }
            state.sort_entries();
            state.dirty_cache = true;
            state.change_rev = state.change_rev.wrapping_add(1);
        }
    }
}

/// Clears the active folder's cached data from memory (e.g. before a forced rebuild or rename).
pub fn drop_active_folder_if_matches(dir_path: &Path) {
    let mut guard = active_folder().write().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().map(|s| s.dir_path == dir_path).unwrap_or(false) {
        ACTIVE_FOLDER_GEN.fetch_add(1, Ordering::AcqRel);
        *guard = None;
    }
}

/// Checks a folder's `photodigest.cache` metadata header (without reading JPEG bytes) against
/// disk filenames and returns `(disk_count, cached_count, missing_entries)`.
pub fn inspect_folder_cache_filenames(
    dir_path: &Path,
) -> (usize, usize, Vec<(String, u64, i64)>) {
    let disk_entries = list_image_entries_fast(dir_path);
    if disk_entries.is_empty() {
        return (0, 0, Vec::new());
    }
    let existing_meta: HashMap<String, DiskCacheEntryMeta> = read_cache_meta_only(dir_path)
        .map(|(_, _, metas)| {
            metas
                .into_iter()
                .map(|m| (m.original_file_name.clone(), m))
                .collect()
        })
        .unwrap_or_default();

    let mut cached = 0usize;
    let mut missing = Vec::new();
    for (name, fsize, mtime) in disk_entries {
        if let Some(m) = existing_meta.get(&name) {
            if m.thumb_len > 0 && m.view_len > 0 && !needs_orientation_rebake(&m.exif) {
                cached += 1;
                continue;
            }
        }
        missing.push((name, fsize, mtime));
    }
    let total = cached + missing.len();
    (total, cached, missing)
}

/// Builds or updates `photodigest.cache` for a folder in parallel and writes it ONCE atomically.
/// Used by both the background library scanner and explicit Settings -> Rebuild Cache actions.
/// Preserves existing pending edits (`pending_rating`, `pending_file_name`, `pending_delete`)
/// unless `force_rebuild` clears thumbnails.
pub fn build_folder_cache_atomic(
    dir_path: &Path,
    max_edge: u32,
    quality: u8,
    force_rebuild: bool,
    should_cancel: impl Fn() -> bool + Sync,
) -> Result<(usize, u64, usize), String> {
    let disk_entries = list_image_entries_fast(dir_path);
    if disk_entries.is_empty() && !dir_path.join(CACHE_DB_FILENAME).exists() {
        return Ok((0, 0, 0));
    }

    let existing_map: HashMap<String, FolderEntry> = if force_rebuild {
        // Still preserve any pending user triage flags if rebuilding thumbnails
        read_full_cache(dir_path)
            .map(|(_, _, mut entries)| {
                for e in &mut entries {
                    e.thumb_small = None;
                    e.thumb_view = None;
                }
                entries
                    .into_iter()
                    .map(|e| (e.original_file_name.clone(), e))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        read_full_cache(dir_path)
            .map(|(_, _, entries)| {
                entries
                    .into_iter()
                    .map(|e| (e.original_file_name.clone(), e))
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut entries = Vec::with_capacity(disk_entries.len());
    let mut to_encode: Vec<(usize, String, u64, i64)> = Vec::new();
    let mut existing_by_name = existing_map;
    let mut dirty = false;

    for (name, fsize, mtime) in disk_entries {
        if let Some(existing) = existing_by_name.remove(&name) {
            let has_both = existing.thumb_small.as_ref().map(|b| !b.is_empty()).unwrap_or(false)
                && existing.thumb_view.as_ref().map(|b| !b.is_empty()).unwrap_or(false);
            let needs_encode = force_rebuild || !has_both || needs_orientation_rebake(&existing.exif);
            let idx = entries.len();
            if needs_encode {
                to_encode.push((idx, name, fsize, mtime));
            }
            entries.push(existing);
        } else {
            let idx = entries.len();
            to_encode.push((idx, name.clone(), fsize, mtime));
            entries.push(FolderEntry::placeholder(name, fsize, mtime, max_edge));
            dirty = true;
        }
    }
    if !existing_by_name.is_empty() {
        dirty = true;
    }

    if to_encode.is_empty() && !dirty && !force_rebuild {
        let sz = fs::metadata(dir_path.join(CACHE_DB_FILENAME))
            .map(|m| m.len())
            .unwrap_or(0);
        return Ok((entries.len(), sz, 0));
    }

    let results: Mutex<Vec<(usize, FolderEntry)>> = Mutex::new(Vec::with_capacity(to_encode.len()));
    let next_idx = AtomicUsize::new(0);
    let worker_count = to_encode.len().max(1).min(recommended_worker_count());
    let jobs_ref = &to_encode;
    let cancel_ref = &should_cancel;

    if !to_encode.is_empty() {
        thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    if cancel_ref() {
                        break;
                    }
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some((slot_idx, ref name, fsize, mtime)) = jobs_ref.get(i).cloned() else {
                        break;
                    };
                    let full = dir_path.join(&name);
                    if let Ok(encoded) =
                        decode_and_encode_entry(&full, &name, fsize, mtime, max_edge, quality)
                    {
                        results
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((slot_idx, encoded));
                    }
                });
            }
        });
    }

    if should_cancel() {
        return Err("Cancelled".into());
    }

    let encoded_list = results.into_inner().unwrap_or_else(|e| e.into_inner());
    let rebuilt_count = encoded_list.len();
    for (slot_idx, encoded) in encoded_list {
        let slot = &mut entries[slot_idx];
        let keep_pending_rating = slot.pending_rating;
        let keep_pending_name = slot.pending_file_name.take();
        let keep_pending_delete = slot.pending_delete;
        *slot = encoded;
        slot.pending_rating = keep_pending_rating;
        slot.pending_file_name = keep_pending_name;
        slot.pending_delete = keep_pending_delete;
    }

    let written_bytes = atomic_write_cache_entries(dir_path, max_edge, &entries)?;
    Ok((entries.len(), written_bytes, rebuilt_count))
}

/// Removes cache rows whose files no longer exist on disk (e.g., after Python bulk rename).
pub fn prune_missing_cache_entries(dir_path: &Path) -> Result<usize, String> {
    if !dir_path.join(CACHE_DB_FILENAME).exists() {
        return Ok(0);
    }
    let disk_set: HashSet<String> = list_image_files_on_disk(dir_path).into_iter().collect();
    let Some((max_edge, _, mut entries)) = read_full_cache(dir_path) else {
        return Ok(0);
    };
    let before = entries.len();
    entries.retain(|e| disk_set.contains(&e.original_file_name));
    let pruned = before.saturating_sub(entries.len());
    if pruned > 0 {
        let _ = atomic_write_cache_entries(dir_path, max_edge, &entries)?;
        drop_active_folder_if_matches(dir_path);
    }
    Ok(pruned)
}

pub fn get_directory_cache_stats(
    dir_path: &Path,
    directory_label: &str,
    target_max_edge: u32,
) -> DirectoryCacheStats {
    let cache_path = dir_path.join(CACHE_DB_FILENAME);
    let disk_entries = list_image_entries_fast(dir_path);
    let db_size_bytes = fs::metadata(&cache_path).map(|m| m.len()).unwrap_or(0);

    if db_size_bytes == 0 {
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

    let Some((hdr, file_len, metas)) = read_cache_meta_only(dir_path) else {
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

    let disk_set: HashSet<&String> = disk_entries.iter().map(|e| &e.0).collect();
    let existing_map: HashMap<String, &DiskCacheEntryMeta> = metas
        .iter()
        .map(|m| (m.original_file_name.clone(), m))
        .collect();

    let mut stale_count = 0usize;
    let mut last_synced_at: Option<i64> = None;
    for m in &metas {
        if m.updated_at > 0 {
            last_synced_at = Some(last_synced_at.map_or(m.updated_at, |prev| prev.max(m.updated_at)));
        }
        if !disk_set.contains(&m.original_file_name) {
            stale_count += 1;
        }
    }
    for (name, _, _) in &disk_entries {
        match existing_map.get(name) {
            Some(m) if m.thumb_len > 0 && m.view_len > 0 && !needs_orientation_rebake(&m.exif) => {}
            _ => stale_count += 1,
        }
    }

    DirectoryCacheStats {
        folder: directory_label.to_string(),
        db_exists: true,
        db_size_bytes: file_len,
        indexed_count: metas.len(),
        disk_photo_count: disk_entries.len(),
        stale_count,
        cache_max_edge: Some(hdr.target_max_edge),
        target_max_edge,
        last_synced_at,
    }
}

#[cfg(test)]
pub(crate) fn test_active_folder_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([60, 130, 200]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode sample jpeg");
        cursor.into_inner()
    }

    #[test]
    fn binary_cache_roundtrip_preserves_blobs_and_pending_edits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path();
        let bytes = sample_jpeg_bytes(400, 300);
        fs::write(p.join("a.jpg"), &bytes).expect("write a.jpg");
        fs::write(p.join("b.jpg"), &bytes).expect("write b.jpg");

        let mut e1 = FolderEntry::placeholder("a.jpg".into(), bytes.len() as u64, 1000, 1600);
        e1.rating = 2;
        e1.pending_rating = Some(5);
        e1.pending_file_name = Some("sunset.jpg".into());
        e1.width = 400;
        e1.height = 300;
        e1.thumb_small = Some(vec![1, 2, 3, 4]);
        e1.thumb_view = Some(vec![10, 20, 30, 40, 50]);
        e1.updated_at = 555;

        let mut e2 = FolderEntry::placeholder("b.jpg".into(), bytes.len() as u64, 2000, 1600);
        e2.pending_delete = true;
        e2.thumb_small = Some(vec![9, 8, 7]);
        e2.thumb_view = Some(vec![99, 88]);
        e2.updated_at = 666;

        let written = atomic_write_cache_entries(p, 1600, &[e1, e2]).expect("write cache");
        assert!(written > HEADER_SIZE as u64);
        assert!(p.join(CACHE_DB_FILENAME).exists());

        let partial = read_cache_header_and_thumbs(p).expect("read partial");
        assert_eq!(partial.target_max_edge, 1600);
        assert_eq!(partial.entries.len(), 2);
        assert_eq!(partial.entries[0].pending_rating, Some(5));
        assert_eq!(partial.entries[0].effective_rating(), 5);
        assert_eq!(partial.entries[0].pending_file_name.as_deref(), Some("sunset.jpg"));
        assert_eq!(partial.entries[0].thumb_small.as_deref(), Some(&[1, 2, 3, 4][..]));
        assert!(partial.entries[1].pending_delete);
        assert_eq!(partial.entries[1].thumb_small.as_deref(), Some(&[9, 8, 7][..]));

        // Single view direct read before streaming
        let v_a = read_single_view_from_disk(p, "a.jpg").expect("single view a");
        assert_eq!(v_a, vec![10, 20, 30, 40, 50]);
        let v_b = read_single_view_from_disk(p, "b.jpg").expect("single view b");
        assert_eq!(v_b, vec![99, 88]);

        // Full read populates views too
        let (_, _, full) = read_full_cache(p).expect("read full");
        assert_eq!(full[0].thumb_view.as_deref(), Some(&[10, 20, 30, 40, 50][..]));
        assert_eq!(full[1].thumb_view.as_deref(), Some(&[99, 88][..]));
    }

    #[test]
    fn corrupt_or_truncated_cache_file_returns_none_gracefully() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join(CACHE_DB_FILENAME), b"NOT_A_CACHE").expect("write bad");
        assert!(read_cache_header_and_thumbs(dir.path()).is_none());

        let mut hdr = encode_header(1600, 1, 72, 999999, 1000071, 10, 1000081, 10);
        hdr[0..8].copy_from_slice(CACHE_MAGIC);
        fs::write(dir.path().join(CACHE_DB_FILENAME), hdr).expect("write truncated");
        assert!(read_cache_header_and_thumbs(dir.path()).is_none());
    }

    #[test]
    fn build_folder_cache_atomic_creates_valid_file_and_skips_when_fresh() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("p1.jpg"), sample_jpeg_bytes(320, 240)).expect("write p1");
        fs::write(dir.path().join("p2.jpg"), sample_jpeg_bytes(400, 300)).expect("write p2");

        let (total, bytes, rebuilt) =
            build_folder_cache_atomic(dir.path(), 1280, 82, false, || false).expect("build");
        assert_eq!(total, 2);
        assert_eq!(rebuilt, 2);
        assert!(bytes > HEADER_SIZE as u64);

        let (total2, _, rebuilt2) =
            build_folder_cache_atomic(dir.path(), 1280, 82, false, || false).expect("skip");
        assert_eq!(total2, 2);
        assert_eq!(rebuilt2, 0);

        let (insp_total, insp_cached, missing) = inspect_folder_cache_filenames(dir.path());
        assert_eq!(insp_total, 2);
        assert_eq!(insp_cached, 2);
        assert!(missing.is_empty());

        let stats = get_directory_cache_stats(dir.path(), "test", 1280);
        assert!(stats.db_exists);
        assert_eq!(stats.indexed_count, 2);
        assert_eq!(stats.stale_count, 0);
    }

    #[test]
    fn apply_exif_orientation_rotates_and_flips_pixels() {
        let mut buf = image::RgbImage::new(4, 2);
        buf.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        buf.put_pixel(3, 1, image::Rgb([0, 0, 255]));
        let src = DynamicImage::ImageRgb8(buf);

        let o3 = apply_exif_orientation(src.clone(), Some(3)).to_rgb8();
        assert_eq!(*o3.get_pixel(0, 0), image::Rgb([0, 0, 255]));

        let o6 = apply_exif_orientation(src.clone(), Some(6)).to_rgb8();
        assert_eq!(o6.dimensions(), (2, 4));
        assert_eq!(*o6.get_pixel(1, 0), image::Rgb([255, 0, 0]));

        let o8 = apply_exif_orientation(src, Some(8)).to_rgb8();
        assert_eq!(o8.dimensions(), (2, 4));
        assert_eq!(*o8.get_pixel(0, 3), image::Rgb([255, 0, 0]));
    }

    #[test]
    fn in_memory_staging_rating_rename_delete_and_prune() {
        let _lock = test_active_folder_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("one.jpg"), sample_jpeg_bytes(200, 150)).expect("write one");
        fs::write(dir.path().join("two.jpg"), sample_jpeg_bytes(200, 150)).expect("write two");

        build_folder_cache_atomic(dir.path(), 1600, 80, false, || false).expect("build");
        let snap = open_folder_into_memory(dir.path(), "test_stage", 1600, 80, true).expect("open");
        assert_eq!(snap.records.len(), 2);

        let (_, _, rated) =
            stage_rate_photo(dir.path(), "test_stage", "one.jpg", 4, 1600, 80).expect("rate");
        assert_eq!(rated.rating, 4);
        assert_eq!(rated.pending_rating, Some(4));

        let (_, renamed) =
            stage_rename_photo(dir.path(), "test_stage", "one.jpg", "hero.jpg", 1600, 80)
                .expect("rename");
        assert_eq!(renamed.pending_file_name.as_deref(), Some("hero.jpg"));

        // Duplicate name rejected
        assert!(stage_rename_photo(dir.path(), "test_stage", "two.jpg", "hero.jpg", 1600, 80).is_err());

        stage_delete_photo(dir.path(), "test_stage", "two.jpg", true, 1600, 80).expect("delete");
        let ops = snapshot_pending_ops(dir.path());
        assert_eq!(ops.len(), 2);

        drop_active_folder_if_matches(dir.path());

        // Rename file on disk externally and confirm prune drops missing row
        fs::rename(dir.path().join("two.jpg"), dir.path().join("two_gone.jpg")).expect("ext rename");
        let pruned = prune_missing_cache_entries(dir.path()).expect("prune");
        assert_eq!(pruned, 1);
    }

    #[test]
    fn rating_counts_and_requested_max_edge_reuse() {
        let _lock = test_active_folder_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.jpg"), sample_jpeg_bytes(160, 120)).expect("write a");
        fs::write(dir.path().join("b.jpg"), sample_jpeg_bytes(160, 120)).expect("write b");

        // Build cache with max_edge=1200, then open requesting max_edge=1600.
        build_folder_cache_atomic(dir.path(), 1200, 80, false, || false).expect("build");
        let snap1 = open_folder_into_memory(dir.path(), "edge_test", 1600, 80, true).expect("open");
        assert_eq!(snap1.rating_counts, [2, 0, 0, 0, 0, 0]);
        assert_eq!(snap1.total_in_folder, 2);

        // Stage a rating and verify the active-folder fast path reuses RAM even though
        // file header target_max_edge (1200) != requested_max_edge (1600).
        stage_rate_photo(dir.path(), "edge_test", "a.jpg", 5, 1600, 80).expect("rate a");
        let snap2 = open_folder_into_memory(dir.path(), "edge_test", 1600, 80, false).expect("reopen");
        assert_eq!(snap2.rating_counts, [1, 0, 0, 0, 0, 1]);
        assert_eq!(snap2.pending_rating_count, 1);

        // Staged delete removes the photo from total_in_folder and rating_counts.
        stage_delete_photo(dir.path(), "edge_test", "b.jpg", true, 1600, 80).expect("del b");
        let snap3 = open_folder_into_memory(dir.path(), "edge_test", 1600, 80, false).expect("reopen2");
        assert_eq!(snap3.rating_counts, [0, 0, 0, 0, 0, 1]);
        assert_eq!(snap3.total_in_folder, 1);

        // Background view stream finishes asynchronously for cached folders.
        let deadline = Instant::now() + Duration::from_secs(2);
        while is_active_folder_indexing() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_active_folder_indexing());

        drop_active_folder_if_matches(dir.path());
        assert!(!is_active_folder_indexing());
    }
}
