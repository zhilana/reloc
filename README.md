<p align="center">
  <img src="assets/icon.svg" width="72" height="72" alt="Reloc icon">
</p>

<h1 align="center">Reloc</h1>

<p align="center">
  A minimalist dark monochrome ASCII terminal player for YouTube Music.
</p>

## Features

- **3D Monochrome ASCII Artwork** — sculpted 3D wordmark, animated turntable with moving tonearm, real album covers rendered in 3D cardboard sleeves with a peeking spinning vinyl, and selectable **ASCII**, **Braille** (2×4 Bayer-dithered subpixels), or **Turntable** modes (`V`).
- **Live Audio-Reactive FFT Spectrum** — 512-point pure-Rust FFT visualizer tapping system audio via `parec` on Linux, with smooth procedural fallback when unavailable.
- **Fullscreen Zen Mode (`Z`)** — distraction-free darkroom view pairing oversized artwork with live synchronized lyrics.
- **Synchronized Animated Lyrics** — per-character progressive highlight powered by [LRCLIB](https://lrclib.net/) with automatic fallback to YouTube Music's native lyrics (`MPLYt_*`), click-to-seek cues, and per-track live sync offset (`[` / `]` / `\`). Plain lyrics never use fake timing.
- **YouTube Music Account & Library** — authenticated via Google OAuth device flow (no guest mode), with Library, Albums shelf, Playlists, Queue, Likes (`H`), Shuffle (`S`), Repeat (`O`), Radio Autoplay (`U`), and an always-visible search bar with history (`↑` / `↓`).
- **Native Linux MPRIS2** — registers `org.mpris.MediaPlayer2.reloc` for hardware media keys, `playerctl`, Waybar/Polybar, KDE, and GNOME.
- **Clean Lifecycle & Persistence** — remembers volume, playback modes, lyric offsets, search history, and queue in `~/.config/reloc/state.json` (cleared on `Ctrl-L` sign-out), and cleanly stops `mpv` on quit or terminal close.

## Requirements

- [Rust stable](https://rustup.rs/)
- [`mpv`](https://mpv.io/) (0.35+ with Lua)
- [`yt-dlp`](https://github.com/yt-dlp/yt-dlp)
- [`deno`](https://deno.com/) (for YouTube JS challenges)
- Optional (Linux): `parec` (PipeWire/PulseAudio) for the live audio-reactive FFT visualizer

On Arch / CachyOS:

```bash
sudo pacman -S --needed mpv yt-dlp deno
```

## Install

```bash
git clone https://github.com/zhilana/reloc.git
cd reloc
```

**Linux:**

```bash
./install.sh
```

**Windows (PowerShell):**

```powershell
.\install.ps1
```

The installer builds the release binary, links `reloc` to `~/.local/bin/reloc` (or `%LOCALAPPDATA%\Reloc\bin`), and adds a **Reloc** entry to your application menu. Then launch it from any terminal:

```bash
reloc
```

To run without installing:

```bash
cargo run --locked
```

## First Sign-In

1. In [Google Cloud Console](https://console.cloud.google.com/apis/library/youtube.googleapis.com), enable **YouTube Data API v3** and configure your OAuth consent screen (if in *Testing*, add your Google account as a test user).
2. Under **Google Auth Platform → Clients**, create an **OAuth client ID** of type **TVs and Limited Input devices** and download the JSON file.
3. Run `reloc`, press `I`, enter the JSON file path, and press `Enter`.
4. Press `Enter` again to start device login, then press `B` to open Google's verification page and approve access.

Alternatively, set `RELOC_CLIENT_ID` and `RELOC_CLIENT_SECRET` in your environment. Configuration and local state live in `$XDG_CONFIG_HOME/reloc` (default `~/.config/reloc`) or `%APPDATA%\reloc`. Never commit your OAuth client JSON or tokens.

## Shortcuts & Mouse

| Input | Action |
|---|---|
| `/` (`Tab`, `↑`/`↓`) | Focus search bar (`Tab` switches Songs / Albums, `↑`/`↓` recalls history) |
| `1`/`L`, `2`/`B`, `3`/`G`, `4`/`K`, `5`/`Y` | Library, Albums, Playlists, Queue, Lyrics |
| `Z`, `V` | Fullscreen Zen mode, cycle art mode (ASCII / Braille / Turntable) |
| `Space`, `N` / `P`, `←` / `→` | Play / pause, next / previous track, seek 5s (or browse albums) |
| `S`, `O`, `U` | Shuffle, Repeat (Off / Queue / Track), Radio autoplay |
| `H`, `A` / `D` | Like / unlike track, add / remove from queue |
| `[` / `]`, `\`, `Home` | Adjust lyric sync offset ±0.25s, reset offset, snap to live line |
| `+` / `-`, `R`, `M` | Volume, reload media, toggle motion |
| `Ctrl-L`, `?`, `Esc`, `Q` | Sign out, shortcuts overlay, back / exit Zen, quit |
| Mouse | Click tabs, search, covers, tracks, heart / shuffle / repeat / autoplay, seekbar, or lyric lines to seek |

## Attribution & License

Reloc is an independent terminal adaptation inspired by [BitChord Desktop Revived](https://github.com/Bntagaaa/BitChord-Desktop-Revived). The indexed queue model with history, manual inserts, and active-row protection is adapted from [`DesktopQueue.kt`](https://github.com/Bntagaaa/BitChord-Desktop-Revived/blob/44b3ed1bba82d953715391e8098556389e2b92ee/desktopApp/src/main/kotlin/com/music/bitchord/desktop/DesktopQueue.kt).

Licensed under [GPL-3.0](LICENSE). Not affiliated with Google or YouTube.
