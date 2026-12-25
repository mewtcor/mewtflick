# MewtFlick

A fast, lightweight native desktop media player written in Rust (`egui` + `libmpv`) for Stremio-compatible addons, with built-in **Profiles, PINs, and local Kids / Teen / Adult parental controls**.

## Features

- **Native & lightweight:** Built in Rust with `eframe`/`egui` (`glow`) and embedded `libmpv` — no Electron or browser engine overhead.
- **Stremio-compatible addons:** Install community, official, or custom Stremio addons (Torrentio, Comet, MediaFusion, OpenSubtitles, Kitsu, etc.) with Real-Debrid, TorBox, AllDebrid, Premiumize, or direct streams.
- **Local Profiles & Parental Controls:** Create multiple viewer profiles with PBKDF2-hashed 4-digit PINs and **Adult / Teen / Kids** age tiers powered by TMDB certifications (prioritizing your configured region), with Parent PIN temporary unlocks and per-profile allow/block overrides.
- **Three built-in themes:** **Cinema** (dark midnight obsidian with unobstructed hero artwork, top-center floating search bar, and floating bottom navigation dock), **Boreal** (light Alpine Sky & Seafoam Emerald with left sidebar and Quick Inspect), and **Harbor** (classic deep teal & amber).
- **Rich playback:** Hardware-decoded `libmpv` playback, subtitle language preference, automatic English subtitles when a video has no English audio, TheIntroDB skip-intro / up-next auto-play, Trakt watch history & scrobbling, and My List.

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
