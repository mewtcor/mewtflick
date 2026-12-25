# MewtFlick — Public Release Plan

**MewtFlick** is the standalone, open-source desktop media player extracted from `mewtplay` — fast native Rust + `libmpv`, Stremio-compatible addons, and built-in **Profiles + PINs + Kids/Teen/Adult content filtering** without needing a home server.

---

## Phase 1 — Clean Standalone Extraction (`C:\codes\mewtflick`)
- [x] Initialize fresh Git repo (`git init`), `.gitignore`, `LICENSE` (MIT), and public `README.md`.
- [x] Copy desktop Rust core from `mewtplay/rs/`:
  - Kept: `main.rs`, `core.rs`, `ui.rs`, `player.rs`, `pin.rs`, `subs.rs`, `age_tier.rs`, `assets/`.
  - Dropped: `server.rs`, `server/`, `admin.html`, `pair.html`, `watch.html`, `watch.rs`, `rails.rs`, `remux.rs`, `marvel-torrentio/`, `resolver/`, `tiny_http`, `qrcode`.
- [x] Rebrand crate, binary, window title, named pipes, and env vars to `mewtflick` / **MewtFlick**.
- [x] Remove all personal / home-server / TV-only code:
  - Home server pairing & remote sync UI/API.
  - `Sync to TV` and personal Cloudflare Worker URL.
  - `Ask Dad` Discord webhook & household wording.
  - Roxxy Hub adapter & Marvel bridge references.
  - Hardcoded admin profile name -> generic `"Admin"` (user-editable).

## Phase 2 — Local Kids Mode & Parent PIN (Key Differentiator vs Stremio)
- [x] Compile and wire `age_tier.rs` directly into `mewtflick.exe` (no server required).
- [x] Enforce Kids / Teen / Adult filtering locally across Home, Browse, Search, Collections, and Similar titles.
- [x] Hard-hide explicit adult titles on Kids/Teen profiles; lock mature titles behind **Parent PIN** (4-hour temporary grant or permanent per-profile allow/block override).
- [x] Make certification lookup prioritize the user's configured `region` first.
- [x] Add a clean Parent PIN & title allow/block management UI in Settings > Profiles (`/api/age/overrides`).

## Phase 3 — Public Polish & Packaging
- [x] **Standard data folder:** store `config.json`, `library.json`, `profiles.json`, `mylist.json`, and `age-cache.json` in `%APPDATA%\MewtFlick\` (plus `--portable` flag for folder-local mode).
- [x] **Zero-friction playback:** exe-directory `libmpv-2.dll` lookup supported in `player.rs` (bundle `libmpv-2.dll` in release zip when publishing).
- [x] **Debrid-agnostic Settings & copy:** keep optional quick-setup helpers, remove Real-Debrid/Torrentio-only assumptions from empty states and tooltips.
- [x] **GitHub Actions CI:** automated Windows release build + zip packaging + test run (`cargo test -j 1`) in `.github/workflows/release.yml`.
- [x] **Pre-publish audit:** verified zero secrets, personal URLs, LAN IPs, or household names (`cargo test -j 1`: 49/49 pass).
- [x] Create GitHub repo (`mewtcor/mewtflick`) and push first commit (private first per folder rules, flip to public when ready).
