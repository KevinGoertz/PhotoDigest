/**
 * SPDX-License-Identifier: GPL-2.0-only
 * Pure TypeScript JPEG EXIF & XMP metadata reader/writer.
 * Writes Windows Explorer-compatible tags losslessly (without re-encoding pixel data):
 *   - EXIF IFD0 0x4746 (Rating, SHORT 0-5)
 *   - EXIF IFD0 0x4749 (RatingPercent, SHORT 0, 1, 25, 50, 75, 99)
 *   - XMP APP1 (xmp:Rating="0..5")
 */

import fs from 'fs';
import path from 'path';

export interface ExifMetadata {
  rating: number;
  ratingPercent: number;
  xmpRating: number | null;
  exifRating: number | null;
  make?: string;
  model?: string;
  lensModel?: string;
  dateTimeOriginal?: string;
  exposureTime?: string;
  fNumber?: number;
  iso?: number;
  focalLength?: number;
  orientation?: number;
}

const EXIF_HEADER = Buffer.from('Exif\0\0', 'ascii');
const XMP_HEADER = Buffer.from('http://ns.adobe.com/xap/1.0/\0', 'ascii');

export function ratingToPercent(rating: number): number {
  const clamped = Math.max(0, Math.min(5, Math.round(rating)));
  switch (clamped) {
    case 1:
      return 1;
    case 2:
      return 25;
    case 3:
      return 50;
    case 4:
      return 75;
    case 5:
      return 99;
    default:
      return 0;
  }
}

export function percentToRating(percent: number): number {
  if (percent >= 88) return 5;
  if (percent >= 63) return 4;
  if (percent >= 38) return 3;
  if (percent >= 13) return 2;
  if (percent >= 1) return 1;
  return 0;
}

interface JpegSegment {
  marker: number;
  payload: Buffer;
}

function parseJpegSegments(buf: Buffer): { segments: JpegSegment[]; sosOffset: number } | null {
  if (buf.length < 4 || buf[0] !== 0xff || buf[1] !== 0xd8) {
    return null;
  }
  const segments: JpegSegment[] = [];
  let offset = 2;

  while (offset + 3 < buf.length) {
    if (buf[offset] !== 0xff) {
      return null;
    }
    while (offset < buf.length && buf[offset] === 0xff) {
      offset++;
    }
    if (offset >= buf.length) break;

    const marker = buf[offset++];
    if (marker === 0xda) {
      // SOS (Start of Scan) — image entropy data follows to EOF
      return { segments, sosOffset: offset - 2 };
    }
    if (marker === 0xd9) {
      return { segments, sosOffset: offset - 2 };
    }
    if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
      segments.push({ marker, payload: Buffer.alloc(0) });
      continue;
    }
    if (offset + 2 > buf.length) break;
    const length = buf.readUInt16BE(offset);
    if (length < 2 || offset + length > buf.length) {
      return null;
    }
    const payload = buf.subarray(offset + 2, offset + length);
    segments.push({ marker, payload });
    offset += length;
  }

  return { segments, sosOffset: buf.length };
}

function readAscii(tiff: Buffer, valueOffset: number, count: number): string {
  if (valueOffset < 0 || valueOffset + count > tiff.length) return '';
  return tiff
    .subarray(valueOffset, valueOffset + count)
    .toString('ascii')
    .replace(/\0+$/, '')
    .trim();
}

function parseIfd(
  tiff: Buffer,
  ifdOffset: number,
  le: boolean
): Map<number, { type: number; count: number; rawValue: Buffer; valueOffset: number }> {
  const entries = new Map<number, { type: number; count: number; rawValue: Buffer; valueOffset: number }>();
  if (ifdOffset < 0 || ifdOffset + 2 > tiff.length) return entries;

  const numEntries = le ? tiff.readUInt16LE(ifdOffset) : tiff.readUInt16BE(ifdOffset);
  let pos = ifdOffset + 2;

  for (let i = 0; i < numEntries; i++) {
    if (pos + 12 > tiff.length) break;
    const tag = le ? tiff.readUInt16LE(pos) : tiff.readUInt16BE(pos);
    const type = le ? tiff.readUInt16LE(pos + 2) : tiff.readUInt16BE(pos + 2);
    const count = le ? tiff.readUInt32LE(pos + 4) : tiff.readUInt32BE(pos + 4);
    const rawValue = tiff.subarray(pos + 8, pos + 12);
    const valueOffset = le ? rawValue.readUInt32LE(0) : rawValue.readUInt32BE(0);
    entries.set(tag, { type, count, rawValue, valueOffset });
    pos += 12;
  }
  return entries;
}

