# Third-Party Notices & Licensing

This repository (**Smart Speed for VLC**, `smart_speed_plugin` + `SmartSpeed-VLC-Installer`) is licensed under the **GNU Lesser General Public License v2.1 or later (`LGPL-2.1-or-later`)** to remain compatible with VLC media player's plugin ABI. See [LICENSE](LICENSE) for the full license text.

No external Rust crates are used (`Cargo.lock` contains only this crate).

---

## Bundled & Referenced Components

| Component | Source | License | How Used | License Text |
| :--- | :--- | :--- | :--- | :--- |
| **Smart Speed for VLC** (`libsmart_speed_plugin.dll`, `SmartSpeed-VLC-Installer.exe`) | This project | `LGPL-2.1-or-later` | Original plugin & installer code | [LICENSE](LICENSE) |
| **Silero VAD v5** (`silero_vad.onnx`, 2.2 MB) | [snakers4/silero-vad](https://github.com/snakers4/silero-vad) | **MIT License** (`Copyright (c) 2020-present Silero Team`) | **Bundled** alongside the plugin DLL and inside `SmartSpeed-VLC-Installer.exe` for offline speech detection | [licenses/SILERO-VAD-MIT.txt](licenses/SILERO-VAD-MIT.txt) |
| **Rust Standard Library (`std`)** | [rust-lang/rust](https://github.com/rust-lang/rust) | **MIT / Apache-2.0** (`Copyright (c) The Rust Project Developers`) | **Statically linked** by `rustc` into the Windows binaries | [licenses/RUST-MIT.txt](licenses/RUST-MIT.txt), [licenses/RUST-APACHE-2.0.txt](licenses/RUST-APACHE-2.0.txt) |
| **VLC 3.0.20 Plugin Headers** (`vlc-headers/*.h`, `smem.c`) | [VideoLAN / VLC](https://www.videolan.org/vlc/) | `LGPL-2.1-or-later` (`Copyright (C) 2001-2024 VLC authors and VideoLAN`) | **Build-time reference only** — not redistributed inside binaries | [LICENSE](LICENSE) |
| **ONNX Runtime C API Header** (`vlc-headers/onnxruntime_c_api.h`) | [microsoft/onnxruntime](https://github.com/microsoft/onnxruntime) | **MIT License** (`Copyright (c) Microsoft Corporation`) | **Build-time reference only** — `onnxruntime.dll` is **not** bundled; loaded dynamically from the user's Windows installation | [licenses/ONNXRUNTIME-MIT.txt](licenses/ONNXRUNTIME-MIT.txt) |

---

## Trademark Notice

**VLC** and **VideoLAN** are trademarks of the **VideoLAN** non-profit organization. This project is an independent third-party plugin and is **not affiliated with, endorsed by, or sponsored by VideoLAN**.

## Sharing Binaries Publicly (LGPL-2.1 Checklist)

When sharing `SmartSpeed-VLC-Installer.exe` or `libsmart_speed_plugin.dll` publicly:
1. Keep `LICENSE` and `THIRD_PARTY_NOTICES.md` (and `licenses/SILERO-VAD-MIT.txt`) available alongside your download or release. *(The installer automatically copies these into `%LOCALAPPDATA%\VLC-Smart-Speed\` on install.)*
2. Make the **complete corresponding source code** of this project available (e.g., via a public Git repository or source archive linked from your release page) per LGPL-2.1 §4 and §6.
3. Do **not** bundle or redistribute `onnxruntime.dll` or VLC's binaries unless you also comply with their respective terms.
4. Keep the disclaimer that this plugin is unofficial and unaffiliated with VideoLAN.
