# PhotoDigest

A fast, open-source picture library manager built for reviewing, rating, culling, and safely managing large photo archives on Windows — including multi-terabyte collections stored on SMB/NAS network shares.

- **License:** GNU GPLv2 (`GPL-2.0-only`)
- **Desktop Stack:** Tauri 2 (Rust backend + React/TypeScript/WebView2 frontend)
- **Live Preview Stack:** Express + Vite + `sql.js` + `sharp` (shares the exact same UI)

---

## Purpose

Sorting through hundreds or thousands of photos after a trip, family gathering, or shoot shouldn't require importing everything into a heavy, subscription-based studio suite — and it shouldn't leave you waiting several seconds between pictures when your photos live on a home server or NAS.

**PhotoDigest** exists to solve one workflow exceptionally well: **high-speed, keyboard-driven photo review and curation directly on top of your existing folder structure.** Open your library, flip through photos at speed, write real star ratings into the files themselves, safely cull the ones you don't want, and move on — all while keeping your originals completely portable and under your control.

---

## Why PhotoDigest Is Unique

Most photo managers fall into one of two camps: ultra-simple viewers that choke on large folders or lack ratings and safe delete, or sprawling catalog suites that lock your library into a proprietary database and background indexing service. PhotoDigest takes a deliberately different architectural approach:

### 1. Your Folder Tree *Is* the Library (No Monolithic Catalog)
There is no central database to corrupt, migrate, or lock you into a single app. Every folder maintains its own portable, single-file SQLite cache (`image_cache.db`, using `DELETE` journal mode so there are no leftover `-wal`/`-shm` sidecar files over SMB).
- Move, copy, or back up a folder and its cache travels right alongside the photos.
- Delete an `image_cache.db` file and nothing is lost — PhotoDigest rebuilds it lazily as you browse, and your original images are never touched.
- Open the cache with any standard SQLite tool if you want to inspect or script against your own metadata.

