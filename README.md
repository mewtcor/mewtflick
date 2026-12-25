# MewtFlick

A fast, lightweight **standalone PC desktop media player** written in Rust (`egui` + `libmpv`) for Stremio-compatible addons, with built-in **Profiles, PINs, and local Kids / Teen / Adult parental controls**.

> **Standalone PC Edition:** MewtFlick runs completely standalone on your computer — no home server, Docker container, or background service is required. Everything (addons, watch history, My List, profiles, PINs, and parental controls) stays local to your PC. See [Background: Standalone PC App vs. My Home Setup](#background-standalone-pc-app-vs-my-home-setup) below for how this relates to my personal multi-device home setup.

## Screenshots

| Home (Bottom Dock Cinema) | Browse & Filters |
| :---: | :---: |
| ![MewtFlick Home](docs/screenshots/home.png) | ![MewtFlick Browse](docs/screenshots/browse.png) |

| Title Details & Cast |
| :---: |
| ![MewtFlick Title Details](docs/screenshots/detail.png) |

## Features

- **Native & lightweight:** Built in Rust with `eframe`/`egui` (`glow`) and embedded `libmpv` — no Electron or browser engine overhead.
- **Stremio-compatible addons:** Install community, official, or custom Stremio addons (Torrentio, Comet, MediaFusion, OpenSubtitles, Kitsu, etc.) with Real-Debrid, TorBox, AllDebrid, Premiumize, or direct streams.
- **Local Profiles & Parental Controls:** Create multiple viewer profiles with PBKDF2-hashed 4-digit PINs and **Adult / Teen / Kids** age tiers powered by TMDB certifications (prioritizing your configured region), with Parent PIN temporary unlocks and per-profile allow/block title overrides.
- **Three built-in themes:**
  - **Cinema** *(default)* — dark Midnight Obsidian with unobstructed full-bleed hero artwork, top-center floating search bar, and a compact expanding bottom navigation dock.
  - **Boreal** — light Alpine Sky & Seafoam Emerald with a left sidebar and docked Quick Inspect panel.
  - **Harbor** — classic deep teal & amber top-bar layout.
- **Rich `libmpv` playback:** Hardware-decoded playback, stream quality/codec badge & *"Ends at"* finish-time HUD, hover-to-preview seek bar with intro/recap/credits markers, subtitle language & delay controls, automatic English subtitles when a video has no English audio, TheIntroDB skip-intro / up-next auto-play, Trakt watch history & scrobbling, clickable genres, cast & directors, and My List.

## Streams & Real-Debrid

I recommend getting a **Real-Debrid** API key — it gives the fastest, most reliable cached streams and has a quick one-field setup in **Settings → Accounts**.

That said, MewtFlick is **not locked to Real-Debrid**. If you can't (or prefer not to) use Real-Debrid, you can still use MewtFlick with regular direct-stream addons (or other debrid services like TorBox, AllDebrid, or Premiumize) by installing them under **Addons → Community / Official** or pasting a Stremio `manifest.json` URL. Because I personally use Real-Debrid, I don't maintain a list or guide for finding regular/free stream addons — just note that MewtFlick intentionally has **no built-in BitTorrent engine**, so an addon needs to return direct HTTP/HLS stream URLs (not raw P2P magnet/torrent links) to play.

## Keyboard & Mouse Shortcuts

### Navigation
| Input | Action |
| :--- | :--- |
| `/` or `Ctrl+K` | Focus search bar |
| `Esc` or Mouse Back (`Extra1`) | Dismiss popover / go back |

### Video Player
| Input | Action |
| :--- | :--- |
| `Space` / Click | Play / pause |
| `←` / `→` | Seek −10 s / +10 s |
| `0`–`9` | Jump to 0%–90% of video |
| `PgUp` / `PgDn` | Next / previous chapter |
| `↑` / `↓` or Mouse Wheel | Volume −/+ 5% (up to 130%) |
| `M` | Mute / unmute |
| `C` | Toggle subtitles on / off |
| `B` | Cycle audio tracks |
| `Z` / `X` | Subtitle delay −/+ 0.5 s |
| `[` / `]` | Audio delay −/+ 0.1 s |
| `F` / Double-click | Toggle fullscreen (with subtle top-right clock) |
| `A` | Cycle aspect ratio (Original, 16:9, 4:3, Fill) |
| `P` | Toggle Always on Top |
| `S` | Save screenshot to `Pictures` |
| `T` | Try Real-Debrid transcoded stream |
| `H` | Show / hide shortcuts overlay |
| `Esc` or Mouse Back (`Extra1`) | Exit fullscreen / close player |

## Background: Standalone PC App vs. My Home Setup

MewtFlick is the clean, open-source **standalone desktop release** extracted from my personal home media setup. At home, I run a different multi-device setup built around a local **home server**, a **Windows desktop app**, and a **Samsung TV app**:

### Services Run Through My Home Server
In my personal setup, a lightweight Rust home server runs on a local mini-PC and handles shared household services across all devices, for example:
- **Cross-device watch sync:** Continue Watching progress, finished ✓ marks, and shared My List synced across the TV, desktop, and web player.
- **Centralized household profiles & parental controls:** Shared profiles, PINs, age-tier rules, and **"Ask Dad"** unlock requests (with Discord notifications and a PIN-protected web admin dashboard).
- **Centralized addon & key management:** Addons, Real-Debrid keys, Trakt sign-in, and preferred subtitle language live on the server so credentials never need to be entered on each TV or browser.
- **On-the-fly `ffmpeg` audio remuxing:** Converts unsupported audio tracks (such as DTS, TrueHD, or Opus-in-MKV) to AC3 for the TV or AAC for browsers while copying the video stream untouched.
- **LAN / Tailscale web player:** Streams to phones, tablets, and browsers at home or away.

None of that server infrastructure is needed for **MewtFlick** — everything essential for a single PC is built directly into this app.

### Why My Samsung TV App Has a Slightly Different Setup
Alongside the Windows desktop app, I also run a custom **Samsung Tizen TV app**. Because a Samsung smart TV has very different hardware and software constraints compared to a Windows PC, the TV app uses a slightly different architecture:
- **Software / UI runtime:** Windows runs native Rust (`egui` + OpenGL `glow`) with mouse and keyboard input, while Samsung Tizen runs a **Chromium 76 / ES2019 WebView** app designed for TV remote D-pad navigation.
- **Media engine & codec support:** On PC, **`libmpv`** natively decodes almost every video and audio format (HEVC, AV1, DTS, TrueHD, Opus-in-MKV, Dolby Vision, embedded & external subtitles). On Samsung TVs, Tizen's built-in **AVPlay** engine cannot natively decode DTS, TrueHD, Opus-in-MKV, AV1 (on older panels), or Dolby Vision Profile 5 — so the TV app uses stricter stream ranking, parses MKV headers directly for track language tags, renders external subtitles in a custom overlay, and hands incompatible audio tracks off to the home server's `ffmpeg` AC3 remuxer.

## Requirements (Windows)

- `libmpv-2.dll` placed next to `mewtflick.exe` (or available from an existing Stremio installation).
- Optional: a free [TMDB v3 API key](https://www.themoviedb.org/settings/api) in **Settings → Accounts** for rich metadata, cast, trailers, collections, and age certifications.

## Data Directory

By default, MewtFlick stores its configuration and local profiles in `%APPDATA%\MewtFlick\` (or `$XDG_CONFIG_HOME/MewtFlick` on Linux/macOS).
Pass `--portable` (or place a `config.json` in the current working directory) to run in portable mode.

## Building from Source

```bash
cargo test -j 1
cargo build --release
```

## Attribution

Metadata, artwork, and certifications optionally use the TMDB API (see `assets/ATTRIBUTION.md`). This product uses the TMDB API but is not endorsed or certified by TMDB.
