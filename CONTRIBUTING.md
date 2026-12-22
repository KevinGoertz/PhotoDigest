# Contributing to PhotoDigest

Thank you for your interest in contributing to **PhotoDigest**! Every contribution helps make local picture archive management faster, safer, and more reliable.

## Licensing

By submitting a pull request, you agree that your contributions will be licensed under the **GNU General Public License Version 2 (`GPL-2.0-only`)**, matching the rest of this repository.

## Development Setup

1. Fork and clone the repository.
2. Install dependencies:
   ```bash
   npm install
   ```
3. Start the full-stack dev environment:
   ```bash
   npm run dev
   ```
4. For native Windows desktop builds, also install the Rust toolchain and `tauri-cli` v2, then run `cargo tauri dev`.

## Code & Design Conventions

- **TypeScript & React:** Functional components, strict types, no unused imports or dead controls.
- **Lossless Metadata:** Rating edits must update `EXIF:Rating` (`0x4746`), `EXIF:RatingPercent` (`0x4749`), and `XMP:Rating` atomically without re-encoding image pixel data.
- **Cache Safety:** Any filesystem mutation (rename, rate, delete, restore) must update the enclosing folder's `image_cache.db` and preserve `.recycle_bin/manifest.json` consistency.
- **Dual Theme:** New UI components must support both light and dark modes via semantic CSS variables or Tailwind `dark:` variants.
- **Verification:** Run `npm run lint` and `npm run build` before opening a pull request.

## Pull Request Checklist

- [ ] Clearly describes the problem solved and steps to verify.
- [ ] Keyboard shortcuts (`1–5`, `0`, `Delete`, `Backspace`, arrows, `Enter`, `Esc`) remain responsive.
- [ ] Both Light and Dark themes render with legible contrast.
- [ ] No sample user photos, `.recycle_bin/`, or `image_cache.db` files are committed.
