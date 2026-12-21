# TD-Tool (Technical Director's Tool)

A fast, cross-platform desktop suite built in Rust for 3D, VFX, and post-production workflows. TD-Tool combines a ProRes/EXR **Media Viewer** (color management, `.cube` LUTs, scopes, and A/B compare), an IDE-style **Projects** workspace and starter-file builder, a **Batch Transcoder** (with burn-ins, slates, watermarks, and delivery spec checks), a multi-renderer **CLI Render Queue**, a **Sequence Health Checker**, a **Sequence Renamer**, checksum-verified **Folder Sync**, an Automator-style **Flow** pipeline builder, and studio **Utilities** into a single lightweight native app for macOS, Windows, and Linux.

## Features

### 1. Project Builder (Project OS)
- **Multiple Folder Templates**: Ships with **3D Project** (`Blender`, `Render`, `Textures`, `SourceImages`, `Reference`, `CompEdit`), **VFX Project**, and **Motion Graphics**, plus custom user templates saved persistently.
- **Interactive Tree Editor**: Add nested or top-level folders, rename, remove, sort alphabetically (`A–Z`), and catch duplicate/invalid folder names automatically.
- **Starter Files, Headless Blender & Programmatic Textures**: Check off files from a file-driven Templates library folder (`.blend`, `.drp`, `.cv`, `.nk`, `.aep`, etc.), auto-configure a new `.blend` render path via headless Blender CLI, and generate programmatic textures (including OpenEXR with configurable `None`/`RLE`/`ZIP16`/`PIZ`/`PXR24` compression, UV Checker grids, and flat normal maps).
- **Project History & Native Launcher**: Tracks created or imported projects so you can launch project files directly into their native apps (removing from history never touches files on disk).
- **Companion Blender Addons**: Ships with `blender-addons/td_tool_collect_assets.py` (asset collector + relative path remapper) and `blender-addons/td_tool_dependency_check.py` (addon dependency manifest exporter/verifier).
- **Unified Presets Across Every Tab**: Every tab (**Media Viewer**, **Transcoder**, **Project Builder**, **Render Queue**, **Sequence Renamer**, **Folder Sync**) supports saving, applying, and deleting persistent named presets.

### 2. Folder Sync & Transfer Integrity
- **XXH3-64 Checksum-Verified Transfers & Partial Resume**: Pure Rust engine verifies every copied/updated file bit-for-bit with streaming `XXH3-64` checksums and stages transfers to `.tdpart` files so interrupted transfers resume cleanly from the last written byte.
- **Simultaneous Multi-Destination Fan-Out**: Copy a single source to multiple destination folders simultaneously (e.g. RAID + Dropbox + shuttle drive) in parallel.
- **Production Transfer Reports**: Export timestamped Markdown (`.md`), CSV (`.csv`), or JSON transfer reports documenting every transferred file, size, XXH3 checksum, verification status, and throughput (MB/s).
- **Recoverable Quarantine & Persistent Undo**: Optionally quarantine deleted or overwritten files into a persistent recovery history so displaced files can be restored even across app restarts.
- **External `rsync` CLI Mode**: Optionally switch to system or custom-path `rsync` (with `-av`, `--delete`, `--partial`, `--checksum`, `-E` macOS extended attributes, `--dry-run`, custom flags, live stdout/stderr streaming, and Stop).

### 3. Sequence Renamer
- **Sequential Mode**: Base name, Start #, Step, Zero-padding, and Separator (`_`, `-`, `.`, or none).
- **Existing Name Mode**: Prefix, Suffix, and Find & Replace (plain text or regular expressions), handling multi-dot filenames safely.
- **Live Dry-Run Preview Table**: Shows exact before/after names with natural sorting (`img_2.exr` before `img_10.exr`), extension filtering, and automatic conflict/overwrite detection.
- **Copy or In-Place + Persistent Undo**: Safe two-phase rename supports overlapping frame shifts (e.g. `001..010` -> `002..011`), and **Undo Last Batch** persists across app restarts (`rename_undo_history.json`) to reverse completed operations cleanly.
- **Drag & Drop**: Drop any folder (or file inside a folder) directly onto the panel.

