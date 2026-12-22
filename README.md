# PhotoDigest

A fast, open-source picture library manager built for reviewing, rating, and managing large local photo archives on Windows.

- **License:** GNU GPLv2 (`GPL-2.0-only`)
- **Desktop Stack:** Tauri 2 (Rust backend + React/TypeScript/WebView2 frontend)
- **Live Preview Stack:** Express + Vite + `sql.js` + `sharp` (shares the exact same UI)

## Highlights

- **Keyboard-first culling:** Review photos rapidly in a 1920×1080-tuned single-image viewer or snapshot contact-sheet grid.
- **Windows-compatible EXIF & XMP ratings:** Losslessly writes `EXIF:Rating` (`0x4746`), `EXIF:RatingPercent` (`0x4749` — `0, 1, 25, 50, 75, 99`), and `XMP:Rating` without re-encoding image pixel data.
- **Per-directory SQLite cache (`image_cache.db`):** Each folder maintains its own portable SQLite cache storing file metadata, ratings, EXIF JSON, 360px grid thumbnails, and configurable-resolution viewer previews.
- **Safe library-root recycle bin (`.recycle_bin/`):** Deleting moves files atomically to `.recycle_bin/` at the top of your library with a `manifest.json` log, enabling instant `Backspace` undo/undelete across sessions and on NAS shares.
- **Dual light/dark theme:** Follows your system default (`prefers-color-scheme`) with an instant System / Light / Dark switcher.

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

### Building Locally (Optional)

1. Install [Rust](https://rustup.rs/), Node.js 20+, and the Windows WebView2 runtime.
2. Install the Tauri CLI:
   ```bash
   cargo install tauri-cli --version "^2"
   ```
3. Build the Windows `.msi` and NSIS `.exe` installers:
   ```bash
   cargo tauri build
   ```

The `src-tauri/` directory contains the full native Rust backend (`rusqlite` per-directory `image_cache.db`, lossless EXIF/XMP rating writer, `.recycle_bin` undo/undelete, and native Windows folder picker).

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
