<p align="center">
  <img src="assets/icon.svg" width="68" height="68" alt="Reloc icon">
</p>

<h1 align="center">RELOC</h1>

<p align="center">
  <strong>A lightweight, darkroom monochrome 3D ASCII terminal player for YouTube Music.</strong><br>
  Interactive vinyl &amp; cassette physics · HD half-block album art · 3 lyric modes (incl. live Coding typewriter) · Smart Radio Up Next
</p>

<p align="center">
  <a href="https://github.com/zhilana/reloc/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/zhilana/reloc/ci.yml?branch=main&style=flat-square&label=CI&color=1f1f1f&labelColor=0e0e0e" alt="CI"></a>
  <img src="https://img.shields.io/badge/Rust-2024-1f1f1f?style=flat-square&labelColor=0e0e0e" alt="Rust 2024">
  <img src="https://img.shields.io/badge/binary-4.6%20MB-1f1f1f?style=flat-square&labelColor=0e0e0e" alt="Binary 4.6 MB">
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows-1f1f1f?style=flat-square&labelColor=0e0e0e" alt="Linux and Windows">
  <a href="https://github.com/zhilana/reloc-android"><img src="https://img.shields.io/badge/Android-reloc--android-1f1f1f?style=flat-square&labelColor=0e0e0e" alt="Reloc Android"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-1f1f1f?style=flat-square&labelColor=0e0e0e" alt="GPL-3.0 License"></a>
</p>

<p align="center">
  <sub>Looking for the native Android app? Check out <a href="https://github.com/zhilana/reloc-android"><strong>zhilana/reloc-android</strong></a> (darkroom monochrome YouTube Music client + Prettier Coding lyrics, forked from <a href="https://github.com/kushagrasinghx/BitChord">BitChord</a>, GPL-3.0).</sub>
</p>

<p align="center">
  <img src="assets/previews/hero-zen.png" alt="Reloc Zen mode with HD Mono album sleeve, peeking 3D vinyl, live liquid Gaussian synced lyrics, and FFT spectrum" width="100%">
</p>

---

## Previews

### Interactive Vinyl Grab, Spin-Scrub & Smart Radio Queue
Grab the spinning vinyl peeking out of the album sleeve, drag it freely across the darkroom with a real cast shadow, and release to watch it **spring elastically back into the jacket**. Left-click seeks **`+10s`**, right-click seeks **`-10s`**, and circular dragging spins & scrubs the track in real time.

Playing a single song from **Library** or **Search** no longer dumps 50 tracks into your queue — `Queue` stays clean and **Smart Radio Up Next** streams ranked YouTube Music recommendations right underneath.

<p align="center">
  <img src="assets/previews/queue-vinyl-drag.png" alt="Pulled-out floating 3D vinyl with drop shadow, scrub HUD, and clean 3-tier Queue with Smart Radio Up Next" width="100%">
</p>

### Three Lyric Visual Modes (`T`)
Switch live between **Original**, **Coding** (*Rust / Python / JavaScript*), and **Word** (*word-by-word spotlight*) via keyboard (`T` / `E`) or by clicking the top chips directly inside **Lyrics** or **Zen** mode.

<table>
  <tr>
    <td width="50%" align="center">
      <strong>Coding Mode — Rust (<code>.rs</code>)</strong><br>
      <sub>Starts blank with zero upcoming spoilers, types each cue live from column <code>0</code> with gutter line numbers, Prettier syntax colors on pure black background, and a live/end-of-song <code>OUTPUT</code> terminal drawer.</sub><br><br>
      <img src="assets/previews/lyrics-coding-rust.png" alt="Coding lyrics mode in Rust typing live from 0">
    </td>
    <td width="50%" align="center">
      <strong>Word Mode — Kinetic Spotlight</strong><br>
      <sub>Length- &amp; punctuation-weighted word timing inside real LRC cues, paired with a 3-row half-block pixel hero word and active-word pill.</sub><br><br>
      <img src="assets/previews/lyrics-word.png" alt="Word-by-word lyrics mode with 3-row half-block ECHOES hero word">
    </td>
  </tr>
</table>

<details>
<summary><strong>See Python (<code>.py</code>) &amp; JavaScript (<code>.js</code>) Coding Lyrics previews</strong></summary>
<br>
<p align="center">
  <img src="assets/previews/lyrics-coding-py-js.png" alt="Coding lyrics mode in Python and JavaScript" width="92%">
</p>
</details>

### 3D Art Modes (`V`)
Cycle through **5 monochrome art renderers**: **HD Mono** (`▀` square half-blocks, default), **Braille HD** (serpentine Floyd-Steinberg 2×4 dithering), **ASCII HD** (edge-aware `/ \ | -` contours), **3D Cassette Deck** (dual spoked reels with live spool radii synced to track progress), and **3D Turntable** (sweeping tonearm & strobe platter).

<details>
<summary><strong>See 3D Cassette Deck &amp; 3D Turntable previews</strong></summary>
<br>
<p align="center">
  <img src="assets/previews/art-modes.png" alt="3D Cassette Deck and 3D Turntable modes" width="92%">
</p>
</details>