### 4. Render Queue (Resilient CLI Batching)
- **Renderer-Agnostic CLI Batching**: Built-in profiles and auto-detection for **Blender**, **Autodesk Maya (`Render`)**, **Houdini (`husk`)**, **Cinema 4D (`Commandline`)**, **Arnold (`kick`)**, **After Effects (`aerender`)**, **Nuke (`-x`)**, and **Custom CLI** (with `{scene}`, `{output}`, `{output_dir}`, `{start}`, `{end}`, `{step}`, and `{frame}` placeholders). Remembers each renderer's executable path independently.
- **Auto-Resume, Skip Verified Frames & Automatic Retries**: Persists active queue state to disk so interrupted sessions prompt to resume on launch; verifies existing frames on disk (`verify_frame_file`) to skip already-completed valid frames; automatically retries failed frames up to a configurable max retry count before logging and continuing.
- **Live ETA & Historical Render Stats**: Tracks completed frame timings per renderer in persistent history to display live rolling ETA during renders and historical average seconds/frame estimates before launch.
- **Saved Custom Flag Presets**: Save, update, apply, and delete named custom flag combinations (including optional engine & output pattern) per renderer, persisted automatically in settings.
- **Flexible Frame & Engine Controls**: Scene Range, Single Frame, or Frame Range (start/end/step), plus renderer-specific engine selection (e.g. Cycles/EEVEE, Maya Arnold/SW/V-Ray/RenderMan/Redshift, Houdini Karma CPU/XPU/Storm).
- **Drag & Drop + Mixed-Renderer Queue**: Mix jobs from different renderers in one queue, reorder pending jobs, retry failed jobs, stop an active render cleanly, and monitor live stdout/stderr output.

### 5. Sequence Health Checker
- **Parallel Multi-Core Sequence Audit**: Scans EXR, PNG, TIFF, JPEG, WebP, BMP, and TGA image sequences across all CPU cores to detect **missing frames**, **duplicate frame numbers**, **zero-byte files**, **corrupt/unreadable frames**, **inconsistent resolutions or bit depths / channel counts**, **near-black frames**, and **consecutive frozen frames**.
- **Presets & Filterable Diagnostics**: Ships with persistent presets (*Strict VFX Audit*, *Fast Gap & Corrupt Scan*, *Black & Frozen Check*), customizable luma/delta thresholds, optional expected start/end frame bounds, and filter pills per issue category.
- **One-Click Re-Render Handoff**: Compacts bad frames into minimal contiguous spans (e.g. `1003, 1005-1008`) and sends them directly into the **Render Queue** tab ready to re-render.

### 6. Batch Transcoder & Review Delivery
- **Video → Video (FFmpeg)**: One-click presets tailored for TD workflows — **Client Review MP4 (Burn-in + Slate)**, QuickTime ProRes → **MP4 H.264** (`libx264`, `yuv420p`, `+faststart`), **MP4 H.265 / HEVC** (`libx265`, Apple-compatible `hvc1` tag), **ProRes 422 / 422 HQ / 4444**, and **WebM VP9** — with adjustable CRF quality, resolution scaling, audio mode, and custom FFmpeg flags.
- **Review & Delivery Tools**: Integrated customizable **Burn-Ins** (filename, version tag, SMPTE timecode, frame counter, top/bottom positioning), **Head Slate Generation** (configurable duration, show, shot, artist, date, FPS, resolution, notes), and **Watermarking** (translucent text or PNG logo overlay with opacity & placement controls).
- **Delivery Specification Validator**: Audit finished movies against *Client Review (1080p H.264 MP4)*, *Broadcast Master (1080p24 ProRes MOV)*, or *4K UHD Delivery* specs with per-rule Pass/Fail checks (container, codec, resolution, even dimensions, framerate, duration).
- **Image Sequence → Video (FFmpeg)**: Auto-detects numbered image sequences (`shot010_%04d.exr`, start frame, padding) in any folder, supports standard frame rates (`23.976`–`60` fps), and includes an optional EXR sRGB gamma toggle.
- **Image → Image (Built-In Rust Engine)**: Batch-converts between PNG, JPEG, WebP, TIFF, BMP, TGA (plus OpenEXR/GIF inputs) with quality control and Lanczos3 resizing — works out of the box with no external binaries required.
- **Drag & Drop + Queue Controls**: Drop videos, images, or sequence folders straight onto the panel, monitor live output logs, retry failed jobs, or cancel mid-batch.

### 7. Advanced Media Viewer
- **Video & MultiLayer EXR / Sequence Playback**: Plays QuickTime ProRes (`.mov`), MP4, MKV, AVI, WebM, and MXF videos via streaming FFmpeg BGRA decode, plus PNG/EXR/JPEG/TIFF/WebP/TGA image sequences natively in pure Rust.
- **EXR Layer / AOV & Channel Isolation**: Automatically inspects MultiLayer OpenEXR headers (`Combined`, `Diffuse`, `Specular`, `Normal`, `Depth`, etc.), decodes selected layers in true scene-linear `f32` HDR precision, and isolates `RGB`, `R`, `G`, `B`, `A`, or `Y` (Luma) channels.
- **Pure-Rust Color Management, Exposure, Gamma & `.cube` LUTs**: Built-in **ACES Filmic**, **AgX**, **Rec.709**, **Linear → sRGB**, and **Bypass** view transforms (zero C++ OpenColorIO dependency), interactive **Exposure (`±6 EV`)** and **Gamma** controls, plus 1D & 3D Adobe/Resolve `.cube` LUT loading with trilinear interpolation.
- **A/B Comparison, Wipe & Difference**: Load a second video, sequence, or still as Source B and compare with interactive draggable **A/B Wipe**, **Difference (`|A - B|` with `1x`/`4x`/`8x` gain)**, **Side-by-Side**, or **B Only**.
- **Live Scopes & HDR Pixel Inspector**: Collapsible drawer with real-time **RGB + Luma Histogram**, **RGB Waveform Monitor (0–100 IRE)**, **Rec.709 Vectorscope** (with skin-tone line & broadcast color targets), and live hover **Pixel Inspector** showing `(x, y)`, `#HEX`, 8-bit RGB, and raw scene-linear HDR float values.
- **RAM-Cached Playback, Zoom & Transport**: Up to 240-frame RAM pre-cache with scrubber coverage indicator, interactive Zoom menu (`Fit`, `200%`–`25%`) + pan, explicit FPS selector (`12`–`60` or custom), and full transport controls (`Space`, `Left`/`Right`, `Home`/`End`, `[`/`]` EV, `S` scopes).

