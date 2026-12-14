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

Vuly (`/ˈvuː.li/`) is a lightweight desktop video player written in Rust and backed by [libmpv](https://mpv.io).

It opens local videos from the command line, a native file picker, or drag-and-drop. Playback controls sit in an auto-hiding floating bar, audio and subtitle tracks cycle with short on-screen feedback, and a right-hand playlist drawer (overlay or docked) lists the active queue. Opening a single file automatically loads supported sibling videos from the same folder in natural sorted order (`Ep 2` before `Ep 10`).

Background workers parse filenames, probe technical specs and embedded container tags with `ffprobe`, and extract `320x180` video thumbnails with `ffmpeg` into a local cache. For TV shows and anime, Vuly detects `S01E01`, `1x02`, `Season 2 Episode 10`, `Ep 05`, fansub `- 01`, and `Season N` folder layouts, extracts inline episode titles, and reads embedded MKV or MP4 descriptions offline. If you add a TMDB v3 API key in Settings, Vuly also fetches official series titles, per-episode names and descriptions, release years, ratings, and posters. Everything still works offline without a key.

A local SQLite database (`src/library/`) indexes folders you add to the library and stores watch history, play counts, and per-episode resume positions for both library items and standalone files. The standalone library view (`L` or `--library`) scopes strictly to the currently selected folder so loose one-off files do not clutter your library. When a folder contains episodic videos, Vuly groups them into season pills (`All Seasons`, `Season 1`, `Season 2`, `Specials`) with per-season completion counts and progress bars. The folder banner shows total duration, size, completion progress, and a Play Next button, and you can switch between four layouts (`Tiles`, `List`, `Details`, and `Content`), search by title, episode name, description, year, resolution, or codec, and filter by `All`, `Continue Watching`, `History`, or `Unwatched`.

Auto-resume, the default layout, Dark or Light mode, customizable keyboard shortcuts, and opt-in Discord Rich Presence can be configured in Settings. Discord Rich Presence stays off by default, shows a privacy confirmation before turning on, and talks directly to the local Discord IPC socket or named pipe using your own Discord Application ID.

Vuly runs on Windows and Linux (Wayland and X11) without X11 window ID (`wid`) embedding. Frames render through `libmpv`'s OpenGL Render API (`mpv_render_context`) into a Desktop OpenGL FBO texture and display directly inside [Slint](https://slint.dev).

Playback (`src/player/`), playlist management (`src/playlist/`), media library (`src/library/`), settings and keybindings (`src/settings/`), metadata (`src/metadata/`), thumbnails (`src/thumbnails/`), and Discord Rich Presence (`src/discord/`) live in separate modules outside the UI layer.

## Project state

Vuly 1.0 is released. Core playback, hardware decoding, async keyframe scrubbing, the collapsible playlist drawer, Settings, customizable shortcuts, thumbnail generation, metadata and episode scraping, the SQLite library with automatic season grouping, watch history with auto-resume, Light and Dark themes, opt-in Discord Rich Presence, Windows installer packaging, and Linux Flatpak packaging are all included.

## Format and hardware decoding support

| Container / Extension | Support | Note |
| --- | :---: | --- |
| MP4 (`.mp4`, `.m4v`) | Yes | H.264, HEVC (8/10-bit), AV1, VP9 via libmpv/FFmpeg |
| Matroska (`.mkv`) | Yes | Multi-audio and embedded or external subtitles |
| WebM (`.webm`) | Yes | VP8, VP9, AV1 |
| AVI (`.avi`) | Yes | Standard FFmpeg demuxer |
| QuickTime (`.mov`) | Yes | Standard FFmpeg demuxer |
| Flash Video (`.flv`) | Yes | Standard FFmpeg demuxer |
| MPEG-TS (`.ts`) | Yes | Transport stream playback |

Hardware decoding defaults to `hwdec=auto-safe` (D3D11VA on Windows, VA-API or NVDEC on Linux) and can be switched between `Auto`, `Copy`, and `Off` inside Settings.

## Usage and keyboard shortcuts

```sh
vuly [OPTIONS] [FILE_OR_FOLDER]
```

Options: `-l, --library` (start in the standalone library view), `-p, --playlist` (start with the playlist drawer open), `-f, --fullscreen` (start in fullscreen mode), `-h, --help`, `-V, --version`.

Default shortcuts are listed below. Every shortcut except `Esc` can be rebound inside Settings, with automatic conflict clearing and a Reset Defaults button.

| Default shortcut | Action |
| --- | --- |
| `Space` | Play / Pause |
| `Left` / `Right` | Seek `-5s` / `+5s` |
| `Shift + Left` / `Shift + Right` | Seek `-30s` / `+30s` |
| `Up` / `Down` | Volume `+5%` / `-5%` |
| `M` | Mute / Unmute |
| `F` or `Double-Click` video | Toggle fullscreen |
| `Esc` | Close Settings, clear library search, return from Library, or exit fullscreen |
| `L` | Toggle standalone Library view |
| `P` | Toggle playlist drawer |
| `N` / `PageDown` | Next item in playlist |
| `Shift + N` / `PageUp` | Previous item in playlist |
| `A` | Cycle audio track |
| `V` | Cycle subtitle track |
| `,` | Open / close Settings |

## Downloads

Download prebuilt installers from [GitHub Releases](https://github.com/Noyrayzz/vuly/releases/latest).

### Windows (x64)

Download `vuly-1.0.0-x64-setup.exe` and run it. The installer bundles `vuly.exe` and `libmpv-2.dll`, supports per-user or all-users installation, optionally adds `vuly` to `PATH`, and registers Vuly in Windows "Open with" for supported video formats.

### Linux (Flatpak)

Download `vuly-1.0.0-x86_64.flatpak` and install it:

```sh
flatpak install --user vuly-1.0.0-x86_64.flatpak
flatpak run io.github.noyrayzz.Vuly
```

If you prefer to build from source or package locally, follow the build guide below.

## Installation and build guide

You need a current stable Rust toolchain (2024 edition) and `libmpv` development files. Having `ffmpeg` and `ffprobe` on your `PATH` enables local thumbnail generation and media spec probing.

### 1. Clone the repository

```sh
git clone https://github.com/Noyrayzz/vuly.git
cd vuly
```

### 2. Install Rust

Install from [rustup.rs](https://rustup.rs):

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

   The release binary is at `target/release/vuly`. To install it into `~/.cargo/bin`:

   ```sh
   cargo install --path .
   ```

#### Linux Flatpak (`io.github.noyrayzz.Vuly`)

Vuly includes a Flatpak manifest targeting `org.freedesktop.Platform` `25.08` with `libass`, `libplacebo`, `libmpv`, and the `ffmpeg-full` codec extension.

1. Install `flatpak` and `flatpak-builder` from your distribution packages.

2. Build and install Vuly for your user:

   ```sh
   ./packaging/flatpak/build-flatpak.sh
   flatpak run io.github.noyrayzz.Vuly
   ```

3. To export a standalone `.flatpak` bundle into `dist/vuly-<version>-x86_64.flatpak`:

   ```sh
   ./packaging/flatpak/build-flatpak.sh bundle
   flatpak install --user dist/vuly-1.0.0-x86_64.flatpak
   ```

#### Windows (MSVC)

1. Install Visual Studio Build Tools with the "Desktop development with C++" workload (provides `cl.exe`, `dumpbin.exe`, and `lib.exe`).

2. Download the latest `mpv-dev-x86_64-*.7z` archive from [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases) and extract it into `.deps\mpv\` inside the repository (or any folder, then point `MPV_LIB_DIR` at it).

3. Generate `mpv.lib` from `libmpv-2.dll` using VS Build Tools (PowerShell):

   ```powershell
   $dumpbin = Get-ChildItem "C:\Program Files*\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" | Sort-Object FullName -Descending | Select-Object -First 1
   $bin = $dumpbin.DirectoryName
   $exports = & (Join-Path $bin "dumpbin.exe") /EXPORTS ".deps\mpv\libmpv-2.dll"
   $syms = $exports | Select-String '^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
   @("LIBRARY libmpv-2.dll", "EXPORTS") + $syms | Set-Content -Encoding ASCII ".deps\mpv\mpv.def"
   & (Join-Path $bin "lib.exe") /def:".deps\mpv\mpv.def" /out:".deps\mpv\mpv.lib" /machine:x64
   ```

4. Build the release executable and copy `libmpv-2.dll` next to it:

   ```powershell
   cargo test
   cargo build --release
   New-Item -ItemType Directory -Force -Path dist | Out-Null
   Copy-Item target\release\vuly.exe dist\vuly.exe -Force
   Copy-Item .deps\mpv\libmpv-2.dll dist\libmpv-2.dll -Force
   ```

5. Run `dist\vuly.exe` directly, or build the Windows Setup installer (`dist\vuly-<version>-x64-setup.exe`) with [Inno Setup 6](https://jrsoftware.org/isinfo.php):

   ```powershell
   winget install --id JRSoftware.InnoSetup --scope user
   .\packaging\windows\build-installer.ps1
   ```

   The installer supports per-user or all-users installation, bundles `vuly.exe` and `libmpv-2.dll`, optionally adds `vuly` to `PATH`, and registers Vuly in Windows "Open with" for supported video extensions.

Done.

## Stack

- Language: Rust (2024 edition)
- UI: [Slint](https://slint.dev) (`backend-winit`, `renderer-femtovg`, Desktop OpenGL)
- Playback: `libmpv` via `libmpv2` and `libmpv2-sys`
- Rendering bridge: OpenGL FBO and texture via `glow` and `BorrowedOpenGLTextureBuilder`
- Library and watch history: SQLite via `rusqlite` (bundled)
- Metadata and thumbnails: `ffprobe`, `ffmpeg`, `ureq` (optional TMDB v3), `serde` / `serde_json`
- Utilities: `rfd`, `clap`, `natord`, `dirs`
- Packaging: Inno Setup 6 (`packaging/windows/`), Flatpak (`packaging/flatpak/`), GitHub Actions (`.github/workflows/packaging.yml`)

## Acknowledgements

- [mpv](https://mpv.io): playback engine and OpenGL render API.
- [Slint](https://slint.dev): native desktop UI toolkit.
- [Haruna Media Player](https://apps.kde.org/haruna/): inspiration for the collapsible right-hand playlist drawer.
- [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake): Windows `libmpv` development builds.

## License

Copyright (C) 2026 Noyra.

Vuly is released under the [MIT License](LICENSE).
