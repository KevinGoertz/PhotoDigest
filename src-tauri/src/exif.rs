// SPDX-License-Identifier: GPL-2.0-only
// Lossless pure-Rust JPEG EXIF & XMP metadata reader/writer.
// Writes Windows Explorer-compatible tags without re-encoding image pixels:
//   - EXIF IFD0 0x4746 (Rating, SHORT 0..=5)
//   - EXIF IFD0 0x4749 (RatingPercent, SHORT 0, 1, 25, 50, 75, 99)
//   - XMP APP1 (xmp:Rating="0..5")

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExifMetadata {
    pub rating: u8,
    pub rating_percent: u16,
    pub xmp_rating: Option<u8>,
    pub exif_rating: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_time_original: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f_number: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iso: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focal_length: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<u16>,
    /// True once cached thumbnails in `photodigest.cache` have been physically rotated
    /// according to EXIF `orientation` (1..=8). Older caches default to `false` so
    /// sideways photos (`orientation` in 2..=8) are automatically re-baked upright.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orientation_baked: bool,
}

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

pub fn percent_to_rating(percent: u16) -> u8 {
    if percent >= 88 {
        5
    } else if percent >= 63 {
        4
    } else if percent >= 38 {
        3
    } else if percent >= 13 {
        2
    } else if percent >= 1 {
        1
    } else {
        0
    }
}

struct JpegSegment {
    marker: u8,
    payload: Vec<u8>,
}

fn parse_jpeg_segments(buf: &[u8]) -> Option<(Vec<JpegSegment>, usize)> {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return None;
    }
    let mut segments = Vec::new();
    let mut offset = 2usize;

    while offset + 3 < buf.len() {
        if buf[offset] != 0xff {
            return None;
        }
        while offset < buf.len() && buf[offset] == 0xff {
            offset += 1;
        }
        if offset >= buf.len() {
            break;
        }
        let marker = buf[offset];
        offset += 1;

        if marker == 0xda || marker == 0xd9 {
            return Some((segments, offset - 2));
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            segments.push(JpegSegment {
                marker,
                payload: Vec::new(),
            });
            continue;
        }
        if offset + 2 > buf.len() {
            break;
        }
        let length = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
        if length < 2 || offset + length > buf.len() {
            return None;
        }
        let payload = buf[offset + 2..offset + length].to_vec();
        segments.push(JpegSegment { marker, payload });
        offset += length;
    }

    Some((segments, buf.len()))
}