function readShort(rawValue: Buffer, le: boolean): number {
  return le ? rawValue.readUInt16LE(0) : rawValue.readUInt16BE(0);
}

function readRational(tiff: Buffer, offset: number, le: boolean): number | undefined {
  if (offset < 0 || offset + 8 > tiff.length) return undefined;
  const num = le ? tiff.readUInt32LE(offset) : tiff.readUInt32BE(offset);
  const den = le ? tiff.readUInt32LE(offset + 4) : tiff.readUInt32BE(offset + 4);
  if (den === 0) return undefined;
  return num / den;
}

function formatExposureTime(val: number | undefined): string | undefined {
  if (val === undefined || val <= 0) return undefined;
  if (val >= 1) return `${Number(val.toFixed(1))}s`;
  const denom = Math.round(1 / val);
  return `1/${denom}s`;
}

function parseExposureString(str: string | undefined): [number, number] | null {
  if (!str) return null;
  const cleaned = str.replace(/s$/i, '').trim();
  if (cleaned.includes('/')) {
    const [nStr, dStr] = cleaned.split('/');
    const n = Number(nStr);
    const d = Number(dStr);
    if (Number.isFinite(n) && Number.isFinite(d) && n > 0 && d > 0) {
      return [Math.round(n), Math.round(d)];
    }
  }
  const num = Number(cleaned);
  if (Number.isFinite(num) && num > 0) {
    if (num >= 1) return [Math.round(num * 10), 10];
    return [1, Math.round(1 / num)];
  }
  return null;
}

function parseExifPayload(payload: Buffer): Partial<ExifMetadata> {
  const result: Partial<ExifMetadata> = {};
  if (payload.length < 14) return result;

  const tiff = payload.subarray(EXIF_HEADER.length);
  const byteOrder = tiff.subarray(0, 2).toString('ascii');
  if (byteOrder !== 'II' && byteOrder !== 'MM') return result;
  const le = byteOrder === 'II';

  const magic = le ? tiff.readUInt16LE(2) : tiff.readUInt16BE(2);
  if (magic !== 0x002a) return result;

  const ifd0Offset = le ? tiff.readUInt32LE(4) : tiff.readUInt32BE(4);
  const ifd0 = parseIfd(tiff, ifd0Offset, le);

  const makeEntry = ifd0.get(0x010f);
  if (makeEntry && makeEntry.type === 2) {
    const val = makeEntry.count <= 4 ? makeEntry.rawValue.toString('ascii').replace(/\0+$/, '').trim() : readAscii(tiff, makeEntry.valueOffset, makeEntry.count);
    if (val) result.make = val;
  }
  const modelEntry = ifd0.get(0x0110);
  if (modelEntry && modelEntry.type === 2) {
    const val = modelEntry.count <= 4 ? modelEntry.rawValue.toString('ascii').replace(/\0+$/, '').trim() : readAscii(tiff, modelEntry.valueOffset, modelEntry.count);
    if (val) result.model = val;
  }
  const orientEntry = ifd0.get(0x0112);
  if (orientEntry) {
    result.orientation = readShort(orientEntry.rawValue, le);
  }
  const dateEntry = ifd0.get(0x0132);
  if (dateEntry && dateEntry.type === 2 && !result.dateTimeOriginal) {
    const val = readAscii(tiff, dateEntry.valueOffset, dateEntry.count);
    if (val) result.dateTimeOriginal = val;
  }
  const ratingEntry = ifd0.get(0x4746);
  if (ratingEntry) {
    result.exifRating = Math.max(0, Math.min(5, readShort(ratingEntry.rawValue, le)));
  }
  const ratingPctEntry = ifd0.get(0x4749);
  if (ratingPctEntry) {
    result.ratingPercent = readShort(ratingPctEntry.rawValue, le);
  }

  const subIfdPointer = ifd0.get(0x8769);
  if (subIfdPointer) {
    const subIfd = parseIfd(tiff, subIfdPointer.valueOffset, le);
    const expEntry = subIfd.get(0x829a);
    if (expEntry) {
      result.exposureTime = formatExposureTime(readRational(tiff, expEntry.valueOffset, le));
    }
    const fEntry = subIfd.get(0x829d);
    if (fEntry) {
      const f = readRational(tiff, fEntry.valueOffset, le);
      if (f !== undefined) result.fNumber = Number(f.toFixed(1));
    }
    const isoEntry = subIfd.get(0x8827);
    if (isoEntry) {
      result.iso = readShort(isoEntry.rawValue, le);
    }
    const dtoEntry = subIfd.get(0x9003);
    if (dtoEntry && dtoEntry.type === 2) {
      const val = readAscii(tiff, dtoEntry.valueOffset, dtoEntry.count);
      if (val) result.dateTimeOriginal = val;
    }
    const focalEntry = subIfd.get(0x920a);
    if (focalEntry) {
      const fl = readRational(tiff, focalEntry.valueOffset, le);
      if (fl !== undefined) result.focalLength = Math.round(fl);
    }
    const lensEntry = subIfd.get(0xa434);
    if (lensEntry && lensEntry.type === 2) {
      const val = readAscii(tiff, lensEntry.valueOffset, lensEntry.count);
      if (val) result.lensModel = val;
    }
  }

  return result;
}

