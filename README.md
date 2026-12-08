<p align="center">
  <img src="assets/vuly.svg" width="160" alt="Vuly logo">
</p>

<h1 align="center">Vuly</h1>

<p align="center"><em>Your video library, without the weight.</em></p>
<p align="center">Project by Noyra</p>

## Contents

- [What is this?](#what-is-this)
- [Project state](#project-state)
- [Format and hardware decoding support](#format-and-hardware-decoding-support)
- [Usage and keyboard shortcuts](#usage-and-keyboard-shortcuts)
- [Downloads](#downloads)
- [Installation and build guide](#installation-and-build-guide)
- [Stack](#stack)
- [Acknowledgements](#acknowledgements)
- [License](#license)

## What is this?

Vuly (`/ˈvuː.li/`) is a lightweight, cross-platform desktop video player and local media library written in Rust and powered by [libmpv](https://mpv.io).

It covers the essentials of a daily-drivable video player: local playback via CLI, native file picker, or drag-and-drop; an auto-hiding floating control bar; audio and subtitle track cycling with brief OSD feedback; and a Haruna-style collapsible playlist drawer. Opening a single video file automatically populates the playlist with supported sibling videos in the same folder in natural sorted order (`Ep 2` before `Ep 10`).

Vuly is built for Windows and Linux (Wayland and X11) without X11 window ID (`wid`) embedding hacks. Instead, it renders frames through `libmpv`'s OpenGL Render API (`mpv_render_context`) into an OpenGL FBO/texture and displays it directly inside [Slint](https://slint.dev) with zero CPU pixel copies.

The codebase keeps playback (`src/player/`) and playlist management (`src/playlist/`) decoupled from the UI layer so a full local media library (SQLite + poster grid) can plug in cleanly in v0.2+.

## Project state

Vuly is at **v0.1**, focused on a fast, clean playback MVP. Core playback, hardware decoding, the floating HUD, keyboard shortcuts, and the collapsible playlist drawer are working, and the UI is being refined iteratively.

Features intentionally deferred to v0.2+ include a SQLite media library, watch history persistence, thumbnail/poster grids, metadata scraping, network streaming, and a settings dialog.

## Format and hardware decoding support

| Container / Extension | Support | Note |
| --- | :---: | --- |
| MP4 (`.mp4`, `.m4v`) | Yes | H.264, HEVC (8/10-bit), AV1, VP9 via libmpv/FFmpeg |
| Matroska (`.mkv`) | Yes | Multi-audio and embedded/external subtitles |
| WebM (`.webm`) | Yes | VP8, VP9, AV1 |
| AVI (`.avi`) | Yes | Standard FFmpeg demuxer |
| QuickTime (`.mov`) | Yes | Standard FFmpeg demuxer |
| Flash Video (`.flv`) | Yes | Standard FFmpeg demuxer |
| MPEG-TS (`.ts`) | Yes | Transport stream playback |

Hardware decoding is enabled by default via `hwdec=auto-safe` (D3D11VA on Windows, VA-API / NVDEC on Linux) with automatic fallback when a stream or driver does not support zero-copy interop.

## Usage and keyboard shortcuts

```sh
vuly [OPTIONS] [FILE_OR_FOLDER]
```

Options: `-p, --playlist` (start with the playlist drawer open), `-f, --fullscreen` (start in fullscreen mode), `-h, --help`, `-V, --version`.

| Shortcut | Action |
| --- | --- |
| `Space` | Play / Pause |
| `Left` / `Right` | Seek `-5s` / `+5s` |
| `Shift + Left` / `Shift + Right` | Seek `-30s` / `+30s` |
| `Up` / `Down` | Volume `+5%` / `-5%` |
| `M` | Mute / Unmute |
| `F` or `Double-Click` video | Toggle Fullscreen (`Esc` exits fullscreen) |
| `P` | Toggle Playlist drawer |
| `N` / `PageDown` | Next item in playlist |
| `Shift + N` / `PageUp` | Previous item in playlist |
| `V` | Cycle Subtitle track |

## Downloads

Vuly will not publish prebuilt installers on the releases page until it reaches a stable release. For now, build it from source using the steps below.

## Installation and build guide

Make sure you have the latest stable **Rust** toolchain (2024 edition) and **`libmpv`** development files installed.

### 1. Clone the repository

```sh
git clone https://github.com/Noyrayzz/vuly.git
cd vuly
```

### 2. Install Rust

Download and install from [rustup.rs](https://rustup.rs):

On Linux:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

On Windows (PowerShell):

```powershell
winget install Rustlang.Rustup
# or via Scoop:
scoop install rustup-msvc
```

### 3. Install `libmpv` and build

#### Linux (Wayland & X11)

1. Install `libmpv` development headers and `pkg-config`:

   ```sh
   # Debian / Ubuntu
   sudo apt install libmpv-dev pkg-config

   # Arch Linux
   sudo pacman -S mpv pkgconf

   # Fedora
   sudo dnf install mpv-libs-devel pkgconf-pkg-config
   ```

2. Build and install:

   ```sh
   cargo test
   cargo build --release
   ```

   The release binary will be at `target/release/vuly`. To install it into `~/.cargo/bin`:

   ```sh
   cargo install --path .
   ```

#### Windows (MSVC)

1. Install **Visual Studio Build Tools** with the **Desktop development with C++** workload (provides `cl.exe`, `dumpbin.exe`, and `lib.exe`).

2. Download the latest `mpv-dev-x86_64-*.7z` archive from [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases) and extract it into `.deps\mpv\` inside the repository (or any folder and set `MPV_LIB_DIR` to that path).

3. Generate `mpv.lib` from `libmpv-2.dll` using VS Build Tools (PowerShell):

   ```powershell
   $vc = Get-ChildItem "C:\Program Files*\Microsoft Visual Studio\*\*\VC\Tools\MSVC" | Sort-Object Name -Descending | Select-Object -First 1
   $bin = Join-Path $vc.FullName "bin\Hostx64\x64"
   $exports = & (Join-Path $bin "dumpbin.exe") /EXPORTS ".deps\mpv\libmpv-2.dll"
   $syms = $exports | Select-String '^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
   @("LIBRARY libmpv-2.dll", "EXPORTS") + $syms | Set-Content -Encoding ASCII ".deps\mpv\mpv.def"
   & (Join-Path $bin "lib.exe") /def:".deps\mpv\mpv.def" /out:".deps\mpv\mpv.lib" /machine:x64
   ```

4. Build the release executable and bundle `libmpv-2.dll` alongside it:

   ```powershell
   cargo test
   cargo build --release
   New-Item -ItemType Directory -Force -Path dist | Out-Null
   Copy-Item target\release\vuly.exe dist\vuly.exe -Force
   Copy-Item .deps\mpv\libmpv-2.dll dist\libmpv-2.dll -Force
   ```

5. Run `dist\vuly.exe` directly, or add the `dist` folder to your user `PATH` to launch `vuly` from any terminal.

Done.

## Stack

- **Language:** Rust (2024 edition)
- **UI Framework:** [Slint](https://slint.dev) (`backend-winit` + `renderer-femtovg`)
- **Playback Engine:** `libmpv` via `libmpv2` / `libmpv2-sys`
- **Graphics Bridge:** OpenGL FBO + texture via `glow` and Slint's `BorrowedOpenGLTextureBuilder`
- **Utilities:** `rfd` (native file/folder pickers), `clap` (CLI), `natord` (natural sorting)

## Acknowledgements

- [mpv](https://mpv.io): the `libmpv` playback engine and OpenGL render API powering Vuly.
- [Slint](https://slint.dev): native declarative UI toolkit with zero WebView overhead.
- [Haruna Media Player](https://apps.kde.org/haruna/): inspiration for the collapsible right-hand playlist drawer.
- [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake): prebuilt Windows `libmpv` development packages.

## License

Copyright (C) 2026 Noyra.

Vuly is released under the [MIT License](Cargo.toml).