### Albums 3D Shelf & Sign-In Darkroom
<table>
  <tr>
    <td width="50%" align="center">
      <strong>Albums 3D Shelf</strong><br><br>
      <img src="assets/previews/albums-shelf.png" alt="Albums 3D cardboard sleeve shelf in HD Mono">
    </td>
    <td width="50%" align="center">
      <strong>Sign-In Gate</strong><br><br>
      <img src="assets/previews/sign-in.png" alt="Sign-in gate with extruded 3D RELOC ASCII wordmark and turntable">
    </td>
  </tr>
</table>

---

## Features

- **Pure Monochrome Darkroom Aesthetic** — strictly grayscale (`r == g == b`, enforced by tests) with subtle white stardust sparkles (`✦ · ˙ .`) painted only onto open empty background cells so text, lyrics, artwork, and borders stay razor clean.
- **Interactive 3D Vinyl, Cassette & Turntable Physics** — cursor-tracking specular groove glint, hover slide-out, left-click **`+10s`** / right-click **`-10s`** with spin impulse, free 2D vinyl grab & drag with drop shadow + underdamped harmonic spring-back, and circular drag spin-scrubbing.
- **High-Definition Cover Art (`V`)** — auto-crops 4:3 YouTube thumbnail letterbox bars, applies 2nd–98th percentile contrast stretch + S-curve + unsharp mask, and caches pre-rendered cells so steady frames blit in microseconds with zero allocations.
- **3 Synchronized Lyric Modes (`T` / `E`)** — powered by 2-stage [LRCLIB](https://lrclib.net/) scoring with automatic YouTube Music native (`MPLYt_*`) fallback, click-to-seek cues, and per-track sync offsets (`[` / `]` / `\`). Plain lyrics always display honestly without fake timing:
  - **Original** — liquid Gaussian luminance wave, soft grayscale ambient halo, cue progress hairline, outgoing fade dissolve, and breathing interlude countdown orbs.
  - **Coding** — Neovim-style live typewriter from `0` in **Rust**, **Python**, or **JavaScript** (varied idiomatic statements, clickable dimmed future lines, `READONLY` honest view for plain lyrics).
  - **Word** — weighted per-word focus with 3-row Unicode half-block hero typography (`▀ ▄ █`) and clean Unicode pill fallback.
- **Smart Radio Up Next & Clean 3-Tier Queue** — fetches YouTube Music `RDAMVM` / `RD` recommendations with clone deduplication, noise filtering (`karaoke`, `1 hour`, `slowed`, `sped up`, etc. unless the seed matches), fresh discovery bias beyond saved Library tracks, real-time quick-skip & like artist feedback, and artist diversity spreading. Separates `History`, `Now Playing`, `Your Queue`, `Next from Album/Playlist`, and `Up Next · Radio`.
- **Live Audio-Reactive FFT Spectrum** — 512-point pure-Rust radix-2 FFT with precomputed Hann window tapping `@DEFAULT_MONITOR@` via `parec` on Linux, automatically sleeping on static/album/help screens with procedural fallback when unavailable.
- **Clean Typography & HTML Entity Decoding** — decodes single- and double-encoded entities (`&#39;`, `&amp;`, `&quot;`, etc.), normalizes smart quotes/dashes, and strips control/bidi characters across titles, artists, albums, playlists, lyrics, and cached state.
- **Direct Browser Sign-In, Native MPRIS2 & Linux Discord RPC** — direct login via your OS default browser (no JSON required), Library, Albums, Playlists, Likes (`H`), Shuffle (`S`), Repeat (`O`), Radio Autoplay (`U`), Settings (`6`/`,`), Linux `org.mpris.MediaPlayer2.reloc` D-Bus support (`playerctl`, Waybar/Polybar, KDE, GNOME), and zero-dependency Linux Discord Rich Presence over local Unix IPC (`discord-ipc-0..9`, including Flatpak/Snap/Vesktop sockets; override Application ID via `RELOC_DISCORD_CLIENT_ID` or `discord_client_id` in `state.json`).
- **Orphan-Proof Lifecycle** — `PR_SET_PDEATHSIG(SIGKILL)`, `SIGHUP`/`SIGTERM`/`SIGINT` handlers, and `POLLHUP` detection guarantee `mpv` and `parec` terminate cleanly when closing your terminal window.

## Lightweight Footprint

Tuned for low CPU, low RAM, and minimal terminal ANSI bandwidth (`opt-level = "s"`, LTO, stripped, adaptive refresh loop `33ms` dragging → `66–95ms` playing → `350–1000ms` idle/paused, pre-rendered cover cache, single shared HTTP client, capped `mpv` audio demuxer buffer):

| Metric | Value |
|---|---|
| Release binary size | **4.6 MB** (LTO + stripped) |
| Idle memory (`VmRSS`) | **~6.6 MB** |
| Startup threads | **3** (lazy MPRIS2 + lazy media workers) |
| `mpv` demuxer cache cap | **4 MiB** (~4 min audio buffer) |
| Low-power mode (`M`) | Pauses motion animations (`250–1000ms` tick) |

---

## Requirements

- [Rust stable](https://rustup.rs/) (1.85+ / edition 2024)
- [`mpv`](https://mpv.io/) (0.35+ with Lua)
- [`yt-dlp`](https://github.com/yt-dlp/yt-dlp)
- [`deno`](https://deno.com/) (for YouTube JS challenges)
- Optional (Linux): `parec` (PipeWire / PulseAudio) for live audio-reactive FFT spectrum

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

The installer builds the release binary, links `reloc` to `~/.local/bin/reloc` (or `%LOCALAPPDATA%\Reloc\bin`), and adds a **Reloc** entry to your application menu. Launch from any terminal:

```bash
reloc
```

Or run directly without installing:

```bash
cargo run --locked --release
```

## First Sign-In

No Google Cloud project or OAuth JSON file is required:

1. Run `reloc` and press **`Enter`** (or click **Sign in with \<your browser\>**).
2. Reloc automatically uses your **OS default browser** — supports both **Firefox/Gecko** (Zen Browser, Firefox, LibreWolf, Waterfox, Floorp — un-automated isolated profile, requires `sqlite3` or `python3` to read its temp cookie DB) and **Chromium** (Brave, Chrome, Chromium, Edge, Vivaldi, Opera). Override with `RELOC_BROWSER` if desired.
3. Sign in directly on Google's real page (2FA and passkeys work normally). Once YouTube Music is verified, Reloc closes the temporary window, deletes the temporary profile, and saves your session to `web.json` (mode `0600` on Unix, DPAPI-protected on Windows). Your real browser profile is never read or modified.

**Manual / headless SSH (still no JSON):** sign in at `music.youtube.com`, copy the `Cookie` header or **Copy as cURL** from DevTools Network tab, press **`C`** in Reloc, paste (masked on screen), and press `Enter`.

<details>
<summary>Optional legacy OAuth device flow (Google Cloud JSON)</summary>

1. Enable **YouTube Data API v3** in [Google Cloud Console](https://console.cloud.google.com/apis/library/youtube.googleapis.com) and create an OAuth client ID of type **TVs and Limited Input devices**.
2. Press **`I`** in Reloc to import the JSON (or set `RELOC_CLIENT_ID` and `RELOC_CLIENT_SECRET`), then press **`O`** to start device login and **`B`** to open the verification URL.

</details>

Configuration and local state live in `$XDG_CONFIG_HOME/reloc` (default `~/.config/reloc`) or `%APPDATA%\reloc`. Press `Ctrl-L` to sign out and remove `web.json` / `oauth.json`. Never commit session or client files.

## Shortcuts & Mouse

| Input | Action |
|---|---|
| `/` (`Tab`, `↑`/`↓`) | Focus search bar (`Tab` switches Songs / Albums, `↑`/`↓` recalls history) |
| `1`/`L`, `2`/`B`, `3`/`G`, `4`/`K`, `5`/`Y`, `6`/`,` | Library, Albums, Playlists, Queue, Lyrics, Settings |
| `Z`, `V` | Fullscreen Zen mode, cycle art mode (**HD Mono / Braille HD / ASCII HD / 3D Cassette / 3D Turntable**) |
| `T`, `E` | Cycle lyric style (**Original / Coding / Word**), cycle code language (**Rust / Python / JS**) |
| `Space`, `N` / `P`, `←` / `→` | Play / pause, next / previous track, seek (default 5s, configurable in Settings) |
| `S`, `O`, `U` | Shuffle, Repeat (Off / Queue / Track), Smart Radio autoplay |
| `H`, `A` / `D` / `C` | Like / unlike track, add to queue / remove (or dismiss radio) / clear upcoming queue |
| `[` / `]`, `\`, `Home` | Adjust lyric sync offset ±0.25s, reset offset, snap to live line |
| `+` / `-` (`Shift+↑`/`↓`), `X` / `0` | Volume ±5%, mute / unmute (with live darkroom HUD) |
| `R`, `M` | Reload media (or refresh radio in Queue), toggle motion |
| `Ctrl-L`, `?`, `Esc`, `Q` | Sign out, shortcuts overlay, back / exit Zen, quit |
| **Mouse — Vinyl / Cassette / Platter** | Hover for glint, **left-click `+10s`**, **right-click `-10s`**, **drag to pull vinyl out** (elastic spring-back on release) or **drag circularly to spin-scrub** |
| **Mouse — UI** | Click tabs, search, covers, tracks, lyric mode/language chips, transport controls, seekbar, **click/drag/scroll the volume bar (`VOL` to mute)**, or click any synced lyric line to seek |

## Attribution & License

Reloc is an independent terminal adaptation inspired by [BitChord Desktop Revived](https://github.com/Bntagaaa/BitChord-Desktop-Revived). The indexed queue model with history, manual inserts, and active-row protection is adapted from [`DesktopQueue.kt`](https://github.com/Bntagaaa/BitChord-Desktop-Revived/blob/44b3ed1bba82d953715391e8098556389e2b92ee/desktopApp/src/main/kotlin/com/music/bitchord/desktop/DesktopQueue.kt).

Licensed under [GPL-3.0](LICENSE). Not affiliated with Google or YouTube.
