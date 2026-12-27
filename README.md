# Smart Speed for VLC

[![Platform](https://img.shields.io/badge/platform-Windows%2064--bit-0078D4?style=flat-square)](https://www.videolan.org/vlc/)
[![VLC](https://img.shields.io/badge/VLC-3.0.x%20(ABI%203__0__0f)-FF8800?style=flat-square)](https://www.videolan.org/vlc/)
[![Rust](https://img.shields.io/badge/Rust-zero%20external%20crates-B7410E?style=flat-square)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/license-LGPL--2.1--or--later-22C55E?style=flat-square)](LICENSE)
[![Download](https://img.shields.io/badge/Download-v0.2.0%20Installer%20(2.8%20MB)-3B82F6?style=flat-square)](https://github.com/Ragapt123/vlc-smart-speed/releases/download/v0.2.0/SmartSpeed-VLC-Installer.exe)

**Smart Speed for VLC** is a free, open-source, **100% local & offline** adaptive playback speed plugin for **VLC media player 3.0 (Windows 64-bit)** written in pure Rust (**zero external crates**). It uses the bundled **Silero VAD v5** AI voice activity detector to automatically keep spoken dialogue at exact **`1.00x`** while smoothly speeding up non-dialogue scenes, silence, action sequences, and pauses up to **`4.00x`** — with an Indian-movie title montage & song skipper, embedded MKV/MP4 subtitle fusion, a VLC-only dark graphite overlay, compact strip mode, and an opt-in movie heat-map scanner.

> [!TIP]
> **Quick Download (Windows 64-bit, No Admin Required):**
> - **[Download `SmartSpeed-VLC-Installer.exe` (v0.2.0, ~2.8 MB)](https://github.com/Ragapt123/vlc-smart-speed/releases/download/v0.2.0/SmartSpeed-VLC-Installer.exe)**
> - **[All Releases & Standalone DLL (`libsmart_speed_plugin.dll`)](https://github.com/Ragapt123/vlc-smart-speed/releases/tag/v0.2.0)**

> [!NOTE]
> Independent third-party plugin — **not affiliated with or endorsed by VideoLAN / VLC**.

## Contents
- [Screenshots](#screenshots)
- [Key Features](#key-features)
- [How It Works](#how-it-works)
- [Pace Modes](#pace-modes)
- [Keyboard Shortcuts](#keyboard-shortcuts-active-only-while-vlc-is-focused)
- [Installation](#installation)
- [Uninstallation](#uninstallation)
- [Building from Source](#building-from-source)
- [FAQ](#faq)
- [Local Files & Privacy](#local-files--privacy)
- [Project Structure](#project-structure)
- [License & Third-Party Notices](#license--third-party-notices)

---

## Screenshots

| Full Overlay (ON) | Custom Mode (`1x` Quick-Reset) |
| :---: | :---: |
| ![Smart Speed full overlay](docs/screenshots/overlay-full.png) | ![Smart Speed custom mode](docs/screenshots/overlay-custom.png) |

| Feedback Drawer (Multi-Point) | Starts OFF by Default |
| :---: | :---: |
| ![Smart Speed feedback drawer](docs/screenshots/overlay-feedback.png) | ![Smart Speed off by default](docs/screenshots/overlay-off.png) |

| Compact Strip (ON) | Compact Strip (OFF) |
| :---: | :---: |
| ![Compact mode ON](docs/screenshots/compact-on.png) | ![Compact mode OFF](docs/screenshots/compact-off.png) |

### Timeline Heat-Map Strip & Offline Installer

![Timeline heat-map legend strip](docs/screenshots/timeline-heatmap.png)

![Smart Speed Windows installer](docs/screenshots/installer.png)

---

## Key Features

- **Offline AI Dialogue Detection (`Silero VAD v5`)**
  - Runs local `silero_vad.onnx` (**2.2 MB**) on Windows' built-in `C:\Windows\System32\onnxruntime.dll` — zero cloud calls, zero telemetry, zero extra runtime DLLs bundled.
  - Separates **real spoken dialogue** from background music, groans, screaming, laughter, rain, and SFX.
  - Uses center-channel weighting for 5.1 / 7.1 surround tracks and `160 ms` sustained-speech confirmation (`5 × 32 ms` chunks).
  - Automatically falls back to the built-in DSP VAD if ONNX Runtime or the model file is unavailable.
- **Smooth Logarithmic Speed Curve (Up to `4.00x`)**
  - Smooth cosine bell-curve pacing across long non-dialogue stretches (`≥ 18 s` glides smoothly up to `4.00x`).
  - Proportional logarithmic deceleration (`4.0 → 2.9 → 2.1 → 1.5 → 1.0`) paired with tuned VLC `scaletempo` crossfades eliminates `4x → 1x` audio clicks and stutters.
  - **Manual override guard:** if you change playback speed manually in VLC (`=`, `[`, `]`), Smart Speed respects your override and pauses auto-pacing until you pick a mode or toggle **On**.
- **VLC-Window-Only Graphite Overlay & Compact Strip**
  - Crisp, neutral graphite UI (`Adobe Clean` → `Segoe UI Variable Text` → `Segoe UI`), HiDPI & multi-monitor aware, anchored top-left (draggable anywhere).
  - Strictly scoped to VLC's window via `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` — hides automatically when you Alt-Tab away, restores when you return, and releases hotkeys for other apps.
  - **Compact Mode (`182×36`):** collapses the panel and hides the bottom heat-map strip, showing only live playback speed, status dot, and three matching `24×24` vector buttons: **Power (`⏻`)**, **Maximize (`□`)**, and **Close (`×`)**.
  - **Always starts OFF:** Smart Speed always launches disabled on every new VLC run (even if enabled during the previous session) and cleanly joins all threads for DLL unload when VLC closes.
- **Indian-Movie Title Montage & Song Skipper**
  - **Skip montage** *(ON by default)*: detects opening `0:00–5:30` non-dialogue/logo/credit montages and auto-skips with a `-2 s` dialogue safety rewind.
  - **Skip songs** *(OFF by default)*: detects sustained rhythmic songs (bass/dholak/tabla, melody, highs, low silence density, `69–170 BPM` periodicity).
  - **Heat-Map Timeline Strip:** aligns above VLC's bottom seek bar showing speed gradient (teal → blue → yellow → orange → red), **amber** montages, and **magenta** songs. Hover for timestamps; click to seek/skip.
- **Embedded & Sidecar Subtitle Fusion**
  - Zero-crate extractors for **MKV** (`S_TEXT/UTF8`, `S_TEXT/WEBVTT`, `S_TEXT/ASS`/`SSA`) and **MP4/M4V/MOV** (`tx3g`/`text`), plus sidecar `.srt`/`.vtt` files.
  - Strictly **additive OR fusion** — subtitles reinforce speech detection without ever overriding live Silero VAD dialogue.
  - Cached locally in `%APPDATA%\vlc\smart_speed_segments\`.
- **Opt-In Movie Pre-Scan & Rescan (`SSM2`)**
  - Never auto-scans on open — click **Scan movie** only when you want full-movie look-ahead, a complete heat map, and exact remaining ETA.
  - Runs at `THREAD_PRIORITY_LOWEST` in memory (`libvlc` + `smem`, zero disk writes).
  - Saves quantized raw Silero probabilities (`SSM2`) so dragging **Speech Sensitivity** in Custom mode reclassifies the entire movie instantly without rescanning.
  - Click **Rescan** anytime to cancel safely, clear the old map, and watch live progress.
- **Multi-Point Feedback Drawer**
  - Header thumbs-up / thumbs-down buttons open a 3×2 issue drawer (`Too Fast`, `Missed Line`, `Music=Talk`, `Audio Stutter`, `Bad Montage`, `Bad Song`).
  - Stays open so you can log multiple timestamps across a movie; persists segment suppressions (`Bad Montage` / `Bad Song`) per movie and auto-tunes local config parameters.

---

## How It Works

```mermaid
flowchart LR
    A["VLC Audio Output\n(5.1 / 7.1 / Stereo)"] --> B["Center-Channel Downmix\n+ 16 kHz Resampler"]
    B --> C["Silero VAD v5\n(local ONNX Runtime)"]
    D["Embedded MKV/MP4\nor SRT/VTT Subs"] -. "Additive OR" .-> E["Dialogue & Segment\nDecision Engine"]
    C --> E
    C --> F["Music / Montage\nAnalyzer"]
    F --> E
    E --> G["Smooth Log Ramp\n(1.00x – 4.00x)"]
    G --> H["VLC Playback Rate\n+ HUD & Heat Map"]
```

---

## Pace Modes

| Mode | Dialogue Speed | Max Fast Speed | Sensitivity | Pause Hold | Notes |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **Relaxed** | `1.00x` | `2.00x` | `45%` | `1.5s` | Gentlest transitions & cleanest audio |
| **Balanced** *(default)* | `1.00x` | `4.00x` | `50%` | `1.35s` | Smooth `4x` bell curve, best pace & clarity |
| **Turbo** | `1.00x` | `4.00x` | `50%` | `1.25s` | Fastest ramps (slight audio edge possible) |
| **Custom** | `0.75–2.00x` | `1.25–4.00x` | `10–100%` | `0.6–3.5s` | Includes emerald `1x` snap/reset pill & live ETA |

---

## Keyboard Shortcuts *(Active Only While VLC Is Focused)*

| Shortcut | Fallback | Action |
| :--- | :--- | :--- |
| **`Ctrl + Shift + S`** | `Alt + Shift + S` | Toggle overlay & heat-map bar |
| **`Ctrl + Shift + D`** | `Alt + Shift + D` | Toggle Smart Speed **ON / OFF** |

---

## Installation

### Option 1: Single-File Installer *(Recommended — No Admin Required)*
1. Close VLC if it is open.
2. Download **[`SmartSpeed-VLC-Installer.exe` (v0.2.0)](https://github.com/Ragapt123/vlc-smart-speed/releases/download/v0.2.0/SmartSpeed-VLC-Installer.exe)** (or browse [all releases](https://github.com/Ragapt123/vlc-smart-speed/releases/tag/v0.2.0)).
3. Run the installer and click **Install Smart Speed**.
   - Installs per-user to `%LOCALAPPDATA%\VLC-Smart-Speed\plugins\control\`
   - Sets user `VLC_PLUGIN_PATH`
   - Updates `%APPDATA%\vlc\vlcrc` (`extraintf=smart_speed`, `file-caching=300`, smoothed `scaletempo` settings — original backed up)
   - Regenerates VLC's plugin cache via `vlc-cache-gen.exe`
4. Launch VLC and press **`Ctrl + Shift + S`** to open the overlay.

> Supports silent CLI installation: `SmartSpeed-VLC-Installer.exe --silent`

### Option 2: PowerShell Script (After Building)
```powershell
# Per-user (no admin)
.\install.ps1 -UserEnv

# Or system-wide (Administrator PowerShell)
.\install.ps1
```

To launch VLC temporarily without editing global environment variables:
```powershell
.\launch-vlc-smart-speed.ps1 "C:\path\to\movie.mkv"
```

---

## Uninstallation

Make sure **VLC is closed**, then pick any option:

### Option 1: Installer GUI *(Easiest)*
Run **[`SmartSpeed-VLC-Installer.exe`](https://github.com/Ragapt123/vlc-smart-speed/releases/download/v0.2.0/SmartSpeed-VLC-Installer.exe)** and click **Uninstall**.

### Option 2: Silent CLI
```powershell
.\SmartSpeed-VLC-Installer.exe --uninstall
```

### Option 3: PowerShell Script (`uninstall.ps1`)
Removes the per-user install (`%LOCALAPPDATA%\VLC-Smart-Speed\`), clears user `VLC_PLUGIN_PATH`, restores `%APPDATA%\vlc\vlcrc` defaults, and removes a system-wide DLL if present (when run as Admin):
```powershell
# Keep saved preferences & cached scans
.\uninstall.ps1

# Complete cleanup (also removes config, feedback log, cached maps & subtitles)
.\uninstall.ps1 -RemoveData
```

---

## Building from Source

### Requirements
- **Windows 10 / 11 (64-bit)**
- **Rust** (`stable-x86_64-pc-windows-msvc`)
- **VLC 3.0.x (64-bit)** *(for `vlc-cache-gen.exe` and testing)*
- Zero external Cargo crates required!

### Build, Test & Package
```powershell
# 1. Run unit tests (23 tests)
cargo test --lib

# 2. Build the release plugin DLL (~446 KB)
cargo build --release
Copy-Item -Force target\release\smart_speed_plugin.dll dist\control\libsmart_speed_plugin.dll

# 3. Refresh VLC plugin cache
& "C:\Program Files\VideoLAN\VLC\vlc-cache-gen.exe" .\dist

# 4. Build the standalone single-file installer (~2.8 MB)
Push-Location installer
cargo build --release
Copy-Item -Force target\release\SmartSpeed-VLC-Installer.exe ..\SmartSpeed-VLC-Installer.exe
Pop-Location
```

---

## FAQ

<details>
<summary><b>Does Smart Speed for VLC work completely offline?</b></summary>
Yes. Silero VAD v5 (<code>silero_vad.onnx</code>, 2.2 MB) runs locally on Windows' built-in <code>onnxruntime.dll</code>. No network requests, accounts, API keys, or cloud services are used.
</details>

<details>
<summary><b>Does it keep dialogue at normal 1.0x speed?</b></summary>
Yes. <b>Relaxed</b>, <b>Balanced</b>, and <b>Turbo</b> all lock spoken dialogue at exact <code>1.00x</code>. You can optionally boost dialogue speed (<code>0.75–2.00x</code>) in <b>Custom</b> mode and snap back anytime using the green <code>1x</code> button.
</details>

<details>
<summary><b>How does it avoid speeding up quiet dialogue or reacting to background music?</b></summary>
It uses Silero VAD v5 (trained specifically to separate speech from music, groans, screams, rain, and SFX), weights the center dialogue channel on 5.1/7.1 surround tracks, requires <code>160 ms</code> of sustained speech confirmation, and supports additive fusion with embedded MKV/MP4 or sidecar <code>.srt</code>/<code>.vtt</code> subtitles.
</details>

<details>
<summary><b>Can it skip songs and title montages in Indian / Bollywood movies?</b></summary>
Yes. <b>Skip montage</b> is enabled by default for opening non-dialogue credit/logo montages. <b>Skip songs</b> is off by default and can be toggled from the overlay; detected songs appear in <b>magenta</b> and montages in <b>amber</b> on the timeline strip.
</details>

<details>
<summary><b>Why doesn't the overlay show over other apps when I Alt-Tab?</b></summary>
It is intentionally scoped to VLC's foreground window using <code>SetWinEventHook</code>. It hides automatically when you switch away and restores when you return to VLC.
</details>

<details>
<summary><b>Does Smart Speed stay enabled between VLC launches?</b></summary>
No. It always starts <b>OFF</b> every time VLC opens (preserving your saved mode, sliders, and skip preferences). Enable it anytime with <code>Ctrl+Shift+D</code> or the overlay power button.
</details>

<details>
<summary><b>How do I uninstall or revert VLC's settings?</b></summary>
Run <code>SmartSpeed-VLC-Installer.exe</code> and click <b>Uninstall</b> (or pass <code>--uninstall</code>). It restores <code>%APPDATA%\vlc\vlcrc</code>, clears user <code>VLC_PLUGIN_PATH</code>, and removes <code>%LOCALAPPDATA%\VLC-Smart-Speed\</code>.
</details>

---

## Local Files & Privacy

Everything runs **100% locally and offline** — no network requests are ever made.

| File | Purpose |
| :--- | :--- |
| `%APPDATA%\vlc\smart_speed.cfg` | Saved mode, sliders, skip/subtitle toggles (`enabled` always resets to `0` on startup) |
| `%APPDATA%\vlc\smart_speed_feedback.jsonl` | Local thumbs-up/down & issue feedback log |
| `%APPDATA%\vlc\smart_speed_segments\<hash>.map` | Cached opt-in pre-scan timeline (`SSM2` format) |
| `%APPDATA%\vlc\smart_speed_segments\<hash>.seg` | Detected segments & user-suppressed montage/song ranges |
| `%APPDATA%\vlc\smart_speed_segments\<hash>.sub` | Cached extracted embedded MKV/MP4 subtitle cues (`SSB2` format) |

---

## Project Structure

| Path | Description |
| :--- | :--- |
| `src/lib.rs` | VLC `3_0_0f` module entry, `smart_speed` interface & `smart_speed_vad` audio filter |
| `src/controller.rs` | Pace modes, cosine bell curve, logarithmic deceleration, ETA & config |
| `src/silero.rs` | Zero-crate ONNX Runtime 1.17 C ABI loader for Silero VAD v5 + 16 kHz resampler |
| `src/vad.rs` | Built-in DSP VAD fallback & WG4 surround center-channel detector |
| `src/prescan.rs` | Opt-in low-priority `libvlc` + `smem` background pre-scanner & `SSM2` cache |
| `src/segments.rs` | Title montage & song detector (`MusicAnalyzer`) + segment suppression store |
| `src/subtitles.rs` | Sidecar `.srt` / `.vtt` parser & additive dialogue fusion |
| `src/mkv_subs.rs` | Zero-crate EBML/MKV embedded subtitle extractor (`UTF8`, `WEBVTT`, `ASS`/`SSA`) |
| `src/mp4_subs.rs` | Zero-crate MP4/M4V/MOV embedded subtitle extractor (`tx3g`/`text`) |
| `src/overlay.rs` | Win32 double-buffered graphite overlay, Compact Mode strip, DPI & focus hooks |
| `src/timeline.rs` | Slim seek-bar thermal heat map & interactive montage/song highlight strip |
| `src/feedback.rs` | Local feedback logging & self-tuning config adjustments |
| `src/shared.rs` | Lock-free VAD bridge & thread-safe telemetry/config state |
| `src/vlc_sys.rs` | Minimal dynamic `libvlccore` / `msvcrt` FFI bindings |
| `installer/` | Zero-crate Win32 GUI installer embedding plugin DLL, model & license notices |
| `vlc-headers/` | Reference VLC 3.0.20 & ONNX Runtime 1.17 headers (build-time reference only) |
| `dist/control/silero_vad.onnx` | Bundled Silero VAD v5 model (MIT License, 2.2 MB) |

---

## Bundle Size
- `libsmart_speed_plugin.dll`: **~446 KB** (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, stripped)
- `silero_vad.onnx`: **2.2 MB**
- `onnxruntime.dll`: **0 bytes** bundled (reuses Windows' built-in copy)
- `SmartSpeed-VLC-Installer.exe`: **~2.8 MB** (all-in-one single-file installer)

---

## License & Third-Party Notices

- **This project (`smart_speed_plugin` & `SmartSpeed-VLC-Installer`)**: **GNU LGPL v2.1 or later (`LGPL-2.1-or-later`)** — see [LICENSE](LICENSE).
- **Silero VAD v5 (`silero_vad.onnx`)**: **MIT License** — see [licenses/SILERO-VAD-MIT.txt](licenses/SILERO-VAD-MIT.txt).
- **Rust Standard Library (`std`)**: **MIT / Apache-2.0** — see [licenses/RUST-MIT.txt](licenses/RUST-MIT.txt) & [licenses/RUST-APACHE-2.0.txt](licenses/RUST-APACHE-2.0.txt).
- **ONNX Runtime C API Header** *(build-time reference only; DLL not bundled)*: **MIT License** — see [licenses/ONNXRUNTIME-MIT.txt](licenses/ONNXRUNTIME-MIT.txt).
- Full attribution & LGPL binary-distribution checklist: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

*Built with pure Rust — zero external crates, zero network calls, zero clutter.*