fn read_u16(buf: &[u8], off: usize, le: bool) -> Option<u16> {
    if off + 2 > buf.len() {
        return None;
    }
    let bytes = [buf[off], buf[off + 1]];
    Some(if le {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn read_u32(buf: &[u8], off: usize, le: bool) -> Option<u32> {
    if off + 4 > buf.len() {
        return None;
    }
    let bytes = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
    Some(if le {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn read_ascii(tiff: &[u8], off: usize, count: usize) -> Option<String> {
    if off + count > tiff.len() {
        return None;
    }
    let slice = &tiff[off..off + count];
    let s = String::from_utf8_lossy(slice)
        .trim_end_matches('\0')
        .trim()
        .to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn read_rational(tiff: &[u8], off: usize, le: bool) -> Option<f64> {
    let num = read_u32(tiff, off, le)? as f64;
    let den = read_u32(tiff, off + 4, le)? as f64;
    if den == 0.0 {
        None
    } else {
        Some(num / den)
    }
}

struct IfdEntry {
    field_type: u16,
    count: u32,
    raw: [u8; 4],
    value_offset: u32,
}

fn parse_ifd(tiff: &[u8], ifd_offset: usize, le: bool) -> HashMap<u16, IfdEntry> {
    let mut map = HashMap::new();
    let Some(num_entries) = read_u16(tiff, ifd_offset, le) else {
        return map;
    };
    let mut pos = ifd_offset + 2;
    for _ in 0..num_entries {
        if pos + 12 > tiff.len() {
            break;
        }
        let Some(tag) = read_u16(tiff, pos, le) else { break };
        let Some(field_type) = read_u16(tiff, pos + 2, le) else { break };
        let Some(count) = read_u32(tiff, pos + 4, le) else { break };
        let raw = [tiff[pos + 8], tiff[pos + 9], tiff[pos + 10], tiff[pos + 11]];
        let value_offset = if le {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        };
        map.insert(
            tag,
            IfdEntry {
                field_type,
                count,
                raw,
                value_offset,
            },
        );
        pos += 12;
    }
    map
}

fn format_exposure_time(val: f64) -> Option<String> {
    if val <= 0.0 {
        return None;
    }
    if val >= 1.0 {
        let rounded = (val * 10.0).round() / 10.0;
        Some(format!("{}s", rounded))
    } else {
        let denom = (1.0 / val).round() as u32;
        if denom > 0 {
            Some(format!("1/{}s", denom))
        } else {
            None
        }
    }
}

fn parse_exposure_string(s: &str) -> Option<(u32, u32)> {
    let cleaned = s.trim().trim_end_matches(|c| c == 's' || c == 'S').trim();
    if let Some((n_str, d_str)) = cleaned.split_once('/') {
        let n = n_str.trim().parse::<u32>().ok()?;
        let d = d_str.trim().parse::<u32>().ok()?;
        if n > 0 && d > 0 {
            return Some((n, d));
        }
    } else if let Ok(v) = cleaned.parse::<f64>() {
        if v > 0.0 {
            if v >= 1.0 {
                return Some(((v * 10.0).round() as u32, 10));
            }
            let d = (1.0 / v).round() as u32;
            if d > 0 {
                return Some((1, d));
            }
        }
    }
    None
}

fn parse_exif_payload(payload: &[u8]) -> ExifMetadata {
    let mut meta = ExifMetadata::default();
    if payload.len() < EXIF_HEADER.len() + 8 {
        return meta;
    }
    let tiff = &payload[EXIF_HEADER.len()..];
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return meta,
    };
    if read_u16(tiff, 2, le) != Some(0x002a) {
        return meta;
    }
    let Some(ifd0_off) = read_u32(tiff, 4, le) else {
        return meta;
    };
    let ifd0 = parse_ifd(tiff, ifd0_off as usize, le);

    if let Some(e) = ifd0.get(&0x010f).filter(|e| e.field_type == 2) {
        meta.make = if e.count <= 4 {
            read_ascii(&e.raw, 0, e.count as usize)
        } else {
            read_ascii(tiff, e.value_offset as usize, e.count as usize)
        };
    }
    if let Some(e) = ifd0.get(&0x0110).filter(|e| e.field_type == 2) {
        meta.model = if e.count <= 4 {
            read_ascii(&e.raw, 0, e.count as usize)
        } else {
            read_ascii(tiff, e.value_offset as usize, e.count as usize)
        };
    }
    if let Some(e) = ifd0.get(&0x0112) {
        meta.orientation = read_u16(&e.raw, 0, le);
    }
    if let Some(e) = ifd0.get(&0x0132).filter(|e| e.field_type == 2) {
        meta.date_time_original = read_ascii(tiff, e.value_offset as usize, e.count as usize);
    }
    if let Some(e) = ifd0.get(&0x4746) {
        meta.exif_rating = read_u16(&e.raw, 0, le).map(|v| v.min(5) as u8);
    }
    if let Some(e) = ifd0.get(&0x4749) {
        if let Some(pct) = read_u16(&e.raw, 0, le) {
            meta.rating_percent = pct;
        }
    }

    if let Some(sub_ptr) = ifd0.get(&0x8769) {
        let sub = parse_ifd(tiff, sub_ptr.value_offset as usize, le);
        if let Some(e) = sub.get(&0x829a) {
            if let Some(v) = read_rational(tiff, e.value_offset as usize, le) {
                meta.exposure_time = format_exposure_time(v);
            }
        }
        if let Some(e) = sub.get(&0x829d) {
            if let Some(v) = read_rational(tiff, e.value_offset as usize, le) {
                meta.f_number = Some((v * 10.0).round() / 10.0);
            }
        }
        if let Some(e) = sub.get(&0x8827) {
            meta.iso = read_u16(&e.raw, 0, le).map(|v| v as u32);
        }
        if let Some(e) = sub.get(&0x9003).filter(|e| e.field_type == 2) {
            if let Some(dt) = read_ascii(tiff, e.value_offset as usize, e.count as usize) {
                meta.date_time_original = Some(dt);
            }
        }
        if let Some(e) = sub.get(&0x920a) {
            if let Some(v) = read_rational(tiff, e.value_offset as usize, le) {
                meta.focal_length = Some(v.round() as u32);
            }
        }
        if let Some(e) = sub.get(&0xa434).filter(|e| e.field_type == 2) {
            meta.lens_model = read_ascii(tiff, e.value_offset as usize, e.count as usize);
        }
    }

    meta
}

fn parse_xmp_rating(payload: &[u8]) -> Option<u8> {
    if payload.len() <= XMP_HEADER.len() {
        return None;
    }
    let xml = String::from_utf8_lossy(&payload[XMP_HEADER.len()..]);
    let lower = xml.to_ascii_lowercase();

    // Attribute form: xmp:Rating="4" or xmp:Rating='4'
    if let Some(idx) = lower.find("xmp:rating") {
        let rest = &xml[idx + 10..];
        let trimmed = rest.trim_start();
        if let Some(after_eq) = trimmed.strip_prefix('=') {
            let val_part = after_eq.trim_start();
            if let Some(quote) = val_part.chars().next() {
                if quote == '"' || quote == '\'' {
                    let inner = &val_part[1..];
                    if let Some(end) = inner.find(quote) {
                        if let Ok(n) = inner[..end].trim().parse::<i32>() {
                            return Some(n.clamp(0, 5) as u8);
                        }
                    }
                }
            }
        } else if let Some(after_gt) = trimmed.strip_prefix('>') {
            if let Some(end) = after_gt.find('<') {
                if let Ok(n) = after_gt[..end].trim().parse::<i32>() {
                    return Some(n.clamp(0, 5) as u8);
                }
            }
        }
    }
    None
}

struct TiffTagDef {
    tag: u16,
    field_type: u16,
    count: u32,
    inline_value: u32,
    data: Option<Vec<u8>>,
}

fn encode_ifd(mut tags: Vec<TiffTagDef>, extra_data_start: u32) -> (Vec<u8>, Vec<u8>) {
    tags.sort_by_key(|t| t.tag);
    let mut ifd = vec![0u8; 2 + tags.len() * 12 + 4];
    ifd[0..2].copy_from_slice(&(tags.len() as u16).to_le_bytes());

    let mut extra = Vec::new();
    let mut current_extra_offset = extra_data_start;

    for (idx, def) in tags.iter().enumerate() {
        let pos = 2 + idx * 12;
        ifd[pos..pos + 2].copy_from_slice(&def.tag.to_le_bytes());
        ifd[pos + 2..pos + 4].copy_from_slice(&def.field_type.to_le_bytes());
        ifd[pos + 4..pos + 8].copy_from_slice(&def.count.to_le_bytes());

        if let Some(ref data) = def.data {
            if data.len() > 4 {
                ifd[pos + 8..pos + 12].copy_from_slice(&current_extra_offset.to_le_bytes());
                extra.extend_from_slice(data);
                current_extra_offset += data.len() as u32;
            } else {
                ifd[pos + 8..pos + 8 + data.len()].copy_from_slice(data);
            }
        } else if def.field_type == 3 {
            ifd[pos + 8..pos + 10].copy_from_slice(&(def.inline_value as u16).to_le_bytes());
        } else {
            ifd[pos + 8..pos + 12].copy_from_slice(&def.inline_value.to_le_bytes());
        }
    }

    (ifd, extra)
}

fn build_exif_app1_payload(meta: &ExifMetadata, rating: u8) -> Vec<u8> {
    let pct = rating_to_percent(rating);

    let mut sub_tags: Vec<TiffTagDef> = Vec::new();
    if let Some(ref exp_str) = meta.exposure_time {
        if let Some((n, d)) = parse_exposure_string(exp_str) {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&n.to_le_bytes());
            b.extend_from_slice(&d.to_le_bytes());
            sub_tags.push(TiffTagDef {
                tag: 0x829a,
                field_type: 5,
                count: 1,
                inline_value: 0,
                data: Some(b),
            });
        }
    }
    if let Some(f) = meta.f_number {
        if f > 0.0 {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&((f * 10.0).round() as u32).to_le_bytes());
            b.extend_from_slice(&10u32.to_le_bytes());
            sub_tags.push(TiffTagDef {
                tag: 0x829d,
                field_type: 5,
                count: 1,
                inline_value: 0,
                data: Some(b),
            });
        }
    }
    if let Some(iso) = meta.iso {
        if iso > 0 {
            sub_tags.push(TiffTagDef {
                tag: 0x8827,
                field_type: 3,
                count: 1,
                inline_value: iso,
                data: None,
            });
        }
    }
    if let Some(ref dt) = meta.date_time_original {
        let mut b = dt.as_bytes().to_vec();
        b.push(0);
        sub_tags.push(TiffTagDef {
            tag: 0x9003,
            field_type: 2,
            count: b.len() as u32,
            inline_value: 0,
            data: Some(b),
        });
    }
    if let Some(fl) = meta.focal_length {
        if fl > 0 {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&(fl * 10).to_le_bytes());
            b.extend_from_slice(&10u32.to_le_bytes());
            sub_tags.push(TiffTagDef {
                tag: 0x920a,
                field_type: 5,
                count: 1,
                inline_value: 0,
                data: Some(b),
            });
        }
    }
    if let Some(ref lens) = meta.lens_model {
        let mut b = lens.as_bytes().to_vec();
        b.push(0);
        sub_tags.push(TiffTagDef {
            tag: 0xa434,
            field_type: 2,
            count: b.len() as u32,
            inline_value: 0,
            data: Some(b),
        });
    }

    let mut ifd0_tags: Vec<TiffTagDef> = Vec::new();
    if let Some(ref make) = meta.make {
        let mut b = make.as_bytes().to_vec();
        b.push(0);
        ifd0_tags.push(TiffTagDef {
            tag: 0x010f,
            field_type: 2,
            count: b.len() as u32,
            inline_value: 0,
            data: Some(b),
        });
    }
    if let Some(ref model) = meta.model {
        let mut b = model.as_bytes().to_vec();
        b.push(0);
        ifd0_tags.push(TiffTagDef {
            tag: 0x0110,
            field_type: 2,
            count: b.len() as u32,
            inline_value: 0,
            data: Some(b),
        });
    }
    ifd0_tags.push(TiffTagDef {
        tag: 0x0112,
        field_type: 3,
        count: 1,
        inline_value: meta.orientation.unwrap_or(1) as u32,
        data: None,
    });
    if let Some(ref dt) = meta.date_time_original {
        let mut b = dt.as_bytes().to_vec();
        b.push(0);
        ifd0_tags.push(TiffTagDef {
            tag: 0x0132,
            field_type: 2,
            count: b.len() as u32,
            inline_value: 0,
            data: Some(b),
        });
    }
    // Windows Explorer & EXIF standard rating tags
    ifd0_tags.push(TiffTagDef {
        tag: 0x4746,
        field_type: 3,
        count: 1,
        inline_value: rating as u32,
        data: None,
    });
    ifd0_tags.push(TiffTagDef {
        tag: 0x4749,
        field_type: 3,
        count: 1,
        inline_value: pct as u32,
        data: None,
    });

    let has_sub = !sub_tags.is_empty();
    if has_sub {
        ifd0_tags.push(TiffTagDef {
            tag: 0x8769,
            field_type: 4,
            count: 1,
            inline_value: 0,
            data: None,
        });
    }

    let mut tiff_header = Vec::with_capacity(8);
    tiff_header.extend_from_slice(b"II");
    tiff_header.extend_from_slice(&0x002au16.to_le_bytes());
    tiff_header.extend_from_slice(&8u32.to_le_bytes());

    let mut sorted_ids: Vec<u16> = ifd0_tags.iter().map(|t| t.tag).collect();
    sorted_ids.sort();

    let ifd0_size = 2 + ifd0_tags.len() * 12 + 4;
    let ifd0_extra_start = 8 + ifd0_size as u32;
    let (mut ifd0_buf, ifd0_extra) = encode_ifd(ifd0_tags, ifd0_extra_start);

    let mut sub_blob = Vec::new();
    if has_sub {
        let sub_start = ifd0_extra_start + ifd0_extra.len() as u32;
        let sub_size = 2 + sub_tags.len() * 12 + 4;
        let sub_extra_start = sub_start + sub_size as u32;
        let (sub_ifd, sub_extra) = encode_ifd(sub_tags, sub_extra_start);
        sub_blob.extend_from_slice(&sub_ifd);
        sub_blob.extend_from_slice(&sub_extra);

        if let Some(ptr_idx) = sorted_ids.iter().position(|&id| id == 0x8769) {
            let pos = 2 + ptr_idx * 12 + 8;
            ifd0_buf[pos..pos + 4].copy_from_slice(&sub_start.to_le_bytes());
        }
    }

    let mut payload = Vec::new();
    payload.extend_from_slice(EXIF_HEADER);
    payload.extend_from_slice(&tiff_header);
    payload.extend_from_slice(&ifd0_buf);
    payload.extend_from_slice(&ifd0_extra);
    payload.extend_from_slice(&sub_blob);
    payload
}

fn build_xmp_app1_payload(rating: u8) -> Vec<u8> {
    let xml = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"{rating}\"/>\
</rdf:RDF></x:xmpmeta>\
<?xpacket end=\"w\"?>"
    );
    let mut payload = Vec::with_capacity(XMP_HEADER.len() + xml.len());
    payload.extend_from_slice(XMP_HEADER);
    payload.extend_from_slice(xml.as_bytes());
    payload
}

fn serialize_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.push(0xff);
    out.push(marker);
    let len = (payload.len() + 2) as u16;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn atomic_write(file_path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = file_path.parent().unwrap_or_else(|| Path::new("."));
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let fname = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("photo.jpg");
    let tmp_path = parent.join(format!(".tmp_{}_{}_{}", std::process::id(), ts, fname));
    fs::write(&tmp_path, data).map_err(|e| format!("Failed writing temp file: {e}"))?;
    fs::rename(&tmp_path, file_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed replacing file: {e}")
    })?;
    Ok(())
}

fn read_app1_segments_streaming(file_path: &Path) -> Option<Vec<Vec<u8>>> {
    use std::io::{BufReader, Read, Seek, SeekFrom};

    let file = fs::File::open(file_path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xff, 0xd8] {
        return None;
    }

    let mut app1_payloads = Vec::new();
    // Hard safety cap so malformed files can never loop far into a huge file
    for _ in 0..64 {
        let mut b = [0u8; 1];
        if reader.read_exact(&mut b).is_err() {
            break;
        }
        if b[0] != 0xff {
            break;
        }
        let mut marker = [0u8; 1];
        loop {
            if reader.read_exact(&mut marker).is_err() {
                return Some(app1_payloads);
            }
            if marker[0] != 0xff {
                break;
            }
        }
        let m = marker[0];
        if m == 0xda || m == 0xd9 {
            break;
        }
        if m == 0x01 || (0xd0..=0xd7).contains(&m) {
            continue;
        }
        let mut len_bytes = [0u8; 2];
        if reader.read_exact(&mut len_bytes).is_err() {
            break;
        }
        let len = u16::from_be_bytes(len_bytes) as usize;
        if len < 2 {
            break;
        }
        let payload_len = len - 2;
        if m == 0xe1 && payload_len <= 1024 * 1024 {
            let mut payload = vec![0u8; payload_len];
            if reader.read_exact(&mut payload).is_ok() {
                app1_payloads.push(payload);
            } else {
                break;
            }
        } else if reader.seek(SeekFrom::Current(payload_len as i64)).is_err() {
            break;
        }
    }

    Some(app1_payloads)
}

fn build_metadata_from_app1(app1_payloads: &[&[u8]]) -> ExifMetadata {
    let mut meta = ExifMetadata::default();
    let mut xmp_rating: Option<u8> = None;

    for payload in app1_payloads {
        if payload.starts_with(EXIF_HEADER) {
            let parsed = parse_exif_payload(payload);
            meta = parsed;
        } else if payload.starts_with(XMP_HEADER) {
            xmp_rating = parse_xmp_rating(payload);
        }
    }

    let pct_rating = if meta.rating_percent > 0 {
        Some(percent_to_rating(meta.rating_percent))
    } else {
        None
    };
    let rating = xmp_rating.or(meta.exif_rating).or(pct_rating).unwrap_or(0);
    meta.rating = rating;
    meta.rating_percent = rating_to_percent(rating);
    meta.xmp_rating = xmp_rating;
    meta
}

fn read_app1_slices_from_bytes(buf: &[u8]) -> Option<Vec<&[u8]>> {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return None;
    }
    let mut payloads = Vec::new();
    let mut offset = 2usize;
    let mut count = 0usize;

    while offset + 3 < buf.len() && count < 64 {
        count += 1;
        if buf[offset] != 0xff {
            break;
        }
        while offset < buf.len() && buf[offset] == 0xff {
            offset += 1;
        }
        if offset >= buf.len() {
            break;
        }
        let marker = buf[offset];
        offset += 1;
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if offset + 2 > buf.len() {
            break;
        }
        let len = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
        if len < 2 || offset + len > buf.len() {
            break;
        }
        let payload = &buf[offset + 2..offset + len];
        if marker == 0xe1 && payload.len() <= 1024 * 1024 {
            payloads.push(payload);
        }
        offset += len;
    }

    Some(payloads)
}

