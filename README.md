# TD-Tool (Technical Director's Tool)

A cross-platform **Rust + GPUI** rebuild of [`renderwalk/TD-Tool`](https://github.com/renderwalk/TD-Tool), originally written in Python 2.6 + wxPython.

Built for macOS, Windows, and Linux as a single native GPU-accelerated binary with zero runtime dependencies.

## Features

### 1. Project Builder
- **Multiple Folder Templates**: Ships with **3D Project** (`Blender`, `Render`, `Textures`, `SourceImages`, `Reference`, `CompEdit`), **VFX Project**, and **Motion Graphics**, plus custom user templates saved persistently.
- **Interactive Tree Editor**: Add nested or top-level folders, rename, remove, sort alphabetically (`A–Z`), and catch duplicate/invalid folder names automatically.
- **Live Creation Preview**: Inspect every relative path with `[NEW]` vs `[EXISTS]` badges before writing to disk.

### 2. Folder Sync
- **Built-In Cross-Platform Engine**: Pure Rust directory mirroring that works identically on macOS, Windows, and Linux — no `rsync` installation required. Compares size and modification timestamps, supports dry-run previews, optional `--delete`, timestamp preservation, exclude patterns, live progress, and instant cancellation.
- **External `rsync` CLI Mode**: Optionally switch to system or custom-path `rsync` (with `-av`, `--delete`, `-E` macOS extended attributes, `--dry-run`, custom flags, live stdout/stderr streaming, and Stop).

### 3. Sequence Renamer
- **Sequential Mode**: Base name, Start #, Step, Zero-padding, and Separator (`_`, `-`, `.`, or none).
- **Existing Name Mode**: Prefix, Suffix, and Find & Replace (plain text or regular expressions), handling multi-dot filenames safely.
- **Live Dry-Run Preview Table**: Shows exact before/after names with natural sorting (`img_2.exr` before `img_10.exr`), extension filtering, and automatic conflict/overwrite detection.
- **Copy or In-Place + Undo**: Safe two-phase rename supports overlapping frame shifts (e.g. `001..010` -> `002..011`), and **Undo Last Batch** cleanly reverses completed operations.
- **Drag & Drop**: Drop any folder (or file inside a folder) directly onto the panel.

### 4. Render Queue
- **Renderer-Agnostic CLI Batching**: Built-in profiles and auto-detection for **Blender**, **Autodesk Maya (`Render`)**, **Houdini (`husk`)**, **Cinema 4D (`Commandline`)**, **Arnold (`kick`)**, **After Effects (`aerender`)**, **Nuke (`-x`)**, and **Custom CLI** (with `{scene}`, `{output}`, `{output_dir}`, `{start}`, `{end}`, `{step}`, and `{frame}` placeholders). Remembers each renderer's executable path independently.
- **Saved Custom Flag Presets**: Save, update, apply, and delete named custom flag combinations (including optional engine & output pattern) per renderer, persisted automatically in settings.
- **Flexible Frame & Engine Controls**: Scene Range, Single Frame, or Frame Range (start/end/step), plus renderer-specific engine selection (e.g. Cycles/EEVEE, Maya Arnold/SW/V-Ray/RenderMan/Redshift, Houdini Karma CPU/XPU/Storm).
- **Drag & Drop + Mixed-Renderer Queue**: Mix jobs from different renderers in one queue, reorder pending jobs, retry failed jobs, stop an active render cleanly, and monitor live stdout/stderr output.

### 5. Batch Transcoder
- **Video → Video (FFmpeg)**: One-click presets tailored for TD workflows — QuickTime ProRes → **MP4 H.264** (`libx264`, `yuv420p`, `+faststart`), **MP4 H.265 / HEVC** (`libx265`, Apple-compatible `hvc1` tag), **ProRes 422 / 422 HQ / 4444**, and **WebM VP9** — with adjustable CRF quality, resolution scaling, audio mode, and custom FFmpeg flags.
- **Image Sequence → Video (FFmpeg)**: Auto-detects numbered image sequences (`shot010_%04d.exr`, start frame, padding) in any folder, supports standard frame rates (`23.976`–`60` fps), and includes an optional EXR sRGB gamma toggle.
- **Image → Image (Built-In Rust Engine)**: Batch-converts between PNG, JPEG, WebP, TIFF, BMP, TGA (plus OpenEXR/GIF inputs) with quality control and Lanczos3 resizing — works out of the box with no external binaries required.
- **Drag & Drop + Queue Controls**: Drop videos, images, or sequence folders straight onto the panel, monitor live output logs, retry failed jobs, or cancel mid-batch.

### 6. Media Viewer
- **Video & Image Sequence Playback**: Plays QuickTime ProRes (`.mov`), MP4, MKV, AVI, WebM, and MXF videos via streaming FFmpeg BGRA decode, plus PNG/EXR/JPEG/TIFF/WebP/TGA image sequences natively in pure Rust.
- **Explicit Framerate Control**: Change sequence or playback framerate live via presets (`12`, `23.976`, `24`, `25`, `29.97`, `30`, `48`, `60`) or any custom FPS value.
- **Transport Deck & Scrubber**: Play/Pause (`Space`), Rewind to Start (`Home`), Fast Forward to End (`End`), Frame Backward/Forward (`Left`/`Right`), Loop toggle, click-and-drag timeline scrubber, SMPTE timecode HUD, and preview scale selector (`720p Fast`, `1080p`, `Full Res`).

## Architecture (AI-Maintainable Layout)

```text
TD_Tool/
├── Cargo.toml                         # Cargo workspace (edition 2024)
└── crates/
    ├── td-core/                       # Pure Rust business logic (no GUI deps, fast unit tests)
    │   └── src/
    │       ├── config.rs              # OS-standard JSON settings persistence
    │       ├── project_builder.rs     # Folder tree templates, sorting, validation
    │       ├── sync.rs                # Pure-Rust sync engine + external rsync runner
    │       ├── renamer.rs             # Natural sort, dry-run planning, two-phase rename & undo
    │       └── render_queue.rs        # Blender/CLI argv builder, auto-detection, queue runner
    └── td-app/                        # GPUI + gpui-kit desktop application
        └── src/
            ├── main.rs                # App startup, window bounds, theme init
            ├── app.rs                 # Sidebar shell, tab routing, Dark/Light theme toggle
            ├── ui_helpers.rs          # Reusable studio cards, badges, banners, log console
            └── panels/
                ├── project_builder.rs # Panel 1 UI
                ├── sync_panel.rs      # Panel 2 UI
                ├── renamer_panel.rs   # Panel 3 UI
                └── render_queue.rs    # Panel 4 UI
```

## Building & Running

Requires [Rust](https://rustup.rs) (stable toolchain).

```bash
# Run core unit tests
cargo test -p td-core

# Run the desktop application (debug)
cargo run -p td-tool

# Build an optimized release binary
cargo build --release -p td-tool

# Package a macOS .app bundle (no Terminal window on launch)
./scripts/bundle-macos.sh
open dist/TD-Tool.app
```

### Packaging (No Terminal Window)
- **macOS**: Run `./scripts/bundle-macos.sh` to build `dist/TD-Tool.app` (complete with `Info.plist`, Retina support, custom `.icns` icon, and ad-hoc code signature). Drag `dist/TD-Tool.app` into `/Applications` to launch from Finder or Spotlight.
- **Windows**: `crates/td-app/src/main.rs` enables `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`, so `cargo build --release -p td-tool` produces a pure GUI `.exe` with no console window.
- **Linux**: Install `assets/td-tool.desktop` into `~/.local/share/applications/` (with `Exec=` pointing to your release binary).

### Publishing a GitHub Release
Push a version tag (`v*`) to trigger `.github/workflows/release.yml`, which automatically builds and publishes macOS (`arm64`), Windows (`x86_64`), and Linux (`x86_64`) archives to GitHub Releases:

```bash
git tag v0.2.0
git push origin v0.2.0
```

### Platform Notes
- **macOS**: Uses Metal via GPUI. `.app` bundles picked in Render Queue automatically resolve to their inner `Contents/MacOS/` binary.
- **Windows**: Uses DirectX / wgpu via GPUI. Built-in Folder Sync works natively with no WSL or external tools.
- **Linux**: Uses Vulkan / wgpu (Wayland or X11) via GPUI.
- **Settings file**: Saved automatically to your OS config directory (`~/Library/Application Support/com.renderwalk.TD-Tool/config.json` on macOS, `%APPDATA%\renderwalk\TD-Tool\config\config.json` on Windows, `~/.config/td-tool/config.json` on Linux).