function parseXmpRating(payload: Buffer): number | null {
  const xml = payload.subarray(XMP_HEADER.length).toString('utf8');
  const attrMatch = xml.match(/xmp:Rating\s*=\s*["'](-?\d+)["']/i);
  if (attrMatch) {
    const n = Number(attrMatch[1]);
    if (Number.isFinite(n)) return Math.max(0, Math.min(5, Math.round(n)));
  }
  const elemMatch = xml.match(/<xmp:Rating>\s*(-?\d+)\s*<\/xmp:Rating>/i);
  if (elemMatch) {
    const n = Number(elemMatch[1]);
    if (Number.isFinite(n)) return Math.max(0, Math.min(5, Math.round(n)));
  }
  return null;
}

interface TiffTagDef {
  tag: number;
  type: number; // 2=ASCII, 3=SHORT, 4=LONG, 5=RATIONAL
  count: number;
  inlineValue?: number;
  data?: Buffer;
}

function encodeIfd(tags: TiffTagDef[], startOffset: number, extraDataStart: number): { ifd: Buffer; extra: Buffer } {
  const sorted = [...tags].sort((a, b) => a.tag - b.tag);
  const ifd = Buffer.alloc(2 + sorted.length * 12 + 4);
  ifd.writeUInt16LE(sorted.length, 0);

  const extraChunks: Buffer[] = [];
  let currentExtraOffset = extraDataStart;

  sorted.forEach((def, idx) => {
    const pos = 2 + idx * 12;
    ifd.writeUInt16LE(def.tag, pos);
    ifd.writeUInt16LE(def.type, pos + 2);
    ifd.writeUInt32LE(def.count, pos + 4);

    if (def.data && def.data.length > 4) {
      ifd.writeUInt32LE(currentExtraOffset, pos + 8);
      extraChunks.push(def.data);
      currentExtraOffset += def.data.length;
    } else if (def.data) {
      def.data.copy(ifd, pos + 8, 0, Math.min(4, def.data.length));
    } else if (def.type === 3) {
      ifd.writeUInt16LE(def.inlineValue ?? 0, pos + 8);
    } else {
      ifd.writeUInt32LE(def.inlineValue ?? 0, pos + 8);
    }
  });

  // Next IFD offset = 0
  ifd.writeUInt32LE(0, 2 + sorted.length * 12);
  void startOffset;

  return { ifd, extra: Buffer.concat(extraChunks) };
}

function buildExifApp1Payload(meta: Partial<ExifMetadata>, rating: number): Buffer {
  const pct = ratingToPercent(rating);

  const subTags: TiffTagDef[] = [];
  const expRational = parseExposureString(meta.exposureTime);
  if (expRational) {
    const b = Buffer.alloc(8);
    b.writeUInt32LE(expRational[0], 0);
    b.writeUInt32LE(expRational[1], 4);
    subTags.push({ tag: 0x829a, type: 5, count: 1, data: b });
  }
  if (meta.fNumber !== undefined && meta.fNumber > 0) {
    const b = Buffer.alloc(8);
    b.writeUInt32LE(Math.round(meta.fNumber * 10), 0);
    b.writeUInt32LE(10, 4);
    subTags.push({ tag: 0x829d, type: 5, count: 1, data: b });
  }
  if (meta.iso !== undefined && meta.iso > 0) {
    subTags.push({ tag: 0x8827, type: 3, count: 1, inlineValue: Math.round(meta.iso) });
  }
  if (meta.dateTimeOriginal) {
    const b = Buffer.from(meta.dateTimeOriginal + '\0', 'ascii');
    subTags.push({ tag: 0x9003, type: 2, count: b.length, data: b });
  }
  if (meta.focalLength !== undefined && meta.focalLength > 0) {
    const b = Buffer.alloc(8);
    b.writeUInt32LE(Math.round(meta.focalLength * 10), 0);
    b.writeUInt32LE(10, 4);
    subTags.push({ tag: 0x920a, type: 5, count: 1, data: b });
  }
  if (meta.lensModel) {
    const b = Buffer.from(meta.lensModel + '\0', 'ascii');
    subTags.push({ tag: 0xa434, type: 2, count: b.length, data: b });
  }

  const ifd0Tags: TiffTagDef[] = [];
  if (meta.make) {
    const b = Buffer.from(meta.make + '\0', 'ascii');
    ifd0Tags.push({ tag: 0x010f, type: 2, count: b.length, data: b });
  }
  if (meta.model) {
    const b = Buffer.from(meta.model + '\0', 'ascii');
    ifd0Tags.push({ tag: 0x0110, type: 2, count: b.length, data: b });
  }
  ifd0Tags.push({ tag: 0x0112, type: 3, count: 1, inlineValue: meta.orientation || 1 });
  if (meta.dateTimeOriginal) {
    const b = Buffer.from(meta.dateTimeOriginal + '\0', 'ascii');
    ifd0Tags.push({ tag: 0x0132, type: 2, count: b.length, data: b });
  }
  // Windows Explorer & EXIF standard rating tags
  ifd0Tags.push({ tag: 0x4746, type: 3, count: 1, inlineValue: rating });
  ifd0Tags.push({ tag: 0x4749, type: 3, count: 1, inlineValue: pct });

  // Reserve Exif SubIFD pointer if we have subTags
  const hasSubIfd = subTags.length > 0;
  if (hasSubIfd) {
    ifd0Tags.push({ tag: 0x8769, type: 4, count: 1, inlineValue: 0 });
  }

  const tiffHeader = Buffer.alloc(8);
  tiffHeader.write('II', 0, 'ascii');
  tiffHeader.writeUInt16LE(0x002a, 2);
  tiffHeader.writeUInt32LE(8, 4);

  const ifd0Size = 2 + ifd0Tags.length * 12 + 4;
  const ifd0ExtraStart = 8 + ifd0Size;
  const ifd0Encoded = encodeIfd(ifd0Tags, 8, ifd0ExtraStart);

  let subIfdBlob = Buffer.alloc(0);
  if (hasSubIfd) {
    const subIfdStart = ifd0ExtraStart + ifd0Encoded.extra.length;
    const subIfdSize = 2 + subTags.length * 12 + 4;
    const subExtraStart = subIfdStart + subIfdSize;
    const subEncoded = encodeIfd(subTags, subIfdStart, subExtraStart);
    subIfdBlob = Buffer.concat([subEncoded.ifd, subEncoded.extra]);

    // Patch 0x8769 pointer inside encoded IFD0
    const sorted0 = [...ifd0Tags].sort((a, b) => a.tag - b.tag);
    const ptrIdx = sorted0.findIndex((t) => t.tag === 0x8769);
    if (ptrIdx >= 0) {
      ifd0Encoded.ifd.writeUInt32LE(subIfdStart, 2 + ptrIdx * 12 + 8);
    }
  }

  return Buffer.concat([EXIF_HEADER, tiffHeader, ifd0Encoded.ifd, ifd0Encoded.extra, subIfdBlob]);
}

function buildXmpApp1Payload(rating: number): Buffer {
  const xml =
    `<?xpacket begin="\ufeff" id="W5M0MpCehiHzreSzNTczkc9d"?>` +
    `<x:xmpmeta xmlns:x="adobe:ns:meta/">` +
    `<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">` +
    `<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="${rating}"/>` +
    `</rdf:RDF></x:xmpmeta>` +
    `<?xpacket end="w"?>`;
  return Buffer.concat([XMP_HEADER, Buffer.from(xml, 'utf8')]);
}

function serializeSegment(marker: number, payload: Buffer): Buffer {
  const header = Buffer.alloc(4);
  header[0] = 0xff;
  header[1] = marker;
  header.writeUInt16BE(payload.length + 2, 2);
  return Buffer.concat([header, payload]);
}

function atomicWriteFile(filePath: string, data: Buffer): void {
  const dir = path.dirname(filePath);
  const tmpPath = path.join(dir, `.tmp_${process.pid}_${Date.now()}_${path.basename(filePath)}`);
  fs.writeFileSync(tmpPath, data);
  fs.renameSync(tmpPath, filePath);
}

export function readExifMetadata(filePath: string): ExifMetadata {
  const defaults: ExifMetadata = {
    rating: 0,
    ratingPercent: 0,
    xmpRating: null,
    exifRating: null,
  };

  try {
    const ext = path.extname(filePath).toLowerCase();
    if (ext !== '.jpg' && ext !== '.jpeg') {
      return defaults;
    }
    const buf = fs.readFileSync(filePath);
    const parsed = parseJpegSegments(buf);
    if (!parsed) return defaults;

    let exifPart: Partial<ExifMetadata> = {};
    let xmpRating: number | null = null;

    for (const seg of parsed.segments) {
      if (seg.marker === 0xe1) {
        if (seg.payload.subarray(0, EXIF_HEADER.length).equals(EXIF_HEADER)) {
          exifPart = { ...exifPart, ...parseExifPayload(seg.payload) };
        } else if (seg.payload.subarray(0, XMP_HEADER.length).equals(XMP_HEADER)) {
          xmpRating = parseXmpRating(seg.payload);
        }
      }
    }

    const exifRating = exifPart.exifRating ?? null;
    const pctRating = exifPart.ratingPercent !== undefined ? percentToRating(exifPart.ratingPercent) : null;
    const rating = xmpRating ?? exifRating ?? pctRating ?? 0;

    return {
      ...defaults,
      ...exifPart,
      rating,
      ratingPercent: ratingToPercent(rating),
      xmpRating,
      exifRating,
    };
  } catch {
    return defaults;
  }
}

export function writeExifMetadata(filePath: string, rating: number, metadataOverrides?: Partial<ExifMetadata>): ExifMetadata {
  const clamped = Math.max(0, Math.min(5, Math.round(rating)));
  const ext = path.extname(filePath).toLowerCase();
  const existing = readExifMetadata(filePath);
  const merged: Partial<ExifMetadata> = { ...existing, ...metadataOverrides };

  if (ext !== '.jpg' && ext !== '.jpeg') {
    return {
      ...existing,
      ...merged,
      rating: clamped,
      ratingPercent: ratingToPercent(clamped),
      xmpRating: clamped,
      exifRating: clamped,
    };
  }

  const buf = fs.readFileSync(filePath);
  const parsed = parseJpegSegments(buf);
  if (!parsed) {
    throw new Error(`Unsupported or invalid JPEG structure: ${path.basename(filePath)}`);
  }

  // Keep non-EXIF and non-XMP segments intact (e.g., JFIF APP0, ICC profile APP2, DQT, SOF, DHT)
  const kept: JpegSegment[] = [];
  let app0Segment: JpegSegment | null = null;
  for (const seg of parsed.segments) {
    if (seg.marker === 0xe0 && !app0Segment) {
      app0Segment = seg;
      continue;
    }
    if (seg.marker === 0xe1) {
      if (seg.payload.subarray(0, EXIF_HEADER.length).equals(EXIF_HEADER)) continue;
      if (seg.payload.subarray(0, XMP_HEADER.length).equals(XMP_HEADER)) continue;
    }
    kept.push(seg);
  }

  const exifPayload = buildExifApp1Payload(merged, clamped);
  const xmpPayload = buildXmpApp1Payload(clamped);

  const chunks: Buffer[] = [Buffer.from([0xff, 0xd8])];
  if (app0Segment) {
    chunks.push(serializeSegment(app0Segment.marker, app0Segment.payload));
  }
  chunks.push(serializeSegment(0xe1, exifPayload));
  chunks.push(serializeSegment(0xe1, xmpPayload));

  for (const seg of kept) {
    chunks.push(serializeSegment(seg.marker, seg.payload));
  }
  chunks.push(buf.subarray(parsed.sosOffset));

  atomicWriteFile(filePath, Buffer.concat(chunks));

  return {
    ...existing,
    ...merged,
    rating: clamped,
    ratingPercent: ratingToPercent(clamped),
    xmpRating: clamped,
    exifRating: clamped,
  };
}