pub fn read_exif_metadata_from_bytes(file_path: &Path, buf: &[u8]) -> ExifMetadata {
    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "jpg" && ext != "jpeg" {
        return ExifMetadata::default();
    }
    let Some(slices) = read_app1_slices_from_bytes(buf) else {
        return ExifMetadata::default();
    };
    build_metadata_from_app1(&slices)
}

pub fn read_exif_metadata(file_path: &Path) -> ExifMetadata {
    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "jpg" && ext != "jpeg" {
        return ExifMetadata::default();
    }

    let Some(app1_payloads) = read_app1_segments_streaming(file_path) else {
        return ExifMetadata::default();
    };

    let slices: Vec<&[u8]> = app1_payloads.iter().map(|v| v.as_slice()).collect();
    build_metadata_from_app1(&slices)
}

pub fn write_exif_rating(file_path: &Path, rating: u8) -> Result<ExifMetadata, String> {
    let clamped = rating.min(5);
    let mut meta = read_exif_metadata(file_path);

    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "jpg" && ext != "jpeg" {
        meta.rating = clamped;
        meta.rating_percent = rating_to_percent(clamped);
        meta.xmp_rating = Some(clamped);
        meta.exif_rating = Some(clamped);
        return Ok(meta);
    }

    let buf = fs::read(file_path).map_err(|e| format!("Failed reading image: {e}"))?;
    let (segments, sos_offset) =
        parse_jpeg_segments(&buf).ok_or_else(|| "Unsupported or invalid JPEG structure".to_string())?;

    let mut app0: Option<JpegSegment> = None;
    let mut kept: Vec<JpegSegment> = Vec::new();
    for seg in segments {
        if seg.marker == 0xe0 && app0.is_none() {
            app0 = Some(seg);
            continue;
        }
        if seg.marker == 0xe1 && (seg.payload.starts_with(EXIF_HEADER) || seg.payload.starts_with(XMP_HEADER)) {
            continue;
        }
        kept.push(seg);
    }

    let exif_payload = build_exif_app1_payload(&meta, clamped);
    let xmp_payload = build_xmp_app1_payload(clamped);

    let mut out = Vec::with_capacity(buf.len() + 1024);
    out.extend_from_slice(&[0xff, 0xd8]);
    if let Some(a0) = app0 {
        out.extend_from_slice(&serialize_segment(a0.marker, &a0.payload));
    }
    out.extend_from_slice(&serialize_segment(0xe1, &exif_payload));
    out.extend_from_slice(&serialize_segment(0xe1, &xmp_payload));
    for seg in kept {
        out.extend_from_slice(&serialize_segment(seg.marker, &seg.payload));
    }
    out.extend_from_slice(&buf[sos_offset..]);

    atomic_write(file_path, &out)?;

    meta.rating = clamped;
    meta.rating_percent = rating_to_percent(clamped);
    meta.xmp_rating = Some(clamped);
    meta.exif_rating = Some(clamped);
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_jpeg_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([120, 150, 180]));
        let dyn_img = image::DynamicImage::ImageRgb8(img);
        let mut cursor = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .expect("encode minimal jpeg");
        cursor.into_inner()
    }

    #[test]
    fn rating_percent_conversion_and_clamping() {
        assert_eq!(rating_to_percent(0), 0);
        assert_eq!(rating_to_percent(1), 1);
        assert_eq!(rating_to_percent(2), 25);
        assert_eq!(rating_to_percent(3), 50);
        assert_eq!(rating_to_percent(4), 75);
        assert_eq!(rating_to_percent(5), 99);
        assert_eq!(rating_to_percent(9), 99);

        assert_eq!(percent_to_rating(0), 0);
        assert_eq!(percent_to_rating(1), 1);
        assert_eq!(percent_to_rating(25), 2);
        assert_eq!(percent_to_rating(50), 3);
        assert_eq!(percent_to_rating(75), 4);
        assert_eq!(percent_to_rating(99), 5);
        assert_eq!(percent_to_rating(100), 5);
    }

    #[test]
    fn exposure_formatting_and_parsing() {
        assert_eq!(format_exposure_time(0.0), None);
        assert_eq!(format_exposure_time(0.004), Some("1/250s".into()));
        assert_eq!(format_exposure_time(2.5), Some("2.5s".into()));

        assert_eq!(parse_exposure_string("1/250s"), Some((1, 250)));
        assert_eq!(parse_exposure_string("1/60"), Some((1, 60)));
        assert_eq!(parse_exposure_string("2.5s"), Some((25, 10)));
        assert_eq!(parse_exposure_string("0s"), None);
        assert_eq!(parse_exposure_string("invalid"), None);
    }

    #[test]
    fn xmp_rating_parsing_variants() {
        let make_payload = |xml: &str| {
            let mut v = XMP_HEADER.to_vec();
            v.extend_from_slice(xml.as_bytes());
            v
        };

        assert_eq!(parse_xmp_rating(&make_payload(r#"<rdf:Description xmp:Rating="4"/>"#)), Some(4));
        assert_eq!(parse_xmp_rating(&make_payload(r#"<rdf:Description xmp:Rating='2'/>"#)), Some(2));
        assert_eq!(parse_xmp_rating(&make_payload("<xmp:Rating>5</xmp:Rating>")), Some(5));
        assert_eq!(parse_xmp_rating(&make_payload(r#"<rdf:Description xmp:Rating="9"/>"#)), Some(5));
        assert_eq!(parse_xmp_rating(&make_payload(r#"<rdf:Description xmp:Rating="-1"/>"#)), Some(0));
        assert_eq!(parse_xmp_rating(&make_payload("<rdf:Description/>")), None);
        assert_eq!(parse_xmp_rating(b"short"), None);
    }

    #[test]
    fn exif_app1_payload_roundtrip() {
        let original = ExifMetadata {
            rating: 4,
            rating_percent: 75,
            xmp_rating: Some(4),
            exif_rating: Some(4),
            make: Some("Canon".into()),
            model: Some("EOS R5".into()),
            lens_model: Some("RF 24-70mm F2.8L".into()),
            date_time_original: Some("2026:03:15 14:22:01".into()),
            exposure_time: Some("1/500s".into()),
            f_number: Some(2.8),
            iso: Some(400),
            focal_length: Some(50),
            orientation: Some(1),
            orientation_baked: false,
        };

        let payload = build_exif_app1_payload(&original, 4);
        let parsed = parse_exif_payload(&payload);

        assert_eq!(parsed.make.as_deref(), Some("Canon"));
        assert_eq!(parsed.model.as_deref(), Some("EOS R5"));
        assert_eq!(parsed.lens_model.as_deref(), Some("RF 24-70mm F2.8L"));
        assert_eq!(parsed.date_time_original.as_deref(), Some("2026:03:15 14:22:01"));
        assert_eq!(parsed.exposure_time.as_deref(), Some("1/500s"));
        assert_eq!(parsed.f_number, Some(2.8));
        assert_eq!(parsed.iso, Some(400));
        assert_eq!(parsed.focal_length, Some(50));
        assert_eq!(parsed.orientation, Some(1));
        assert_eq!(parsed.exif_rating, Some(4));
        assert_eq!(parsed.rating_percent, 75);
    }

    #[test]
    fn write_and_read_jpeg_rating_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.jpg");
        fs::write(&path, minimal_jpeg_bytes()).expect("write jpeg");

        let written = write_exif_rating(&path, 5).expect("write rating");
        assert_eq!(written.rating, 5);
        assert_eq!(written.rating_percent, 99);
        assert_eq!(written.exif_rating, Some(5));
        assert_eq!(written.xmp_rating, Some(5));

        let read_disk = read_exif_metadata(&path);
        assert_eq!(read_disk.rating, 5);
        assert_eq!(read_disk.rating_percent, 99);
        assert_eq!(read_disk.exif_rating, Some(5));
        assert_eq!(read_disk.xmp_rating, Some(5));

        let bytes = fs::read(&path).expect("read bytes");
        let read_mem = read_exif_metadata_from_bytes(&path, &bytes);
        assert_eq!(read_mem.rating, 5);
        assert_eq!(read_mem.exif_rating, Some(5));
        assert_eq!(read_mem.xmp_rating, Some(5));

        // Overwrite with 0 to clear rating
        write_exif_rating(&path, 0).expect("clear rating");
        let cleared = read_exif_metadata(&path);
        assert_eq!(cleared.rating, 0);
        assert_eq!(cleared.rating_percent, 0);
    }

    #[test]
    fn non_jpeg_read_returns_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = dir.path().join("sample.png");
        fs::write(&png_path, b"not a jpeg").expect("write png");

        let meta = read_exif_metadata(&png_path);
        assert_eq!(meta.rating, 0);
        assert_eq!(meta.make, None);
    }
}