### 8. Flow (Automator-Style Workflow Builder)
- **Vertical Pipeline Builder**: Stack, reorder, enable/disable, and save multi-step studio workflows combining **Project Builder**, **Render Queue**, **Health Checker**, **Transcoder**, **Sequence Renamer**, **Folder Sync**, and **Delivery Spec Validator**.
- **Saved Tab Presets + Overrides + Auto-Chaining**: Every step invokes any saved preset from its respective tab with per-step path/frame overrides and automatic data chaining (passing project root, render output folder, and transcoded movie paths cleanly from one step to the next).
- **Built-In Workflow Presets**: Ships with *Render → Audit → Review MP4 → Sync*, *Project Kickstart + Textures*, and *Audit → Rename → Delivery Check*, plus custom persistent workflow saving.

### 9. TD Utilities Suite
- **Studio Calculators**: Live **Storage & Render-Time Calculator** (EXR/PNG/ProRes/H.264 sizes, data rate, multi-node wall-clock ETA), **Timecode & Frame-Rate Calculator** (Frames ↔ SMPTE TC ↔ Seconds + FPS retiming), and **Aspect Ratio & Resolution Scaler** (even-pixel proportional scaling).
- **XXH3 Duplicate Asset Finder**: Scans directories by size pre-filter + parallel `XXH3-64` hashing to surface duplicate assets, reclaimable bytes, and one-click duplicate cleanup (preserving original copies).
- **LUT Preview & Converter**: Inspect any `.cube` 1D/3D LUT with a live split Original/LUT reference chart, resample to `17³` / `33³` / `65³` 3D `.cube` files, or bake a `512×512` Level-8 **HaldCLUT PNG**.
- **Batch Metadata Editor & FFmpeg Command Generator**: Lossless FFmpeg `-c copy` metadata tagging across batches of movies, plus an 8-recipe interactive **FFmpeg Command Generator** with one-click clipboard copy.

## Architecture (AI-Maintainable Layout)

```text
TD_Tool/
├── Cargo.toml                         # Cargo workspace (edition 2024)
├── blender-addons/                    # Companion Blender 4.x+ asset collector & dependency checker
└── crates/
    ├── td-core/                       # Pure Rust business logic (no GUI deps, fast unit tests)
    │   └── src/
    │       ├── color_engine.rs        # Pure-Rust ACES Filmic, AgX, Rec.709 & 1D/3D .cube LUT engine
    │       ├── config.rs              # OS-standard JSON settings persistence
    │       ├── flow.rs                # Automator-style vertical pipeline engine & data chaining
    │       ├── health_check.rs        # Parallel sequence auditor & compact re-render range builder
    │       ├── presets.rs             # Unified per-tab persistent PresetStore
    │       ├── project_builder.rs     # Folder tree templates, sorting, validation
    │       ├── project_os.rs          # File-driven templates, EXR/PNG texture generator, Blender CLI
    │       ├── renamer.rs             # Natural sort, dry-run planning, two-phase rename & persistent undo
    │       ├── render_queue.rs        # Multi-renderer CLI queue, auto-resume, skip verified, retries & stats
    │       ├── scopes.rs              # Live RGB Histogram, Waveform Monitor, Vectorscope & HDR Inspector
    │       ├── sync.rs                # XXH3-64 verified multi-dest sync, .tdpart resume, reports & quarantine
    │       ├── transcoder.rs          # Batch FFmpeg/Rust transcoder, burn-ins, slate, watermark & spec check
    │       ├── utilities.rs           # Calculators, XXH3 duplicate finder, LUT converter, metadata & FFmpeg gen
    │       └── viewer.rs              # ProRes/video streaming, MultiLayer EXR AOV decode & A/B compositing
    └── td-app/                        # GPUI + gpui-kit desktop application
        └── src/
            ├── main.rs                # App startup, macOS Open With handler, window bounds, theme init
            ├── app.rs                 # Sidebar shell, 9 tabs, cross-tab handoff & Studio Theme menu
            ├── themes.rs              # Blender Dark, Atom One Dark, Studio Dark & Studio Light themes
            ├── ui_helpers.rs          # Reusable studio cards, badges, banners, log console
            └── panels/                # One self-contained GPUI panel per tab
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