### 2. Lossless, Windows-Native EXIF & XMP Ratings
Ratings are never trapped inside a sidecar file or proprietary app database. Pressing `1`–`5` writes standard tags straight into the image header without re-encoding pixel data:
- `EXIF:Rating` (`0x4746`)
- `EXIF:RatingPercent` (`0x4749` — Windows Explorer's exact `0, 1, 25, 50, 75, 99` scale)
- `XMP:Rating`

Your ratings immediately appear in Windows File Explorer and remain compatible with Lightroom, digiKam, and other standards-compliant tools.

### 3. Engineered Specifically for Large Folders & Windows SMB/NAS Shares
PhotoDigest treats network shares (`\\server\share`) as a first-class citizen, not an afterthought:
- **Zero-base64 binary streaming (`pdimg://`):** Cached JPEG previews flow straight from SQLite into WebView2 without base64 encoding or JSON serialization overhead.
- **512 MiB pooled read cache:** Pooled read-only SQLite connections keep up to ~1,000 cached previews per directory warm in RAM (allocating only what is actually read), while disabling `mmap` on UNC/SMB paths to avoid Windows in-page errors if a network share drops.
- **Single-pass directory reads:** Expanding folders with subfolders and opening large image folders minimize SMB round trips instead of probing every file and subdirectory repeatedly.
- **Pooled single-transaction writes:** Cache updates commit in a single transaction per photo to reduce journal churn on network storage.
- **No black flash on uncached photos:** Stepping into an uncached folder keeps the previous frame visible until the next image is decoded, serves the original right away, and transcodes the cached previews in the background from the same in-memory bytes (avoiding a second network read).
- **Smart, prioritized background cache scanner:** Quietly warms the library in the background — prioritizing photos radiating outward from the photo you're viewing, then the rest of the current folder, then nearby folders by directory-tree distance — automatically yielding whenever you navigate and stopping cleanly at 100%. The header shows live `(cached/total cached)` progress as a folder fills in.
- **Opt-in performance diagnostics:** A rotating diagnostic log (`%APPDATA%\PhotoDigest\perf.log`, disabled by default) can be toggled in **Settings → General** to pinpoint slow folder opens, SMB reads, cache writes, or viewer transitions.

### 4. NAS-Safe, Undoable Deletion (`.recycle_bin/`)
Deleting a file over SMB/NAS normally bypasses the Windows Recycle Bin and permanently erases it. PhotoDigest instead moves deleted photos atomically into a `.recycle_bin/` folder at the root of your library alongside a `manifest.json` log. Press `Backspace` to undo a rating change or restore a deleted photo right back to its original folder — even across sessions.

### 5. Lightweight Native Desktop Footprint
Built on **Tauri 2 (Rust + WebView2)**, PhotoDigest ships as compact standalone Windows `.exe` / `.msi` installers with zero bundled Chromium/Node.js runtime, no cloud account requirement, no telemetry, and full GPLv2 source transparency. All filesystem, SQLite, and image operations run asynchronously off the UI thread so the interface stays responsive.

---

## What Value It Adds

- **Turns photo culling from a chore into muscle memory:** Single-keystroke rating and deletion (`1–5`, `Delete`, `Backspace`, `←/→`) inside a focused 1920×1080-tuned viewer and contact-sheet grid lets you triage hundreds of photos in minutes.
- **Future-proofs your personal archive:** Standard image files, standard EXIF/XMP ratings, and standard SQLite caches mean your years of curation stay readable decades from now — with or without PhotoDigest.
- **Protects irreplaceable photos on network storage:** Lossless metadata updates, recoverable `.recycle_bin/` deletes, and read-only SQLite browsing reduce the risk of accidental loss or file corruption on home servers and NAS drives.
- **Makes remote archives feel local:** Combining local RAM page caching, binary streaming, sequential neighbor preloading, and prioritized background warming eliminates most of the latency of browsing large SMB folders.
- **Adapts to how you work:** Follow your OS theme or toggle Light / Dark / System anytime, tune preview cache resolution (1280px–2560px or custom) and JPEG quality to balance sharpness vs. disk space, and inspect live EXIF/XMP metadata only when you want it.

---

## Key Features at a Glance

- **Dual views:** Snapshot contact-sheet grid and distraction-free single-image viewer (`G` / `V`).
- **Star-rating filters:** Quickly isolate Unrated or `1★`–`5★` photos in any folder.
- **Collapsible EXIF & XMP inspector:** View file dimensions, dates, camera/lens details, exposure settings, rating tags, and cache metadata (`I`).
- **Lazy directory tree:** Expands on demand with configurable Name or Date sorting so massive libraries open immediately.
- **Cache management tools:** Inspect per-folder cache stats, rebuild the current folder or entire library, and start/pause the prioritized background scanner from **Settings → Disk Cache**.
- **Opt-in diagnostic logging:** Toggle **Settings → General → Enable Performance Diagnostic Log** to record timings to `%APPDATA%\PhotoDigest\perf.log` (rotates automatically at 5 MB, with a one-click **Clear Log** button).
- **Light / Dark / System themes:** Automatically tracks `prefers-color-scheme` with an instant switcher.

## Keyboard Shortcuts

| Key | Action |
| --- | --- |
| `1` – `5` | Set EXIF/XMP star rating (1–5) and advance to the next photo |
| `0` | Clear rating (0 stars) on current photo |
| `Delete` | Move photo to `.recycle_bin/`, update `image_cache.db`, and advance |
| `Backspace` | Undo last rating change or undelete last deleted photo and jump back |
| `←` / `→` | Navigate to previous / next photo |
| `Enter` | Open selected photo in Single-Image Viewer |
| `Esc` | Return to Snapshot Grid view or close modal |
| `G` / `V` | Switch between Grid and Viewer modes |
| `I` | Toggle EXIF & XMP metadata inspector |

## Per-Directory Cache Schema (`image_cache.db`)

Each directory automatically creates and incrementally updates an `image_cache.db` SQLite database:

```sql
CREATE TABLE images (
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

CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
```

## Running Locally (Web Preview)

```bash
npm install
npm run dev
```

Open `http://localhost:3000`. On first launch, a real sample photo library is seeded inside `./sample-library/` with authentic EXIF metadata and per-directory `image_cache.db` files.

## Get the Windows Installer (No Node.js or Rust Required)

GitHub Actions automatically builds standalone Windows `.exe` (NSIS) and `.msi` installers on every push to `main` (and via the manual **Run workflow** button):

1. Open your repository on GitHub and click the **Actions** tab.
2. Select the latest **Windows Installer Build** run (or click **Run workflow**).
3. Under **Artifacts**, download **PhotoDigest-Windows-Installers**, unzip it, and run the `.exe` or `.msi` installer on your Windows PC.

### Building & Testing Locally (Optional)

1. Install [Rust](https://rustup.rs/), Node.js 24+, and the Windows WebView2 runtime.
2. Install dependencies and verify the frontend:
   ```bash
   npm install
   npm run lint
   npm run build
   ```
3. Run the Rust unit test suite (`exif`, `cache`, `commands`, `scanner`, and `perf_log`):
   ```bash
   cargo test --manifest-path src-tauri/Cargo.toml
   ```
4. Build the Windows `.msi` and NSIS `.exe` installers:
   ```bash
   npx @tauri-apps/cli@2 build
   ```

The `src-tauri/` directory contains the full native Rust backend (`rusqlite` per-directory `image_cache.db`, zero-base64 `pdimg://` protocol handler, lossless EXIF/XMP rating writer, prioritized background scanner, opt-in rotating performance logger, `.recycle_bin` undo/undelete, and native Windows folder picker).

## Roadmap

- **Archive Mirror / Backup:** Incremental sync across drives or NAS shares, skipping `.recycle_bin/` and optionally excluding `image_cache.db`.
- **Slideshow Transcoder:** Batch export of rated subsets (e.g., 4★+) resized to display presets with orientation baked in.
- **External Python Bulk Rename Integration:** Launch your configured Python rename script against the active directory and automatically reconcile `image_cache.db`.

## License & Publishing

Before publishing on GitHub, replace the stub `LICENSE` file with the verbatim GPLv2 text from the FSF:

```bash
curl -fsSL https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt -o LICENSE
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for development conventions and pull request guidelines.
