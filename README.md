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
- **Stremio-compatible addons (ready out of the box):** **Cinemeta** and **Streaming Catalogs** are enabled by default with locally bundled streaming service logos — browse Netflix, Prime Video, Disney+, Apple TV+, Max, and more without even needing a TMDB key. Install additional community, official, or custom Stremio addons (Torrentio, Comet, MediaFusion, OpenSubtitles, Kitsu, etc.) anytime.
- **Local Profiles, Parental Controls & Co-Watch:** Create multiple viewer profiles with PBKDF2-hashed 4-digit PINs and **Adult / Teen / Kids** age tiers powered by TMDB certifications (with a keyless genre-filtered fallback when no TMDB key is configured), Parent PIN temporary unlocks, and per-profile allow/block title overrides. When 2 or more profiles exist, open the top-right profile menu to toggle **"Watching with…"** Co-Watch mode — automatically applying the youngest viewer's safe ceiling (`Kids` / `Teen`) and hiding already-watched group titles without switching profiles.
- **Instant Cinema Pause Screen (Universal X-Ray):** Pausing playback instantly opens a clean, centered two-column pause stage directly over the dimmed frame (leaving the bottom Play/Seek/Volume bar unobstructed and auto-hiding on Play; press `I` to toggle manually). The left column displays the season/episode eyebrow, title, gold IMDb/TMDB rating, synopsis, Cast pills, and live playback telemetry; the right column offers 1-click **Sound Mode** switching and clickable **Up Next** episodes or MKV **Chapters**.
- **Night Mode & Dialogue+ Audio DSP:** Real-time `libmpv` audio presets (**Cinema**, **Night Mode** dynamic range compression for late-night viewing, and **Dialogue+** voice clarity boost) accessible via key `N`, the Pause screen, or the Audio menu.
- **Cinema Passport:** A private local watch-stats view in **Library** showing Movies finished, Episodes watched, estimated hours watched, My List count, one-click Copy Stats, and a clickable Watched Poster Wall.
- **One-Click Windows Self-Updater:** Check for new GitHub Releases under **Settings → About** and download, verify, and apply updates directly from inside the app.
- **Three built-in themes:**
  - **Cinema** *(default)* — dark Midnight Obsidian with unobstructed full-bleed hero artwork, borderless sections with subtle 4-state glass hover/selected/pressed feedback, top-center floating search bar, and a compact expanding bottom navigation dock.
  - **Boreal** — light Alpine Sky & Seafoam Emerald with a left sidebar and docked Quick Inspect panel.
  - **Harbor** — classic deep teal & amber top-bar layout.
- **Rich `libmpv` playback:** Hardware-decoded playback, stream quality/codec badge & *"Ends at"* finish-time HUD, hover-to-preview seek bar with intro/recap/credits markers, subtitle language & delay controls, automatic English subtitles when a video has no English audio, TheIntroDB skip-intro / up-next auto-play, Trakt watch history & scrobbling, clickable genres, cast & directors, and My List.

## Streams & Real-Debrid

> [!IMPORTANT]
> **Real-Debrid is strongly recommended.** Having a Real-Debrid API key is the single biggest upgrade for MewtFlick — it delivers instant, zero-buffering cached HTTPS streams (including 4K HDR), keeps your IP address private from torrent swarms, and has a quick one-field setup in **Settings → Accounts**.
>
> **I strongly suggest NOT using P2P torrent streaming.** Built-in P2P is **disabled by default** in Settings. Unlike Real-Debrid, P2P connects directly to BitTorrent peers and exposes your IP address (which can trigger ISP throttling or copyright notices unless you run a trusted VPN). If you still choose to use it, you can opt in under **Settings → Playback → Enable P2P torrent streaming**, strictly at your own discretion.

MewtFlick is **not locked to Real-Debrid**. Your options are:
- **Real-Debrid (strongly recommended):** Add your API key in **Settings → Accounts** for fast, private, cached direct HTTPS playback.
- **Other debrid or direct-stream addons:** Install addons configured with TorBox, AllDebrid, Premiumize, or direct HTTP/HLS streams under **Addons → Community / Official** or by pasting a Stremio `manifest.json` URL.
- **Built-in native P2P torrent streaming (off by default, use at your own discretion):** Disabled out of the box. Users who want to stream `infoHash` torrent addons directly without a debrid service can manually turn on **Settings → Playback → Enable P2P torrent streaming** (powered by an embedded Rust `librqbit` engine; temporary cache files are cleaned up when playback stops). Use a VPN if you enable this.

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
| `N` | Cycle Sound Mode (`Cinema` / `Night Mode` / `Dialogue+`) |
| `I` | Toggle Pause Screen / X-Ray overlay |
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
