// Native egui front end: same core (addons, library, mpv) as the web UI, no browser engine.
// Network work runs on threads; each result lands in a Job the UI polls every frame.
use crate::core::{self, Shared};
use eframe::egui::{self, vec2, Color32, FontFamily, FontId, RichText, Sense, Stroke, StrokeKind};
use serde_json::{json, Value};
use std::collections::{HashMap, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex};
use std::thread;

// Genre pills: (name, TMDB movie genre id, TMDB TV genre id). Empty string = TMDB has no matching genre for that type.
const GENRES: [(&str, &str, &str); 13] = [
    ("Action", "28", "10759"),
    ("Adventure", "12", "10759"),
    ("Animation", "16", "16"),
    ("Comedy", "35", "35"),
    ("Crime", "80", "80"),
    ("Documentary", "99", "99"),
    ("Drama", "18", "18"),
    ("Fantasy", "14", "10765"),
    ("Horror", "27", ""),
    ("Mystery", "9648", "9648"),
    ("Romance", "10749", ""),
    ("Sci-Fi", "878", "10765"),
    ("Thriller", "53", ""),
];
// Streaming services: (name, TMDB watch-provider id, colour, TMDB logo, default list type). Shared by Home tiles and Browse's Service filter.
const PROVIDERS: [(&str, &str, u32, &str, &str); 13] = [
    ("Netflix", "8", 0xe50914, "/rK1KljqmbvO9HQa1PBFLILWah72.png", "movie"),
    ("Prime Video", "9", 0x00a8e1, "/gMZdpavHmxFNnLpMHwVxfqeux2g.png", "movie"),
    ("Apple TV+", "350", 0xa2aaad, "/9icYBfYFcwgCbky5VdGUIKJ4C5i.png", "movie"),
    ("Disney+", "337", 0x2f5bff, "/5eZ872CghnHFLB1j8grszbrx0dx.png", "movie"),
    ("Hulu", "15", 0x1ce783, "/44uAnmSqvA4yBOdbPWN8YgQHjWm.png", "movie"),
    ("Max", "1899", 0x5a2bff, "/skypuy7SXuugIQeYg0IglmzoKaS.png", "movie"),
    ("Paramount+", "531", 0x0064ff, "/uPWQPyF4nqwtfPNmGcFcenU57HG.png", "movie"),
    ("Peacock", "386", 0xf2c200, "/a1UIdq5BrkcAxnxcUhFsNbXnxeu.png", "movie"),
    ("Crunchyroll", "283", 0xf47521, "/uFL3c4Cq8M6WoLymlC5Y8bmGytV.png", "series"),
    ("Tubi", "73", 0xfa5a3c, "", "movie"),
    ("Shudder", "99", 0xe03a3a, "", "movie"),
    ("Mubi", "11", 0x3a3f4a, "", "movie"),
    ("HIDIVE", "430", 0x00aeef, "", "series"),
];
fn provider_logo(id: &str) -> Option<egui::ImageSource<'static>> {
    Some(match id {
        "8" => egui::include_image!("../assets/providers/netflix.png"),
        "9" => egui::include_image!("../assets/providers/prime.png"),
        "350" => egui::include_image!("../assets/providers/apple.png"),
        "337" => egui::include_image!("../assets/providers/disney.png"),
        "15" => egui::include_image!("../assets/providers/hulu.png"),
        "1899" => egui::include_image!("../assets/providers/max.png"),
        "531" => egui::include_image!("../assets/providers/paramount.png"),
        "386" => egui::include_image!("../assets/providers/peacock.png"),
        "283" => egui::include_image!("../assets/providers/crunchyroll.png"),
        "73" => egui::include_image!("../assets/providers/tubi.png"),
        "99" => egui::include_image!("../assets/providers/shudder.png"),
        "11" => egui::include_image!("../assets/providers/mubi.png"),
        "430" => egui::include_image!("../assets/providers/hidive.jpg"),
        _ => return None,
    })
}
fn available_providers(cats: &[Value]) -> Vec<(&'static str, &'static str, u32, &'static str, &'static str)> {
    PROVIDERS.into_iter().filter(|(_, id, _, _, _)| cats.iter().any(|c| core::catalog_matches_provider(c, id))).collect()
}
fn genre_id_for(name: &str, typ: &str) -> &'static str {
    GENRES.iter().find(|g| g.0 == name).map_or("", |g| if typ == "series" { g.2 } else { g.1 })
}
// The Collection for the other media type (movie <-> series), with the genre id mapped between TMDB's movie and TV ids; None when the genre has no equivalent.
fn coll_switch(typ: &str, genre: &str, provider: &str, title: &str) -> Option<View> {
    let (to, label) = if typ == "movie" { ("series", "series") } else { ("movie", "movies") };
    fn pick(g: &(&'static str, &'static str, &'static str), movie: bool) -> &'static str { if movie { g.1 } else { g.2 } }
    if genre.is_empty() {
        let title = if provider.is_empty() { format!("Trending {}", if to == "movie" { "Movies" } else { "Series" }) } else { title.to_string() };
        return Some(View::Collection(title, to.into(), String::new(), provider.into()));
    }
    let row = GENRES.iter().find(|g| pick(g, typ == "movie") == genre)?;
    let id = pick(row, to == "movie");
    (!id.is_empty()).then(|| View::Collection(format!("{} {label}", row.0), to.into(), id.into(), provider.into()))
}
// The three colour themes: Cinema (the TV app's look, default), Boreal (Alpine Sky & Seafoam Emerald light), and Harbor (the original deep teal & amber); saved in theme.txt.
struct Pal { name: &'static str, light: bool, bg: Color32, panel: Color32, raise: Color32, line: Color32, text: Color32, weak: Color32, accent: Color32, on_accent: Color32, green: Color32, warn: Color32, mark: Color32, star: Color32 } // mark: progress and new-item dots; star: ratings
const fn c(h: u32) -> Color32 { Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8) }
const fn pal(name: &'static str, light: bool, v: [u32; 10]) -> Pal {
    Pal { name, light, bg: c(v[0]), panel: c(v[1]), raise: c(v[2]), line: c(v[3]), text: c(v[4]), weak: c(v[5]), accent: c(v[6]), on_accent: c(v[7]), green: c(v[8]), warn: c(v[9]), mark: c(v[6]), star: c(v[6]) }
}
const PALS: [Pal; 3] = [
    Pal { mark: c(0xff4d5e), star: c(0xffc94d), ..pal("Cinema", false, [0x090b10, 0x151821, 0x222633, 0x2c3140, 0xffffff, 0xa6aab8, 0xffffff, 0x09090b, 0x30d158, 0xff9f95]) },
    Pal { mark: c(0x2b7fff), star: c(0xd97706), ..pal("Boreal", true,  [0xeff5f8, 0xffffff, 0xe5eff6, 0xd6e2ec, 0x102033, 0x5a6d82, 0x34d399, 0x08231b, 0x0f7a53, 0xcf1f42]) },
    pal("Harbor", false, [0x0b1416, 0x121f22, 0x1a2b2f, 0x26393d, 0xefe9dc, 0x93a39f, 0xf2b134, 0x1a1203, 0x5fd3a0, 0xe58a6b]),
];
fn theme_index(name: &str) -> usize {
    match name.trim() {
        "Cinema" | "TV" => 0,
        "Boreal" | "Daylight" => 1,
        "Harbor" | "Teal" => 2,
        other => PALS.iter().position(|p| p.name.eq_ignore_ascii_case(other)).unwrap_or(0),
    }
}
static SUB_PREF: Mutex<(String, Vec<(String, String, String)>)> = Mutex::new((String::new(), Vec::new())); // preferred subtitle provider + (url, track title, addon)
static THEME: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
// Current clipboard text, empty if unavailable. Polled while an addon's settings page is open so its copied install link is picked up.
fn clipboard_text() -> String {
    use windows_sys::Win32::System::{DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard}, Memory::{GlobalLock, GlobalUnlock}};
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 { return String::new() }
        let mut out = String::new();
        let h = GetClipboardData(13); // CF_UNICODETEXT
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut n = 0; while *p.add(n) != 0 && n < 4096 { n += 1 }
                out = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}
fn theme_id() -> usize { THEME.load(std::sync::atomic::Ordering::Relaxed).min(PALS.len() - 1) }
fn is_boreal() -> bool { theme_id() == 1 }
fn is_harbor() -> bool { theme_id() == 2 }
fn pl() -> &'static Pal { &PALS[theme_id()] }
const POSTER: egui::Vec2 = vec2(160.0, 240.0);
const WIDE: egui::Vec2 = vec2(272.0, 153.0); // Continue Watching cards
fn glass(a: f32) -> Color32 { pl().text.gamma_multiply(a) } // the text colour thinned out: fills and hairlines that work on light and dark

use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Pop { None, Subs, Audio, Speed, Keys, XRay }

/// Real-time libmpv audio DSP presets: Cinema (original), Night Mode (DRC), Dialogue Boost (vocal lift + mild DRC).
fn audio_dsp_spec(mode: u8) -> (&'static str, &'static str) {
    match mode % 3 {
        1 => ("Night Mode", "lavfi=[acompressor=threshold=-20dB:ratio=4:attack=15:release=200:makeup=4dB]"),
        2 => ("Dialogue+", "lavfi=[highpass=f=120,equalizer=f=2200:width_type=o:width=2:g=5,acompressor=threshold=-18dB:ratio=2.5:attack=20:release=180:makeup=2dB]"),
        _ => ("Cinema", ""),
    }
}

fn apply_audio_dsp(mpv: &crate::player::Mpv, mode: u8) -> &'static str {
    let (label, af) = audio_dsp_spec(mode);
    mpv.set("af", af);
    label
}

#[derive(Clone, Debug, Default)]
struct PassportStats {
    movies_done: usize,
    episodes_done: usize,
    in_progress: usize,
    est_hours: f32,
    watched_titles: Vec<Value>,
}

fn passport_stats(lib: &[Value]) -> PassportStats {
    let mut out = PassportStats::default();
    for item in lib {
        let typ = s(item, "type");
        let Some(prog) = item["progress"].as_object() else { continue };
        let mut any_done = false;
        let mut any_prog = false;
        for v in prog.values() {
            let done = v["watched"] == true;
            let t = v["time"].as_f64().unwrap_or(0.0);
            let d = v["duration"].as_f64().unwrap_or(0.0);
            if done {
                any_done = true;
                let secs = if d > 60.0 { d } else if typ == "movie" { 6300.0 } else { 2700.0 };
                out.est_hours += (secs / 3600.0) as f32;
                if typ == "series" { out.episodes_done += 1; }
            } else if t > 30.0 {
                any_prog = true;
                out.est_hours += (t / 3600.0) as f32;
            }
        }
        if any_done {
            if typ == "movie" { out.movies_done += 1; }
            out.watched_titles.push(item.clone());
        } else if any_prog {
            out.in_progress += 1;
        }
    }
    out
}

fn strictest_tier(tiers: &[&str]) -> &'static str {
    let mut min_r = crate::age_tier::ADULT;
    for t in tiers {
        let r = crate::age_tier::rank(t).unwrap_or(crate::age_tier::ADULT);
        if r < min_r { min_r = r; }
    }
    match min_r {
        crate::age_tier::KIDS => "kids",
        crate::age_tier::TEEN => "teen",
        _ => "adult",
    }
}

// the in-app player: libmpv drawing into our GL surface, controls painted over it by player_ui
struct Player { next: Option<Next>, advance: bool, mpv: Arc<crate::player::Mpv>, progress: Option<ProgressTarget>, title: String, meta: Value, time: f64, dur: f64, saved: Instant, moved: Instant, pop: Pop, sub_lang: Option<String>, scrub: Option<f64>, closing: bool, src: Option<String>, started: bool, fix: Option<Arc<Mutex<Option<Result<String, String>>>>>, note: String, toast: Option<(String, Instant)>, aspect: u8, audio_dsp: u8, paused_at: Option<Instant>, xray_dismissed: bool,
    auto: bool, nx_off: bool, nx_at: Option<f64>, scrob: &'static str } // Up next: plays by itself, card dismissed, playback time it fires at (set while the card shows); last Trakt scrobble sent
#[derive(Clone)] struct Next { m: Value, typ: String, vid: String, label: String, q: &'static str } // the following episode and the quality being watched
struct ProgressTarget { id: String, typ: String, video: String, skips: Arc<Mutex<Vec<core::Skip>>> } // skips: TheIntroDB / IntroDB spans, filled in after playback starts
type Pending = Arc<Mutex<Option<(Arc<crate::player::Mpv>, String, Option<ProgressTarget>, Option<Next>, Value)>>>; // (mpv, title, optional progress target, next, meta) once libmpv has the stream

struct Track { id: i64, kind: String, lang: String, title: String, selected: bool, external: bool, ext_file: String, codec: String, ch: String, default: bool }
fn tracks(m: &crate::player::Mpv) -> Vec<Track> {
    (0..m.num("track-list/count").unwrap_or(0.0) as i64).map(|i| {
        let g = |k: &str| m.get(&format!("track-list/{i}/{k}")).unwrap_or_default();
        Track { id: g("id").parse().unwrap_or(0), kind: g("type"), lang: lang_name(&g("lang")), title: g("title"), selected: g("selected") == "yes", external: g("external") == "yes", ext_file: g("external-filename"), codec: g("codec"), ch: g("demux-channel-count"), default: g("default") == "yes" }
    }).collect()
}
fn is_preferred_sub(t: &Track, provider: &str, sources: &[(String, String, String)]) -> bool {
    if provider.is_empty() { return false }
    if !t.external { return provider == "Embedded" }
    if !t.ext_file.is_empty() {
        if let Some((_, _, addon)) = sources.iter().find(|(url, _, _)| *url == t.ext_file) { return addon == provider }
    }
    sources.iter().any(|(_, title, addon)| *title == t.title && addon == provider)
}
// where an external track came from: its position in the addon's list and the addon's name (matched by URL, else by title)
fn sub_source<'a>(t: &Track, sources: &'a [(String, String, String)]) -> Option<(usize, &'a str)> {
    if !t.external { return None }
    let by_url = sources.iter().position(|(url, _, _)| !t.ext_file.is_empty() && *url == t.ext_file);
    by_url.or_else(|| sources.iter().position(|(_, title, _)| *title == t.title)).map(|i| (i, sources[i].2.as_str()))
}
fn pick_preferred_sub<'a>(subs: &[&'a Track], lang: &str, provider: &str, sources: &[(String, String, String)]) -> Option<&'a Track> {
    subs.iter().copied().find(|t| t.lang == lang && is_preferred_sub(t, provider, sources))
        .or_else(|| subs.iter().copied().find(|t| t.lang == lang))
}
// When subtitles are Off, a video whose tagged audio has no English gets English subtitles for that video only.
fn needs_eng_subs_for_audio(tr: &[Track]) -> bool {
    let mut tagged = 0usize;
    for t in tr.iter().filter(|t| t.kind == "audio") {
        if t.lang.is_empty() || t.lang == "Unknown" { continue }
        if t.lang == "English" { return false }
        tagged += 1;
    }
    tagged > 0
}
// the addons' tracks in `lang` as (url, title, sub-add flag). The preferred provider's first track is switched on; with none from it, the first
// one is, but only when `none_embedded` says the video has no track of its own in that language
fn plan_sub_adds(subs: &[Value], provider: &str, lang: &str, none_embedded: bool) -> Vec<(String, String, &'static str)> {
    let mut per_addon: HashMap<String, usize> = HashMap::new(); // cap per addon so a chatty one can't crowd out the rest
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<(String, String, String)> = subs.iter().filter(|u| { let l = s(u, "lang").to_lowercase(); crate::subs::norm(&l).0 == lang || lang == "eng" && l.starts_with("eng") })
        .filter_map(|u| {
            let url = u["url"].as_str().filter(|u| !u.is_empty())?.to_string();
            if !seen.insert(url.clone()) { return None }
            let addon = s(u, "addonName").to_string();
            let n = per_addon.entry(addon.clone()).or_default();
            *n += 1;
            if *n > 5 { return None }
            let name = u["label"].as_str().or(u["addonName"].as_str()).unwrap_or("Subtitles").to_string();
            Some((url, name, addon))
        }).collect();
    let want_ext = !provider.is_empty() && provider != "Embedded";
    if want_ext { rows.sort_by_key(|(_, _, addon)| addon != provider); } // stable: preferred provider first
    rows.into_iter().enumerate().map(|(i, (url, name, addon))| {
        let flag = if i == 0 && (none_embedded || want_ext && addon == provider) { "select" } else { "auto" };
        (url, name, flag)
    }).collect()
}
fn lang_name(l: &str) -> String {
    match l.to_lowercase().as_str() { "eng" | "en" => "English", "fre" | "fra" | "fr" => "Français", "spa" | "es" => "Español", "ger" | "deu" | "de" => "Deutsch", "por" | "pt" => "Português", "ita" | "it" => "Italiano", "gre" | "ell" | "el" => "Ελληνικά", "ind" | "id" => "Bahasa Indonesia", "jpn" | "ja" => "日本語", "" | "und" => "Unknown", o => return crate::subs::norm(o).1 }.into()
}
// Segoe MDL2 glyphs for the player controls
const BACK: &str = "\u{E76B}"; const FULL: &str = "\u{E740}"; const WINDOWED: &str = "\u{E73F}"; const PLAY: &str = "\u{E768}"; const PAUSE: &str = "\u{E769}";
const NEXT: &str = "\u{E893}"; const VOL: &str = "\u{E767}"; const MUTE: &str = "\u{E74F}";
fn icon(pt: &egui::Painter, at: egui::Pos2, glyph: &str, size: f32) { pt.text(at, egui::Align2::CENTER_CENTER, glyph, FontId::new(size, FontFamily::Name("icons".into())), Color32::WHITE); }
fn clock(t: f64) -> String { let t = t.max(0.0) as u64; format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) }
fn format_hm_12h(h: u32, m: u32) -> String {
    let (h12, ap) = match h % 24 { 0 => (12, "AM"), 1..=11 => (h % 24, "AM"), 12 => (12, "PM"), x => (x - 12, "PM") };
    format!("{h12}:{m:02} {ap}")
}
fn local_hm(target: i64) -> Option<(u32, u32)> {
    #[repr(C)]
    struct Tm { sec: i32, min: i32, hour: i32, mday: i32, mon: i32, year: i32, wday: i32, yday: i32, isdst: i32 }
    let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 0, mon: 0, year: 0, wday: 0, yday: 0, isdst: 0 };
    #[cfg(windows)]
    let ok = {
        unsafe extern "C" { fn _localtime64_s(tm: *mut Tm, time: *const i64) -> i32; }
        unsafe { _localtime64_s(&mut tm, &target) == 0 }
    };
    #[cfg(not(windows))]
    let ok = {
        unsafe extern "C" { fn localtime_r(time: *const i64, tm: *mut Tm) -> *mut Tm; }
        unsafe { !localtime_r(&target, &mut tm).is_null() }
    };
    ok.then(|| (tm.hour.max(0) as u32, tm.min.max(0) as u32))
}
fn local_now_label() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    local_hm(now).map_or_else(String::new, |(h, m)| format_hm_12h(h, m))
}
fn ends_at_label(rem_secs: f64) -> String {
    if rem_secs <= 1.0 || !rem_secs.is_finite() { return String::new() }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    local_hm(now + rem_secs.round() as i64).map_or_else(String::new, |(h, m)| format!("Ends at {}", format_hm_12h(h, m)))
}
fn stream_badge(mpv: &crate::player::Mpv) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(h) = mpv.num("video-params/h") {
        let q = if h >= 2000.0 { "4K" } else if h >= 1000.0 { "1080p" } else if h >= 680.0 { "720p" } else if h > 0.0 { "SD" } else { "" };
        if !q.is_empty() { parts.push(q.into()); }
    }
    if let Some(vc) = mpv.get("video-codec-name") {
        let v = match vc.to_lowercase().as_str() { "hevc" | "h265" => "HEVC", "h264" | "avc" => "H.264", "av1" => "AV1", "vp9" => "VP9", _ => "" };
        if !v.is_empty() { parts.push(v.into()); }
    }
    if let Some(ac) = mpv.get("audio-codec-name") {
        let a = match ac.to_lowercase().as_str() { "eac3" => "EAC3", "ac3" => "AC3", "aac" => "AAC", "opus" => "Opus", "truehd" => "TrueHD", "dts" => "DTS", "flac" => "FLAC", _ => "" };
        let ch = match mpv.num("audio-params/channel-count").unwrap_or(0.0) as u32 { 8 => " 7.1", 6 => " 5.1", 2 => " 2.0", _ => "" };
        if !a.is_empty() { parts.push(format!("{a}{ch}")); }
    }
    parts.join(" · ")
}

type Job = Arc<Mutex<Option<Result<Value, String>>>>;
#[derive(Default)]
struct More { items: Vec<Value>, pending: Option<Job>, done: bool } // Browse: pages after the first, fetched as the grid is scrolled

fn job(ctx: &egui::Context, st: &Shared, path: &str, q: &[(&str, &str)], body: Option<Value>) -> Job {
    let out: Job = Arc::default();
    let (o, ctx, st, path) = (out.clone(), ctx.clone(), st.clone(), path.to_string());
    let q: HashMap<String, String> = q.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    thread::spawn(move || {
        *o.lock().unwrap() = Some(core::api(&st, &path, &q, body).map(|v| v.unwrap_or(Value::Null)));
        ctx.request_repaint();
    });
    out
}
fn peek(j: &Option<Job>) -> Option<Result<Value, String>> { j.as_ref().and_then(|j| j.lock().unwrap().clone()) }
fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }
fn bold(t: impl Into<String>) -> RichText { RichText::new(t).family(FontFamily::Name("bold".into())) }
// a live game's description reads "<sport> · <date, time>"
fn sport_of(m: &Value) -> (&str, &str) { let d = s(m, "description"); d.split_once(" · ").unwrap_or((d, "")) }
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
// "10 Nov 2026, 1:00 pm NZDT" -> unix seconds. ponytail: only NZ zones are understood; any other tag gives None (no status shown)
fn start_secs(when: &str) -> Option<i64> {
    let (d, t) = when.split_once(", ")?;
    let mut d = d.split(' ');
    let day: i64 = d.next()?.parse().ok()?;
    let name = d.next()?;
    let mon = MONTHS.iter().position(|m| *m == name)? as i64 + 1;
    let year: i64 = d.next()?.parse().ok()?;
    let mut t = t.split(' ');
    let (h, mi) = t.next()?.split_once(':')?;
    let h = h.parse::<i64>().ok()? % 12 + if t.next()? == "pm" { 12 } else { 0 };
    let off = match t.next()? { "NZDT" => 13, "NZST" => 12, _ => return None };
    Some(unix_days(year, mon, day) * 86400 + h * 3600 + mi.parse::<i64>().ok()? * 60 - off * 3600)
}
fn unix_days(year: i64, mon: i64, day: i64) -> i64 {
    let y = if mon <= 2 { year - 1 } else { year };
    let (era, doy) = (y.div_euclid(400), (153 * (mon + if mon > 2 { -3 } else { 9 }) + 2) / 5 + day - 1);
    let yoe = y - era * 400;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
// an episode's "released", "2027-01-05T02:00:00.000Z" or "2027-01-05" -> (unix seconds, "5 Jan 2027"). ponytail: the date shown is the UTC one
fn released(t: &str) -> Option<(i64, String)> {
    let n = |a: usize, b: usize| t.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (y, m, d) = (n(0, 4)?, n(5, 7).filter(|m| (1..=12).contains(m))?, n(8, 10)?);
    let secs = unix_days(y, m, d) * 86400 + n(11, 13).unwrap_or(0) * 3600 + n(14, 16).unwrap_or(0) * 60;
    Some((secs, format!("{d} {} {y}", MONTHS[m as usize - 1])))
}
// Episodes that have not aired (video id -> the caption to show). Once one is dated in the future every later one counts too, dated or
// not, like the TV; specials (season 0) go by their own date only.
fn unaired(vids: &[Value], now: i64) -> HashMap<String, String> {
    let mut eps: Vec<&Value> = vids.iter().collect();
    eps.sort_by_key(|e| (e["season"].as_i64().unwrap_or(0), e["episode"].as_i64().unwrap_or(0)));
    let (mut ahead, mut out) = (false, HashMap::new());
    for e in eps {
        let date = released(s(e, "released")).filter(|r| r.0 > now);
        let special = e["season"].as_i64().unwrap_or(0) == 0;
        if date.is_none() && (special || !ahead) { continue }
        if !special { ahead = true }
        out.insert(s(e, "id").to_string(), date.map_or("Not yet scheduled".into(), |r| format!("Airs {}", r.1)));
    }
    out
}
fn now_secs() -> i64 { (core::now_ms() / 1000) as i64 }

/// What the player offers at playback time `t`: a skip button, or the Up next card. The rules are the TV's: the card comes with the
/// credits or, with no credits time, for the last 15 s; credits starting in the first half are bad data and never a reason to leave.
#[derive(Debug, PartialEq)]
enum Offer { Skip(String, f64), UpNext }
fn offer(skips: &[core::Skip], t: f64, d: f64, next: bool, dismissed: bool) -> Option<Offer> {
    for label in ["Skip Recap", "Skip Intro"] {
        if let Some(x) = skips.iter().find(|x| x.0 == label && t >= x.1 && t < x.2 - 1.0) { return Some(Offer::Skip(x.0.clone(), x.2)) }
    }
    if d <= 0.0 { return None }
    let credits = skips.iter().find(|x| x.0 == "Skip Credits" && x.1 > d * 0.5 && t >= x.1 && t < x.2);
    if next { return (!dismissed && (credits.is_some() || (d - t <= 15.0 && t > 60.0))).then_some(Offer::UpNext) }
    credits.filter(|x| x.2 < d - 1.0).map(|x| Offer::Skip(x.0.clone(), x.2)) // something follows the credits
}
/// The Trakt scrobble due now, given the last one sent. "stop" goes out once 90% is reached (that is the play), not after the credits:
/// the server sends unsent watched marks to Trakt after 3 minutes, so a later stop would count the title twice.
fn scrobble_due(sent: &str, paused: bool, t: f64, d: f64) -> Option<&'static str> {
    match sent {
        "stop" => None,
        _ if t > d * 0.9 => Some("stop"),
        "start" => paused.then_some("pause"),
        _ => (!paused).then_some("start"),
    }
}
// 0 live, 1 starting within 2h, 2 later, 3 finished, 4 no start time (a channel); plus seconds since the start
fn game_phase(m: &Value, now: i64) -> (u8, i64) {
    let (sport, when) = sport_of(m);
    let Some(start) = start_secs(when) else { return (4, 0) };
    let len = if sport == "american-football" { 4 * 3600 } else { 3 * 3600 }; // ponytail: guessed game length, the addon sends no status
    let ago = now - start;
    (if ago >= len { 3 } else if ago >= 0 { 0 } else if ago > -7200 { 1 } else { 2 }, ago)
}
fn span(secs: i64) -> String { let m = secs.abs() / 60; if m >= 60 { format!("{}h {}m", m / 60, m % 60) } else { format!("{m} min") } }
fn sport_label(k: &str) -> String {
    k.split('-').map(|w| { let mut c = w.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default() }).collect::<Vec<_>>().join(" ")
}
fn sport_color(k: &str) -> Color32 {
    match k { "basketball" => c(0xff8a3d), "football" => c(0x3ddc84), "american-football" => c(0x5b9bff), _ => pl().mark }
}
// Settings widgets: a status chip, and the grouped-row list (label above, inset glass list of rows with hairlines).
fn chip(ui: &mut egui::Ui, text: &str, good: bool) {
    let ink = if good { pl().green } else { pl().weak };
    let g = ui.painter().layout_no_wrap(text.into(), FontId::new(12.0, FontFamily::Name("bold".into())), ink);
    let (r, resp) = ui.allocate_exact_size(g.size() + vec2(22.0, 8.0), Sense::hover());
    ui.painter().rect_filled(r, r.height() / 2.0, ink.gamma_multiply(0.18));
    ui.painter().galley(r.center() - g.size() / 2.0, g, ink);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
}
fn group(ui: &mut egui::Ui, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(10.0);
    ui.label(RichText::new(label.to_uppercase()).size(11.0).strong().color(glass(0.48)));
    ui.add_space(4.0);
    let (fill, stroke) = if pl().light { (Color32::from_white_alpha(175), Stroke::new(1.0, pl().line)) } else { (Color32::from_white_alpha(9), Stroke::NONE) };
    egui::Frame::new().fill(fill).stroke(stroke).corner_radius(16.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        body(ui);
    });
}
// One row of a group; `first` rows have no hairline above them.
fn row<R>(ui: &mut egui::Ui, first: bool, body: impl FnOnce(&mut egui::Ui) -> R) {
    if !first {
        let y = ui.cursor().top();
        ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, if pl().light { pl().line } else { Color32::from_white_alpha(14) }));
    }
    egui::Frame::new().inner_margin(egui::Margin::symmetric(18, 14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        body(ui);
    });
}
// Sleek pill toggle switch matching Addons and Cinema styling.
fn pill_toggle(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let pressed = resp.is_pointer_button_down_on();
    let (track, stroke, thumb) = if pressed {
        (pl().text, Stroke::NONE, pl().bg)
    } else if *on {
        if pl().light {
            (if resp.hovered() { pl().accent.gamma_multiply(0.90) } else { pl().accent }, Stroke::NONE, pl().on_accent)
        } else {
            (if resp.hovered() { glass(0.32) } else { glass(0.24) }, Stroke::new(1.0, glass(0.34)), pl().text)
        }
    } else if resp.hovered() {
        (glass(0.16), Stroke::new(1.0, glass(0.22)), glass(0.88))
    } else {
        (glass(0.10), Stroke::NONE, glass(0.62))
    };
    ui.painter().rect(r, 12.0, track, stroke, StrokeKind::Inside);
    let cx = if *on { r.right() - 12.0 } else { r.left() + 12.0 };
    ui.painter().circle_filled(egui::pos2(cx, r.center().y), 8.0, thumb);
    if resp.clicked() { *on = !*on; return true }
    false
}
// Right-aligned controls on one line (kept inside a horizontal so the vertical centring stays on the row).
fn rtl<R>(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui) -> R) { ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), body)); }
// Row with a title and grey hint on the left and a control on the right.
fn title_row(ui: &mut egui::Ui, first: bool, title: &str, hint: &str, right: impl FnOnce(&mut egui::Ui)) {
    row(ui, first, |ui| ui.horizontal(|ui| {
        ui.vertical(|ui| { ui.label(bold(title).size(14.5)); if !hint.is_empty() { ui.label(RichText::new(hint).color(pl().weak).size(12.5)); } });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    }));
}
fn accent_btn(label: &str) -> egui::Button<'static> {
    if pl().light {
        egui::Button::new(bold(label).color(pl().on_accent)).fill(pl().accent).stroke(Stroke::NONE).corner_radius(18.0)
    } else {
        egui::Button::new(bold(label).color(pl().text)).fill(glass(0.20)).stroke(Stroke::new(1.0, glass(0.30))).corner_radius(18.0)
    }
}
fn plain_btn(label: &str) -> egui::Button<'static> { egui::Button::new(label.to_string()).corner_radius(18.0) }
// A masked API key group: status row, field row, Clear/Save row. Returns (save, clear) clicks.
fn key_group(ui: &mut egui::Ui, label: &str, title: &str, hint: &str, status: Option<(&str, bool)>, ready: bool, can_clear: bool, key: &mut String, placeholder: &str) -> (bool, bool) {
    let (mut save, mut clear) = (false, false);
    group(ui, label, |ui| {
        title_row(ui, true, title, hint, |ui| { match status { Some((t, good)) => chip(ui, t, good), None => { ui.spinner(); } } });
        row(ui, false, |ui| { ui.add(egui::TextEdit::singleline(key).password(true).hint_text(placeholder).desired_width(ui.available_width())); });
        row(ui, false, |ui| rtl(ui, |ui| {
            save = ui.add_enabled(ready && !key.trim().is_empty(), accent_btn("Save key")).clicked();
            clear = ui.add_enabled(ready && can_clear, plain_btn("Clear")).clicked();
        }));
    });
    (save, clear)
}
const SETTINGS_TABS: [(&str, &str); 5] = [("\u{E77B}", "Accounts"), ("\u{E716}", "Profiles"), ("\u{E768}", "Playback"), ("\u{E790}", "Appearance"), ("\u{E946}", "About")]; // Segoe MDL2 glyphs: person, people, play, palette, info
fn settings_sidebar(ui: &mut egui::Ui, tab: &mut usize) {
    ui.add_space(4.0);
    ui.horizontal(|ui| { ui.add_space(10.0); ui.label(bold("Settings").size(24.0)); });
    ui.add_space(14.0);
    ui.spacing_mut().item_spacing.y = 4.0;
    for (i, (glyph, name)) in SETTINGS_TABS.iter().enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
        let active = *tab == i;
        let hot = resp.hovered();
        let (fill, stroke) = if active {
            (glass(0.09), Stroke::new(1.0, glass(0.14)))
        } else if hot {
            (glass(0.06), Stroke::new(1.0, glass(0.10)))
        } else {
            (Color32::TRANSPARENT, Stroke::NONE)
        };
        if fill != Color32::TRANSPARENT {
            ui.painter().rect(r, 12.0, fill, stroke, StrokeKind::Inside);
        }
        let ink = if active || hot { pl().text } else { glass(0.62) };
        ui.painter().text(r.left_center() + vec2(22.0, 0.0), egui::Align2::CENTER_CENTER, *glyph, FontId::new(14.0, FontFamily::Name("icons".into())), ink);
        ui.painter().text(r.left_center() + vec2(44.0, 0.0), egui::Align2::LEFT_CENTER, *name, FontId::new(14.5, FontFamily::Name("bold".into())), ink);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { *tab = i }
    }
}
// 4-state seamless glass capsule: idle (borderless), hover (soft glass + hairline), selected (frosted light-white), pressed (solid white).
fn capsule(ui: &egui::Ui, r: egui::Rect, resp: &egui::Response, label: &str, on: bool, idle: Color32, size: f32) {
    let pressed = resp.is_pointer_button_down_on();
    let (fill, stroke, ink) = if pressed {
        (pl().text, Stroke::NONE, pl().bg)
    } else if on {
        if resp.hovered() { (glass(0.24), Stroke::new(1.0, glass(0.36)), pl().text) }
        else { (glass(0.18), Stroke::new(1.0, glass(0.28)), pl().text) }
    } else if resp.hovered() {
        (glass(0.11), Stroke::new(1.0, glass(0.20)), pl().text)
    } else {
        (idle, Stroke::NONE, glass(0.72))
    };
    ui.painter().rect(r, r.height() / 2.0, fill, stroke, StrokeKind::Inside);
    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::new(size, FontFamily::Name("bold".into())), ink);
}
fn pill(ui: &mut egui::Ui, label: &str, on: bool, size: f32) -> bool {
    let w = ui.painter().layout_no_wrap(label.into(), FontId::new(size, FontFamily::Name("bold".into())), pl().text).size().x;
    let (r, resp) = ui.allocate_exact_size(vec2(w + 30.0, size + 18.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    capsule(ui, r, &resp, label, on, glass(0.06), size);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, label));
    resp.clicked()
}
// The main PLAY button: luminous frosted glass at rest, brighter + rim on hover, solid white when pressed (accent in Boreal light theme).
fn play_btn(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let measure = ui.painter().layout_no_wrap(label.into(), FontId::new(14.5, FontFamily::Name("bold".into())), pl().text);
        let (r, resp) = ui.allocate_exact_size(vec2(measure.size().x + 66.0, 42.0), Sense::click());
        let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
        let pressed = enabled && resp.is_pointer_button_down_on();
        let hot = enabled && resp.hovered();
        let (fill, stroke, ink) = if pl().light {
            let f = if pressed { pl().accent.gamma_multiply(0.80) } else if hot { pl().accent.gamma_multiply(0.90) } else { pl().accent };
            (f, Stroke::NONE, pl().on_accent)
        } else if pressed {
            (pl().text, Stroke::NONE, pl().bg)
        } else if hot {
            (glass(0.28), Stroke::new(1.0, glass(0.42)), pl().text)
        } else {
            (glass(0.20), Stroke::new(1.0, glass(0.28)), pl().text)
        };
        ui.painter().rect(r, 21.0, fill, stroke, StrokeKind::Inside);
        let galley = ui.painter().layout_no_wrap(label.into(), FontId::new(14.5, FontFamily::Name("bold".into())), ink);
        let (x, cy) = (r.left() + 24.0, r.center().y);
        ui.painter().add(egui::Shape::convex_polygon(vec![egui::pos2(x, cy - 6.5), egui::pos2(x, cy + 6.5), egui::pos2(x + 11.0, cy)], ink, Stroke::NONE));
        ui.painter().galley(egui::pos2(x + 19.0, cy - galley.size().y / 2.0), galley, ink);
        resp
    }).inner
}
// Secondary glass pill button: borderless at rest, lifts with subtle hairline on hover, solid white when pressed.
fn glass_btn(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let measure = ui.painter().layout_no_wrap(label.into(), FontId::new(14.0, FontFamily::Name("bold".into())), pl().text);
        let (r, resp) = ui.allocate_exact_size(vec2((measure.size().x + 40.0).max(96.0), 42.0), Sense::click());
        let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
        let pressed = enabled && resp.is_pointer_button_down_on();
        let hot = enabled && resp.hovered();
        let (fill, stroke, ink) = if pressed {
            (pl().text, Stroke::NONE, pl().bg)
        } else if hot {
            (glass(0.15), Stroke::new(1.0, glass(0.24)), pl().text)
        } else {
            (glass(0.09), Stroke::NONE, glass(0.88))
        };
        ui.painter().rect(r, 21.0, fill, stroke, StrokeKind::Inside);
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::new(14.0, FontFamily::Name("bold".into())), ink);
        resp
    }).inner
}
// A gradient of colour stops (0..1) over a rectangle, left to right or top to bottom.
fn fade(p: &egui::Painter, r: egui::Rect, across: bool, stops: &[(f32, Color32)]) {
    let mut mesh = egui::Mesh::default();
    for (i, (at, col)) in stops.iter().enumerate() {
        let (a, b) = if across { let x = egui::lerp(r.x_range(), *at); (egui::pos2(x, r.top()), egui::pos2(x, r.bottom())) } else { let y = egui::lerp(r.y_range(), *at); (egui::pos2(r.left(), y), egui::pos2(r.right(), y)) };
        mesh.colored_vertex(a, *col);
        mesh.colored_vertex(b, *col);
        if i > 0 { let k = 2 * i as u32; mesh.add_triangle(k - 2, k - 1, k); mesh.add_triangle(k - 1, k + 1, k); }
    }
    p.add(egui::Shape::mesh(mesh));
}
// The picture behind Home and the title pages, as on the TV: it fills the window, fades into the page colour on the left and at the
// foot, and `dim` lays the page colour over it once the page is scrolled.
fn backdrop(ui: &egui::Ui, art: &str, dim: f32) {
    let (r, bg) = (ui.max_rect(), pl().bg);
    App::cover(ui, art, r, 0.0, 0.2);
    fade(ui.painter(), r, true, &[(0.0, bg.gamma_multiply(0.94)), (0.36, bg.gamma_multiply(0.60)), (0.68, Color32::TRANSPARENT)]);
    fade(ui.painter(), r, false, &[(0.0, bg.gamma_multiply(0.60)), (0.22, Color32::TRANSPARENT), (0.50, Color32::TRANSPARENT), (0.86, bg.gamma_multiply(0.88)), (1.0, bg)]);
    ui.painter().rect_filled(r, 0.0, bg.gamma_multiply(dim));
}
// The title's artwork by IMDb id (`kind`: logo or background), the source the TV app uses; empty for ids it does not know.
fn imdb_art(m: &Value, kind: &str) -> String {
    let id = s(m, "id").split(':').next().unwrap_or("");
    if id.strip_prefix("tt").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) { format!("https://images.metahub.space/{kind}/medium/{id}/img") } else { String::new() }
}
// The title's own logo, or its name in large type when it has none.
fn title_art(ui: &mut egui::Ui, m: &Value, max: egui::Vec2, size: f32) {
    let url = imdb_art(m, "logo");
    if !url.is_empty() {
        let img = egui::Image::new(url);
        match img.load_for_size(ui.ctx(), max) {
            Ok(egui::load::TexturePoll::Ready { texture }) => {
                let fit = texture.size * (max.x / texture.size.x).min(max.y / texture.size.y);
                let (r, resp) = ui.allocate_exact_size(fit, Sense::hover());
                img.paint_at(ui, r);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, s(m, "name")));
                return;
            }
            Ok(_) => { ui.allocate_exact_size(max, Sense::hover()); return } // still loading: hold the space, so the name does not flash up first
            Err(_) => {}
        }
    }
    ui.add(egui::Label::new(bold(s(m, "name")).color(pl().text).size(size)).wrap());
}
// search + type filter shared by the three Addons tabs; "other" means any type besides movie and series
fn addon_matches(a: &Value, q: &str, kind: &str) -> bool {
    let types: Vec<&str> = arr(&a["types"]).iter().filter_map(|t| t.as_str()).collect();
    let kind_ok = match kind { "" => true, "other" => types.iter().any(|t| *t != "movie" && *t != "series"), k => types.contains(&k) };
    kind_ok && (q.is_empty() || s(a, "name").to_lowercase().contains(q) || s(a, "description").to_lowercase().contains(q))
}
// Horizontal carousel scroll area without the floating scrollbar thumb that looks like an underline under the first card.
fn hscroll(id: impl std::hash::Hash + std::fmt::Debug) -> egui::ScrollArea {
    egui::ScrollArea::horizontal().id_salt(id).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
}
// Paints a remote logo only once it has loaded: egui's own error and spinner marks would sit on top of the initial placeholder
fn paint_logo(ui: &egui::Ui, url: &str, r: egui::Rect) {
    let img = egui::Image::new(url).corner_radius(12.0).fit_to_exact_size(r.size());
    if let Ok(egui::load::TexturePoll::Ready { .. }) = img.load_for_size(ui.ctx(), r.size()) { img.paint_at(ui, r); }
}
fn arr(v: &Value) -> &[Value] { v.as_array().map_or(&[], |a| a.as_slice()) }
fn join(v: &Value) -> String { arr(v).iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ") }
fn cap(t: &str) -> String { let mut c = t.chars(); c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect()) }
fn trailer_id(m: &Value) -> Option<&str> {
    arr(&m["trailerStreams"]).iter().filter_map(|t| t["ytId"].as_str())
        .chain(arr(&m["trailers"]).iter().filter(|t| s(t, "type").eq_ignore_ascii_case("trailer")).filter_map(|t| t["source"].as_str()))
        .find(|id| id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}
fn rating_text(m: &Value) -> String {
    [("IMDb", s(m, "imdbRating")), ("TMDB", s(m, "tmdbRating"))].iter().filter(|(_, r)| !r.is_empty()).map(|(label, r)| format!("{label} {r}")).collect::<Vec<_>>().join("  \u{b7}  ")
}
fn catalog_label(c: &Value) -> String {
    let typ = s(c, "displayType");
    format!("{} - {}", s(c, "name"), if typ == s(c, "type") { cap(typ) } else { typ.to_owned() })
}

// Shuffle each catalogue independently, then take turns so large catalogues cannot dominate.
fn banner_mix(rows: &[(Value, Value)], random: &RandomState) -> Vec<Value> {
    let cinemeta = |c: &Value| s(c, "addonName").to_ascii_lowercase().contains("cinemeta");
    let preferred = rows.iter().filter(|(c, _)| cinemeta(c)).min_by_key(|(c, _)| s(c, "id") != "lastUpdate");
    let mut featured = Vec::new();
    let take = |featured: &mut Vec<Value>, items: &Value, limit: usize, recent: bool| {
        let mut pool: Vec<_> = arr(items).iter().filter(|m| s(m, "type") == "movie" && !s(m, "id").is_empty()).take(if recent { 20 } else { usize::MAX }).collect();
        pool.sort_by_key(|m| random.hash_one(s(m, "id")));
        for m in pool {
            if featured.len() >= limit { break }
            if !featured.iter().any(|v: &Value| s(v, "id") == s(m, "id")) { featured.push(m.clone()) }
        }
    };
    if let Some((_, items)) = preferred { take(&mut featured, items, 3, true) }
    let mut others: Vec<_> = rows.iter().filter(|(c, _)| !cinemeta(c)).collect();
    others.sort_by_key(|(c, _)| random.hash_one((c["addon"].to_string(), s(c, "id"))));
    // Take one unique movie per catalogue before filling any remaining slots.
    for (_, items) in &others { let limit = (featured.len() + 1).min(5); take(&mut featured, items, limit, false); }
    for (_, items) in rows { take(&mut featured, items, 5, false) }
    featured
}


// like cover_uv, but `focus_y` (0 top .. 1 bottom) picks which band survives when the image is cropped vertically
fn cover_uv_at(image: egui::Vec2, target: egui::Vec2, focus_y: f32) -> egui::Rect {
    let scale = (target.x / image.x).max(target.y / image.y);
    let visible = target / (image * scale);
    // an exact aspect match leaves min and max a float ulp apart the wrong way round, and f32::clamp panics on that
    let (lo, hi) = (visible.y / 2.0, (1.0 - visible.y / 2.0).max(visible.y / 2.0));
    let cy = (lo + (1.0 - visible.y) * focus_y).clamp(lo, hi);
    egui::Rect::from_center_size(egui::pos2(0.5, cy), visible)
}

#[cfg(test)]
mod artwork_tests {
    use super::*;
    #[test]
    fn banner_prefers_recent_cinemeta_and_mixes_unique_catalogues() {
        let movies = |prefix: &str, source: u64| Value::Array((0..30).map(|i| json!({"id":format!("{prefix}{i}"),"type":"movie","sourceAddon":source})).collect());
        let rows = vec![
            (json!({"addonName":"Cinemeta","addon":0,"id":"top"}), movies("old", 0)),
            (json!({"addonName":"Cinemeta","addon":0,"id":"lastUpdate"}), movies("new", 0)),
            (json!({"addonName":"Marvel","addon":1,"id":"a"}), movies("marvel", 1)),
            (json!({"addonName":"Other","addon":2,"id":"b"}), movies("other", 2)),
        ];
        let random = RandomState::new();
        let mix = banner_mix(&rows, &random);
        assert_eq!(mix.len(), 5);
        assert_eq!(mix, banner_mix(&rows, &random));
        assert_eq!(mix.iter().filter(|m| s(m, "id").starts_with("new")).count(), 3);
        assert!(mix[..3].iter().all(|m| s(m, "id")[3..].parse::<usize>().unwrap() < 20));
        assert!(mix.iter().any(|m| m["sourceAddon"] == 1));
        assert!(mix.iter().any(|m| m["sourceAddon"] == 2));
        assert_eq!(banner_mix(&rows[2..], &random).len(), 5);
        let duplicate = json!([{ "id":"same", "type":"movie", "sourceAddon":7 }, {"id":"same","type":"movie"}, {"id":"series","type":"series"}]);
        let mix = banner_mix(&[(rows[2].0.clone(), duplicate)], &random);
        assert_eq!(mix.len(), 1);
        assert_eq!(mix[0]["sourceAddon"], 7);
        assert!(banner_mix(&[], &random).is_empty());
    }

    #[test]
    fn cover_crops_without_stretching() {
        let portrait = cover_uv_at(vec2(400.0, 600.0), POSTER, 0.5);
        assert_eq!(portrait.min, egui::pos2(0.0, 0.0));
        assert_eq!(portrait.max, egui::pos2(1.0, 1.0));
        // same-shape art (no vertical crop) must not panic, whatever the focus
        for focus in [0.0, 0.3, 1.0] {
            let exact = cover_uv_at(vec2(1920.0, 1080.0), vec2(1280.0, 720.0), focus);
            assert!((exact.height() - 1.0).abs() < 1e-5);
            let tall = cover_uv_at(vec2(1000.0, 1000.0), vec2(1000.0, 333.0), focus);
            assert!(tall.min.y >= -1e-6 && tall.max.y <= 1.0 + 1e-6);
        }
        let wide = cover_uv_at(vec2(1920.0, 1080.0), vec2(600.0, 300.0), 0.5);
        assert!((wide.width() * 1920.0 / (wide.height() * 1080.0) - 2.0).abs() < 0.001);
        assert_eq!(wide.center(), egui::pos2(0.5, 0.5));
    }

    #[test]
    fn bundled_tmdb_logo_is_a_decodable_png_with_original_aspect() {
        let image = image::load_from_memory(include_bytes!("../assets/tmdb.png")).unwrap();
        assert_eq!((image.width(), image.height()), (330, 238));
        assert!((image.width() as f64 / image.height() as f64 - 185.04 / 133.4).abs() < 0.002);
    }

    #[test]
    fn bundled_provider_logos_are_all_decodable() {
        let logos: [(&str, &[u8]); 13] = [
            ("8", include_bytes!("../assets/providers/netflix.png")),
            ("9", include_bytes!("../assets/providers/prime.png")),
            ("350", include_bytes!("../assets/providers/apple.png")),
            ("337", include_bytes!("../assets/providers/disney.png")),
            ("15", include_bytes!("../assets/providers/hulu.png")),
            ("1899", include_bytes!("../assets/providers/max.png")),
            ("531", include_bytes!("../assets/providers/paramount.png")),
            ("386", include_bytes!("../assets/providers/peacock.png")),
            ("283", include_bytes!("../assets/providers/crunchyroll.png")),
            ("73", include_bytes!("../assets/providers/tubi.png")),
            ("99", include_bytes!("../assets/providers/shudder.png")),
            ("11", include_bytes!("../assets/providers/mubi.png")),
            ("430", include_bytes!("../assets/providers/hidive.jpg")),
        ];
        for (id, bytes) in logos {
            assert!(provider_logo(id).is_some(), "missing provider_logo for {id}");
            let img = image::load_from_memory(bytes).expect("provider logo should decode");
            assert!(img.width() >= 32 && img.height() >= 32, "logo {id} too small");
        }
    }

    #[test]
    fn trailer_uses_valid_provider_ids_only() {
        assert_eq!(trailer_id(&json!({"trailerStreams":[{"ytId":"bad?secret=1"},{"ytId":"Abc_123-xyz"}]})), Some("Abc_123-xyz"));
        assert_eq!(trailer_id(&json!({"trailers":[{"type":"Trailer","source":"Abc_123-xyz"}]})), Some("Abc_123-xyz"));
        assert_eq!(trailer_id(&json!({"trailers":[{"type":"Clip","source":"Abc_123-xyz"},{"type":"Trailer","source":"https://evil.example"}]})), None);
        assert_eq!(trailer_id(&json!({})), None);
    }
}

#[allow(dead_code)]
#[derive(Clone, PartialEq)]
enum View { Profiles, Home, Discover, Live, Search(String), Collection(String, String, String, String), Anime(usize), Library, Addons, Settings, Detail(String, String, Option<u64>) } // Collection(title, type, TMDB genre id, TMDB provider id)

#[derive(Default)]
struct Act { play: Option<(Value, Value)>, trailer: Option<(String, String)>, go: Option<View>, inspect: Option<Value>, remove: Option<String>, list: Option<Value>, discover: Option<usize>, mark: Option<(Value, String)> } // list: a change to My List, { add } or { remove }; mark: (series, video id) to mark as watched

struct App {
    st: Shared,
    view: View,
    inspect: Option<Value>,      // Boreal docked right-hand Quick Inspect sheet item
    profs: Option<Job>,          // /api/profiles: the last answer (or the change in flight)
    prof_list: Value,            // the last good list, kept while a change is in flight or failed
    back: Option<(String, f32)>, // the picture behind the page and how far the page colour covers it (0..1)
    me_open: Option<egui::Rect>, // the profile menu is open under the avatar at this rect
    prof_gate: bool,             // "Who's watching?" at launch: the other pages wait until a profile is picked
    prof_new: String,            // Settings > Profiles: the new profile's name
    prof_edit: Option<(String, String)>, // (id, name) being renamed
    prof_confirm: Option<String>, // id whose removal waits for a second click
    pin: Option<PinPad>,
    query: String,
    focus_search: bool,
    app_update: Option<Arc<Mutex<Option<Result<ReleaseInfo, String>>>>>,
    app_update_dl: Option<Arc<Mutex<UpdateDl>>>,
    lib_tab: usize,                        // Library view: 0 = Library, 1 = Cinema Passport
    cowatch: Vec<String>,                  // "Watching with…" co-watcher profile IDs (empty = solo)
    cowatch_hide_seen: bool,               // hide titles already watched by anyone in the co-watch group
    cowatch_seen: std::collections::HashSet<String>,
    library: Option<Job>,
    age_overrides: Option<Job>,            // Settings > Profiles > Title overrides (/api/age/overrides)
    ov_prof: String,
    ov_key: String,
    ov_is_series: bool,
    mylist: Option<Job>,                   // My List: a read or change in flight, or its error
    mylist_last: Value,                    // its last answer { list, stale }, kept up meanwhile; Null until there is one
    lib_poll: Option<Job>,                 // library re-fetch while a details page is open, so "% watched" follows mpv
    lib_at: std::time::Instant,
    catalogs: Option<Job>,
    rows: HashMap<usize, Job>,             // catalog rows stay cached across visits
    more: HashMap<usize, More>,
    disc: usize,                           // catalog shown on Browse > Catalogues
    browse_mode: usize,                    // Browse tab: 0 = Discover, 1 = Catalogues
    browse_type: &'static str,             // Discover type: "movie", "series", or "anime"
    browse_genre: String,                  // Discover genre name ("" = All)
    browse_provider: String,               // Discover TMDB watch-provider id ("" = All Services)
    browse_sort: String,                   // Discover sort ("" = default: trending if unfiltered, else popular)
    browse_page: u32,
    browse_pages: u32,
    browse_anime_cat: String,
    browse_anime_step: usize,
    browse_job: Option<Job>,
    page: Option<Job>,                     // search results / meta / addons, whichever the view needs
    season: Option<i64>,
    quality: &'static str,                 // quality chip on the sources drawer ("" = all)
    featured: usize,                       // selected banner title
    feature_mix: Option<Vec<Value>>,       // frozen after all catalogue requests finish
    feature_random: RandomState,
    hero: Option<(String, Job)>,           // streams of the home billboard title, fetched for one-click play
    streams: Option<(String, String, Job)>, // (videoId, label, job)
    addon_url: String,
    catalogues: [Option<Job>; 2],          // Addons > Community / Official: Stremio's lists, fetched once per visit
    addon_tab: usize,                      // 0 Installed, 1 Community, 2 Official
    addon_kind: &'static str,              // type filter: "" (all), movie, series, other
    addon_q: String,                       // search box
    cfg_open: Option<(String, Job)>,       // Configure pressed: (clipboard text at that moment, the open-configure check); config_new is set only if the page exists
    cfg_err: Option<String>,
    addon_limit: usize,                    // Community/Official cards shown so far (Show more adds a page)
    addon_key: (usize, &'static str, String), // tab, type filter and search the limit was set for; a change resets it
    shared: Option<String>,                // Community/Official Share: the catalogue link last copied (its card says "Link copied")
    config_new: Option<String>,            // Community/Official gear: clipboard text when the browser opened; the next manifest link copied is installed
    updates_at: std::time::Instant,        // when the update check last started; it re-runs every 30 minutes
    updates: Option<Job>,                  // Installed tab: addons whose live manifest version differs from the loaded one
    catalogues_stale: bool,                // an install/remove is in flight: refetch the lists once it has finished, so "Installed" is right
    configuring: Option<(u64, String)>,    // Addons > Configure: (addon idx, clipboard text when the browser was opened)
    tmdb_key: String,
    tmdb_settings: Option<Job>,
    rd_key: String,
    settings_tab: usize,
    coll_sort: String,
    coll_page: u32,
    coll_pages: u32, // Collection view: chosen sort ("" = the default), page, and the page count of the last result
    coll_step: usize, // Anime view: titles per page, taken from the addon's first page (the addon sets the page size)
    trend_rows: HashMap<String, Job>,      // Home trending rows, one per type; cleared after Settings so a new TMDB key takes effect
    srv_rows: HashMap<&'static str, (Value, Option<Job>)>, // Home rows from the server (path -> last answer, refresh in flight): re-read on each visit, the old answer stays up meanwhile
    recent: Option<Job>,                   // recent searches, listed under the empty search box
    recent_open: Option<egui::Rect>,       // that list is open under the search box at this rect
    next_settings: Option<Job>,
    p2p_settings: Option<Job>,
    rd_settings: Option<Job>,
    trakt_id: String,
    trakt_secret: String,
    trakt_settings: Option<Job>,
    sub_settings: Option<Job>,
    trakt_code: Option<(String, String)>,  // (code, URL) shown while the user approves the sign-in on trakt.tv
    trakt_polled: std::time::Instant,
    hero_art: Option<(String, Job)>,       // TMDB backdrop of the banner title, when the addon has none
    similar: Option<(String, Job)>,        // title page's "More like this" row: (title id, /api/similar)
    to_top: bool,                          // a title page was just opened (maybe from another one's row): scroll back to the top
    status: Arc<Mutex<String>>,
    pending: Pending,
    player: Option<Player>,
    fullscreen: bool,
    on_top: bool,                          // player: P toggles always-on-top (a poor man's picture-in-picture)
    after: Option<Next>,                   // episode to open once the current player has closed
}

// Segoe UI (regular + semibold) when Windows has it; egui's bundled font stays as fallback
fn setup(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut bold_fam = vec![];
    for (name, file, bold) in [("segoe", "segoeui.ttf", false), ("segoe-b", "seguisb.ttf", true)] {
        if let Ok(b) = std::fs::read(format!("C:/Windows/Fonts/{file}")) {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(b)));
            if bold { bold_fam.push(name.to_string()) } else { fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, name.into()) }
        }
    }
    let icons = std::fs::read("C:/Windows/Fonts/segmdl2.ttf").ok().map(|b| fonts.font_data.insert("icons".into(), Arc::new(egui::FontData::from_owned(b)))).map_or_else(|| fallback.clone(), |_| vec!["icons".to_string()]);
    fonts.families.insert(FontFamily::Name("icons".into()), icons);
    bold_fam.extend(fallback);
    fonts.families.insert(FontFamily::Name("bold".into()), bold_fam);
    ctx.set_fonts(fonts);
    apply(ctx);
}

// egui visuals from the current palette; called at start and whenever a theme swatch is clicked
fn apply(ctx: &egui::Context) {
    let mut v = if pl().light { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.panel_fill = pl().bg;
    v.window_fill = pl().panel;
    v.extreme_bg_color = pl().panel;
    v.faint_bg_color = pl().panel;
    v.weak_text_color = Some(pl().weak);
    v.selection.bg_fill = pl().accent.gamma_multiply(0.35);
    v.selection.stroke.color = pl().text;
    v.widgets.noninteractive.fg_stroke.color = pl().text;
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] { w.fg_stroke.color = pl().text; w.corner_radius = 16.0.into(); }
    v.widgets.inactive.weak_bg_fill = glass(0.08);
    v.widgets.inactive.bg_fill = glass(0.08);
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.weak_bg_fill = glass(0.15);
    v.widgets.hovered.bg_fill = glass(0.15);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, glass(0.24));
    v.widgets.active.weak_bg_fill = pl().text;
    v.widgets.active.bg_fill = pl().text;
    v.widgets.active.bg_stroke = Stroke::NONE;
    v.widgets.active.fg_stroke.color = pl().bg;
    ctx.set_visuals(v);
    ctx.all_styles_mut(|st| { st.interaction.selectable_labels = false; st.spacing.item_spacing = vec2(10.0, 8.0); st.spacing.button_padding = vec2(12.0, 6.0); });
}

fn app_icon() -> egui::IconData {
    let (w, h) = (64usize, 64usize);
    let mut rgba = vec![0u8; w * h * 4];
    let (cx, cy) = (31.5f32, 31.5f32);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32);
            let dx = (fx - cx).abs() - 18.0;
            let dy = (fy - cy).abs() - 18.0;
            let sd = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 12.0;
            let i = (y * w + x) * 4;
            if sd <= 0.5 {
                let a = ((0.5 - sd).clamp(0.0, 1.0) * 255.0) as u8;
                let mut col = [9u8, 11, 16, a];
                let dist = (fx - cx).hypot(fy - cy);
                if dist <= 18.0 { col = [255, 77, 94, a]; }
                let (px, py) = (fx - 27.0, fy - cy);
                if px >= 0.0 && px <= 14.0 && py.abs() <= (14.0 - px) * 0.62 { col = [255, 255, 255, a]; }
                rgba[i..i + 4].copy_from_slice(&col);
            }
        }
    }
    egui::IconData { rgba, width: w as u32, height: h as u32 }
}

pub fn run(st: Shared) {
    let opts = eframe::NativeOptions { viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 660.0]).with_position([40.0, 20.0]).with_maximized(true).with_icon(app_icon()).with_title("MewtFlick"), renderer: eframe::Renderer::Glow, ..Default::default() };
    let _ = eframe::run_native("MewtFlick", opts, Box::new(move |cc| {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let saved = std::fs::read_to_string("theme.txt").map(|t| theme_index(&t)).unwrap_or(0);
        THEME.store(saved, std::sync::atomic::Ordering::Relaxed);
        setup(&cc.egui_ctx);
        thread::spawn(|| { crate::player::available(); }); // loading the 112 MB libmpv on the first click froze the window for seconds
        // the Addons tab and type filter come back as the user left them (two public keys; read here so the first frame is right)
        let saved: Value = std::fs::read_to_string("config.json").ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        let saved_tab = saved["addonsTab"].as_u64().filter(|t| *t < 3).unwrap_or(0) as usize;
        let saved_kind: &'static str = match saved["addonsKind"].as_str() { Some("movie") => "movie", Some("series") => "series", Some("other") => "other", _ => "" };
        let profiles = core::api(&st, "/api/profiles", &HashMap::new(), None).ok().flatten().unwrap_or(Value::Null);
        let gate = profiles["ask"] == true; // more than one profile, or a locked main one: ask who is watching first
        let mut app = App { st, view: View::Home, inspect: None, profs: None, prof_list: profiles, back: None, me_open: None, prof_gate: gate, prof_new: String::new(), prof_edit: None, prof_confirm: None, pin: None, query: String::new(), focus_search: false, app_update: None, app_update_dl: None, lib_tab: 0, cowatch: Vec::new(), cowatch_hide_seen: true, cowatch_seen: std::collections::HashSet::new(), library: None, age_overrides: None, ov_prof: String::new(), ov_key: String::new(), ov_is_series: false, mylist: None, mylist_last: Value::Null, lib_poll: None, lib_at: std::time::Instant::now(), catalogs: None, rows: HashMap::new(), more: HashMap::new(), disc: 0, browse_mode: 0, browse_type: "movie", browse_genre: String::new(), browse_provider: String::new(), browse_sort: String::new(), browse_page: 1, browse_pages: 1, browse_anime_cat: String::new(), browse_anime_step: 0, browse_job: None, page: None, season: None, quality: "", featured: 0, feature_mix: None, feature_random: RandomState::new(), hero: None, hero_art: None, similar: None, to_top: false, streams: None, addon_url: String::new(), catalogues: [None, None], addon_tab: saved_tab, addon_kind: saved_kind, addon_limit: 30, addon_key: (usize::MAX, "", String::new()), addon_q: String::new(), cfg_open: None, cfg_err: None, shared: None, config_new: None, updates: None, updates_at: std::time::Instant::now(), catalogues_stale: false, configuring: None, tmdb_key: String::new(), rd_key: String::new(), settings_tab: 0, coll_sort: String::new(), coll_page: 1, coll_pages: 1, coll_step: 0, trend_rows: HashMap::new(), srv_rows: HashMap::new(), recent: None, recent_open: None, next_settings: None, p2p_settings: None, rd_settings: None, tmdb_settings: None, trakt_id: String::new(), trakt_secret: String::new(), trakt_settings: None, sub_settings: None, trakt_code: None, trakt_polled: std::time::Instant::now(), status: Arc::default(), pending: Arc::default(), player: None, fullscreen: false, on_top: false, after: None };
        app.go(&cc.egui_ctx, if gate { View::Profiles } else { View::Home });
        Ok(Box::new(app))
    }));
}

// asks the core to record the play, starts mpv and hands it to the UI; runs on its own thread
fn open(st: &Shared, status: &Arc<Mutex<String>>, pending: &Pending, x: &Value, m: &Value, typ: &str, vid: &str, label: &str) {
    let t0 = Instant::now();
    let embedded = crate::player::available(); // else external mpv, as before
    let body = json!({ "type": typ, "id": m["id"], "videoId": vid, "name": label, "title": m["name"], "poster": m["poster"], "sourceAddon": m["sourceAddon"], "stream": x, "subtitles": [], "embedded": embedded });
    let res = match core::api(st, "/api/play", &HashMap::new(), Some(body)) {
        Ok(Some(v)) if embedded => {
            core::trace(&format!("click: /api/play answered in {} ms", t0.elapsed().as_millis()));
            let sub_set = core::api(st, "/api/settings/subtitles", &HashMap::new(), None).ok().flatten().unwrap_or(Value::Null);
            let (provider, lang) = (s(&sub_set, "provider").to_string(), sub_set["lang"].as_str().unwrap_or("eng").to_string());
            let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect::<Vec<_>>();
            match crate::player::Mpv::new(s(&v, "url"), v["start"].as_u64(), &list("subs"), &list("headers"), s(&v, "title"), &lang) {
                Ok(mpv) => {
                    core::trace(&format!("click: libmpv created and loadfile sent {} ms after the click", t0.elapsed().as_millis()));
                    let mpv = Arc::new(mpv);
                    let skips = Arc::new(Mutex::new(Vec::new()));
                    *pending.lock().unwrap() = Some((mpv.clone(), label.to_string(), Some(ProgressTarget { id: s(&v, "id").into(), typ: typ.into(), video: s(&v, "video").into(), skips: skips.clone() }), next_ep(m, typ, vid, App::quality(x)), m.clone()));
                    status.lock().unwrap().clear();
                    { let (typ, video) = (typ.to_string(), s(&v, "video").to_string()); thread::spawn(move || {
                        let first = core::theintrodb(&typ, &video);
                        *skips.lock().unwrap() = first.clone(); // shown at once: the second source may be slow
                        let all = core::with_introdb(&typ, &video, first);
                        *skips.lock().unwrap() = all;
                    }); }
                    // subtitles are looked up after playback is under way; sub-add needs the file loaded first
                    let mut q: HashMap<String, String> = HashMap::from([("type".into(), typ.to_string()), ("id".into(), vid.to_string())]);
                    if let Some(f) = x["behaviorHints"]["filename"].as_str() { q.insert("filename".into(), f.into()); }
                    let subs = core::api(st, "/api/subtitles", &q, None).ok().flatten().unwrap_or(Value::Null);
                    let mut sources = Vec::new(); // (url, track title, addon), so playback and the menu can identify the chosen provider
                    for u in subs.as_array().into_iter().flatten() { sources.push((s(u, "url").to_string(), u["label"].as_str().or(u["addonName"].as_str()).unwrap_or("Subtitles").to_string(), s(u, "addonName").to_string())); }
                    *SUB_PREF.lock().unwrap() = (provider.clone(), sources.clone());
                    for _ in 0..60 { if mpv.get("duration").is_some() { break } thread::sleep(Duration::from_millis(500)) }
                    core::trace(&format!("click: mpv reported a duration (file playable) {} ms after the click", t0.elapsed().as_millis()));
                    let cur_tr = tracks(&mpv);
                    let force_eng = lang == "off" && needs_eng_subs_for_audio(&cur_tr);
                    let off = lang == "off" && !force_eng; // the menu still lists English tracks, none is switched on unless audio has no English
                    let want = if lang == "off" { "eng" } else { lang.as_str() };
                    let want_name = lang_name(want);
                    let none_embedded = !cur_tr.iter().any(|t| t.kind == "sub" && t.lang == want_name);
                    let adds = plan_sub_adds(subs.as_array().map_or(&[], Vec::as_slice), &provider, want, none_embedded);
                    // sub-add blocks while mpv downloads the file (Popcorn's take seconds each): add in parallel; first track from the preferred provider uses "select" so it activates automatically over embedded / faster addons
                    thread::scope(|sc| for (u, name, flag) in &adds { let mpv = &mpv; let flag = if off { "auto" } else { *flag }; sc.spawn(move || mpv.cmd(&["sub-add", u, flag, name, want])); });
                    if force_eng && !mpv.freed() && mpv.get("sid").as_deref() == Some("no") {
                        let tr = tracks(&mpv);
                        let sub_tr: Vec<&Track> = tr.iter().filter(|t| t.kind == "sub").collect();
                        if let Some(t) = pick_preferred_sub(&sub_tr, &want_name, &provider, &sources) {
                            mpv.set("sid", &t.id.to_string());
                        }
                    }
                    // if the first preferred track failed to download but another from the same provider loaded, switch to it (unless the user already turned subs off)
                    if !off && !mpv.freed() && !provider.is_empty() && provider != "Embedded" && mpv.get("sid").as_deref() != Some("no") {
                        let tr = tracks(&mpv);
                        let sub_tr: Vec<&Track> = tr.iter().filter(|t| t.kind == "sub").collect();
                        let already = sub_tr.iter().any(|t| t.selected && t.lang == want_name && is_preferred_sub(t, &provider, &sources));
                        if !already {
                            if let Some(t) = sub_tr.iter().find(|t| t.lang == want_name && is_preferred_sub(t, &provider, &sources)) {
                                mpv.set("sid", &t.id.to_string());
                            }
                        }
                    }
                    return;
                }
                Err(e) => e,
            }
        }
        Ok(_) => String::new(),
        Err(e) => e,
    };
    *status.lock().unwrap() = res;
}

// the episode after `vid` in a series meta (specials excluded), if there is one and it has aired
fn next_ep(m: &Value, typ: &str, vid: &str, q: &'static str) -> Option<Next> {
    if typ != "series" { return None }
    let mut eps: Vec<&Value> = arr(&m["videos"]).iter().filter(|e| e["season"].as_i64().unwrap_or(0) > 0).collect();
    eps.sort_by_key(|e| (e["season"].as_i64().unwrap_or(0), e["episode"].as_i64().unwrap_or(0)));
    let n = *eps.get(eps.iter().position(|e| s(e, "id") == vid)? + 1)?;
    if unaired(arr(&m["videos"]), now_secs()).contains_key(s(n, "id")) { return None }
    Some(Next { m: m.clone(), typ: typ.into(), vid: s(n, "id").into(), label: format!("{} S{}E{}", s(m, "name"), n["season"], n["episode"]), q })
}

impl App {
    fn collection_job(&self, ctx: &egui::Context, typ: &str, genre: &str, provider: &str) -> Job {
        job(ctx, &self.st, "/api/trending", &[("type", typ), ("genre", genre), ("provider", provider), ("sort", &self.coll_sort), ("page", &self.coll_page.to_string()), ("remember", "1")], None)
    }
    fn browse_discover_job(&self, ctx: &egui::Context) -> Job {
        let gid = genre_id_for(&self.browse_genre, self.browse_type);
        let unfiltered = gid.is_empty() && self.browse_provider.is_empty();
        let sort = if !self.browse_sort.is_empty() { self.browse_sort.as_str() } else if unfiltered { "trending" } else { "popular" };
        job(ctx, &self.st, "/api/trending", &[("type", self.browse_type), ("genre", gid), ("provider", &self.browse_provider), ("sort", sort), ("page", &self.browse_page.to_string())], None)
    }
    fn browse_anime_job(&self, ctx: &egui::Context, addon: usize) -> Option<Job> {
        let Some(Ok(cats)) = peek(&self.catalogs) else { return None };
        let list: Vec<&Value> = arr(&cats).iter().filter(|c| c["addon"].as_u64() == Some(addon as u64)).collect();
        let c = list.iter().find(|c| s(c, "id") == self.browse_anime_cat).or_else(|| list.iter().find(|c| c["skip"] == true)).or(list.first())?;
        let skip = if self.browse_page <= 1 { 0 } else { self.browse_page as usize * self.browse_anime_step }.to_string();
        Some(job(ctx, &self.st, "/api/catalog", &[("addon", &c["addon"].to_string()), ("type", s(c, "type")), ("id", s(c, "id")), ("skip", &skip)], None))
    }
    // Anime view: the addon's catalogue to show (the chosen one, else the first that can page, else the first), and the job for the current page.
    fn anime_cat(&self, cats: &Value, addon: usize) -> Option<Value> {
        let list: Vec<&Value> = arr(cats).iter().filter(|c| c["addon"].as_u64() == Some(addon as u64)).collect();
        list.iter().find(|c| s(c, "id") == self.coll_sort).or_else(|| list.iter().find(|c| c["skip"] == true)).or(list.first()).map(|c| (*c).clone())
    }
    fn anime_job(&self, ctx: &egui::Context, addon: usize) -> Option<Job> {
        let Some(Ok(cats)) = peek(&self.catalogs) else { return None };
        let c = self.anime_cat(&cats, addon)?;
        // Kitsu numbers its pages by skip / page size and serves skip 0 and one page size (20) as the same first page, so page N starts at N * step, not (N - 1) * step.
        let skip = if self.coll_page <= 1 { 0 } else { self.coll_page as usize * self.coll_step }.to_string();
        Some(job(ctx, &self.st, "/api/catalog", &[("addon", &c["addon"].to_string()), ("type", s(&c, "type")), ("id", s(&c, "id")), ("skip", &skip)], None))
    }
    fn go(&mut self, ctx: &egui::Context, v: View) {
        let v = if self.prof_gate && !matches!(v, View::Profiles) { View::Profiles } else { v }; // nothing else until a profile is picked
        if matches!(v, View::Profiles) || (matches!(v, View::Settings) && self.settings_tab == 1) {
            self.profs = Some(job(ctx, &self.st, "/api/profiles", &[], None));
            self.age_overrides = Some(job(ctx, &self.st, "/api/age/overrides", &[], None));
        }
        if matches!(self.view, View::Settings) { self.trend_rows.clear(); self.browse_job = None; }
        self.library = Some(job(ctx, &self.st, "/api/library", &[], None));
        self.page = None; self.streams = None; self.season = None; self.quality = "";
        if matches!(v, View::Home | View::Discover | View::Live) && self.catalogs.is_none() { self.catalogs = Some(job(ctx, &self.st, "/api/catalogs", &[], None)) }
        match &v {
            View::Home => {}
            View::Discover => {
                if self.browse_mode == 0 && self.browse_type != "anime" && self.browse_job.is_none() {
                    self.browse_job = Some(self.browse_discover_job(ctx));
                }
            }
            View::Search(q) => self.page = Some(job(ctx, &self.st, "/api/search", &[("q", q)], None)),
            View::Collection(_, typ, genre, provider) => { self.coll_sort.clear(); self.coll_page = 1; self.coll_pages = 1; self.page = Some(self.collection_job(ctx, typ, genre, provider)) }
            View::Anime(addon) => { self.coll_sort.clear(); self.coll_page = 1; self.coll_step = 0; self.page = self.anime_job(ctx, *addon) }
            View::Detail(t, id, source) => {
                self.to_top = true;
                let source_text = source.map(|idx| idx.to_string());
                let mut query = vec![("type", t.as_str()), ("id", id.as_str())];
                if let Some(source_text) = &source_text { query.push(("sourceAddon", source_text.as_str())) }
                self.page = Some(job(ctx, &self.st, "/api/meta", &query, None));
            }
            View::Addons => { self.updates = None; self.catalogues = [None, None]; self.page = Some(job(ctx, &self.st, "/api/addons", &[], None)) }
            View::Settings => {
                self.tmdb_settings = Some(job(ctx, &self.st, "/api/settings/tmdb", &[], None));
                self.rd_settings = Some(job(ctx, &self.st, "/api/settings/realdebrid", &[], None));
                self.trakt_settings = Some(job(ctx, &self.st, "/api/settings/trakt", &[], None));
                self.sub_settings = Some(job(ctx, &self.st, "/api/settings/subtitles", &[], None));
                self.next_settings = Some(job(ctx, &self.st, "/api/settings/autonext", &[], None));
                self.p2p_settings = Some(job(ctx, &self.st, "/api/settings/p2p", &[], None));
                self.age_overrides = Some(job(ctx, &self.st, "/api/age/overrides", &[], None));
            }
            _ => {}
        }
        if matches!(v, View::Library | View::Detail(..)) { self.mylist = Some(job(ctx, &self.st, "/api/mylist", &[], None)) }
        self.view = v;
    }

    // install or remove an addon; the catalog list is rebuilt afterwards
    fn addons(&mut self, ctx: &egui::Context, body: Value) {
        self.catalogs = None; self.rows.clear(); self.more.clear(); self.feature_mix = None; self.featured = 0; self.hero = None;
        self.catalogues_stale = true; self.updates = None;
        self.page = Some(job(ctx, &self.st, "/api/addons", &[], Some(body)));
        self.view = View::Addons;
    }

    fn row(&mut self, ctx: &egui::Context, c: &Value, i: usize) -> Job {
        self.rows.entry(i).or_insert_with(|| job(ctx, &self.st, "/api/catalog", &[("addon", &c["addon"].to_string()), ("type", s(c, "type")), ("id", s(c, "id"))], None)).clone()
    }

    // the last answer of a Home row the server supplies; Null until there is one, and always without a server
    fn server_row(&mut self, path: &'static str) -> Value {
        let e = self.srv_rows.entry(path).or_default();
        if let Some(Ok(v)) = peek(&e.1) { *e = (v, None) }
        e.0.clone()
    }

    // One pane of the Settings window, chosen by the sidebar.
    fn settings_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(bold(SETTINGS_TABS[self.settings_tab].1).size(22.0));
        match self.settings_tab {
            0 => {
                let tmdb = peek(&self.tmdb_settings);
                let tmdb_on = matches!(&tmdb, Some(Ok(v)) if v["configured"] == true);
                let status = tmdb.as_ref().map(|r| match r { Ok(_) if tmdb_on => ("Key saved", true), Ok(_) => ("No key", false), Err(_) => ("Error", false) });
                let (save, clear) = key_group(ui, "Movie details", "TMDB", "Posters, cast, ratings, and age certifications", status, tmdb.is_some(), tmdb_on, &mut self.tmdb_key, "TMDB v3 API key");
                if save { let key = std::mem::take(&mut self.tmdb_key); self.tmdb_settings = Some(job(ctx, &self.st, "/api/settings/tmdb", &[], Some(json!({"key":key})))); }
                if clear { self.tmdb_key.clear(); self.tmdb_settings = Some(job(ctx, &self.st, "/api/settings/tmdb", &[], Some(json!({"key":""})))); }
                if let Some(Err(e)) = &tmdb { ui.colored_label(pl().warn, e); }
                ui.label(RichText::new("Stored privately on this device.").color(pl().weak).size(12.5));

                let rd = peek(&self.rd_settings);
                let rd_on = matches!(&rd, Some(Ok(v)) if v["configured"] == true);
                let status = rd.as_ref().map(|r| match r { Ok(_) if rd_on => ("Key saved", true), Ok(_) => ("No key", false), Err(_) => ("Error", false) });
                let (save, clear) = key_group(ui, "Streaming", "Real-Debrid", "Quick setup for Torrentio · other debrid addons (TorBox, AllDebrid, Premiumize, Comet, MediaFusion) work via Addons", status, rd.is_some(), rd_on, &mut self.rd_key, "Real-Debrid API key");
                if save { let key = std::mem::take(&mut self.rd_key); self.rd_settings = Some(job(ctx, &self.st, "/api/settings/realdebrid", &[], Some(json!({"key":key})))); }
                if clear { self.rd_key.clear(); self.rd_settings = Some(job(ctx, &self.st, "/api/settings/realdebrid", &[], Some(json!({"key":""})))); }
                if let Some(Err(e)) = &rd { ui.colored_label(pl().warn, e); }
                ui.hyperlink_to("Get your Real-Debrid key", "https://real-debrid.com/apitoken");

                let trakt = peek(&self.trakt_settings);
                if let Some(Ok(v)) = &trakt {
                    if let Some(code) = v["code"].as_str() { self.trakt_code = Some((code.into(), s(v, "url").into())) }
                    if v["signedIn"] == true { self.trakt_code = None }
                }
                let ready = trakt.is_some();
                let signed_in = matches!(&trakt, Some(Ok(v)) if v["signedIn"] == true);
                group(ui, "History", |ui| {
                    title_row(ui, true, "Trakt", "Finished titles are added to your history", |ui| { if ready { chip(ui, if signed_in { "Signed in" } else { "Signed out" }, signed_in) } else { ui.spinner(); } });
                    if signed_in {
                        let last = trakt.as_ref().and_then(|r| r.as_ref().ok()).and_then(|v| v["last"].as_str()).unwrap_or("Nothing synced yet").to_string();
                        title_row(ui, false, "Last sync", &last, |ui| {
                            if ui.add_enabled(ready, egui::Button::new(RichText::new("Sign out").color(pl().warn)).corner_radius(14.0)).clicked() {
                                self.trakt_settings = Some(job(ctx, &self.st, "/api/settings/trakt", &[], Some(json!({"signOut":true}))));
                            }
                        });
                    } else {
                        row(ui, false, |ui| {
                            ui.label("Create an app at trakt.tv/oauth/applications (Development type, redirect URI http://localhost) and paste its Client ID. A client secret is only needed if your app was issued one.");
                            ui.hyperlink_to("Open Trakt applications", "https://trakt.tv/oauth/applications");
                        });
                        row(ui, false, |ui| { ui.add(egui::TextEdit::singleline(&mut self.trakt_id).hint_text("Trakt client id").desired_width(ui.available_width())); });
                        row(ui, false, |ui| { ui.add(egui::TextEdit::singleline(&mut self.trakt_secret).password(true).hint_text("Trakt client secret (optional)").desired_width(ui.available_width())); });
                        row(ui, false, |ui| rtl(ui, |ui| {
                            if ui.add_enabled(ready && !self.trakt_id.trim().is_empty(), accent_btn("Sign in")).clicked() {
                                let body = json!({"clientId": self.trakt_id, "clientSecret": self.trakt_secret, "signIn": true});
                                self.trakt_settings = Some(job(ctx, &self.st, "/api/settings/trakt", &[], Some(body)));
                                self.trakt_secret.clear();
                            }
                        }));
                        if let Some((code, url)) = self.trakt_code.clone() {
                            row(ui, false, |ui| {
                                ui.label(RichText::new(code).size(28.0).strong());
                                ui.horizontal(|ui| { ui.label("Enter this code at"); ui.hyperlink_to(&url, &url); });
                            });
                            if ready && self.trakt_polled.elapsed() > Duration::from_secs(3) { // the backend finishes the sign-in itself; just look again
                                self.trakt_polled = std::time::Instant::now();
                                self.trakt_settings = Some(job(ctx, &self.st, "/api/settings/trakt", &[], None));
                            }
                            ctx.request_repaint_after(Duration::from_secs(3));
                        }
                    }
                });
                if let Some(Err(e)) = &trakt { ui.colored_label(pl().warn, e); }
            }
            1 => self.profiles_pane(ui, ctx),
            2 => {
            group(ui, "Episodes", |ui| {
                title_row(ui, true, "Play the next episode automatically", "Up next counts down 10 seconds at the end of an episode", |ui| {
                    if let Some(Ok(v)) = peek(&self.next_settings) {
                        let mut on = v["on"] == true;
                        if pill_toggle(ui, &mut on) { self.next_settings = Some(job(ctx, &self.st, "/api/settings/autonext", &[], Some(json!({ "on": on })))) }
                    } else if !matches!(peek(&self.next_settings), Some(Err(_))) { ui.spinner(); }
                });
            });
            group(ui, "Subtitles", |ui| {
                title_row(ui, true, "Preferred provider", "Its tracks are listed first in the player", |ui| {
                    if let Some(Ok(v)) = peek(&self.sub_settings) {
                        let cur = s(&v, "provider").to_string();
                        let mut pick = None;
                        egui::ComboBox::from_id_salt("sub_provider").selected_text(&cur).width(200.0).show_ui(ui, |ui| {
                            for o in v["options"].as_array().into_iter().flatten().filter_map(|o| o.as_str()) { if ui.selectable_label(o == cur, o).clicked() { pick = Some(o.to_string()) } }
                        });
                        if let Some(p) = pick { self.sub_settings = Some(job(ctx, &self.st, "/api/settings/subtitles", &[], Some(json!({"provider": p})))) }
                    } else if !matches!(peek(&self.sub_settings), Some(Err(_))) { ui.spinner(); }
                });
                title_row(ui, false, "Language", "Switched on when a video starts, on this PC", |ui| {
                    if let Some(Ok(v)) = peek(&self.sub_settings) {
                        let cur = s(&v, "lang");
                        let rows: Vec<(&str, &str)> = std::iter::once(("off", "Off")).chain(v["languages"].as_array().into_iter().flatten().map(|l| (s(l, "code"), s(l, "name")))).collect();
                        let mut pick = None;
                        egui::ComboBox::from_id_salt("sub_lang").selected_text(rows.iter().find(|(c, _)| *c == cur).map_or(cur, |(_, n)| n)).width(200.0).show_ui(ui, |ui| {
                            for (code, name) in &rows { if ui.selectable_label(*code == cur, *name).clicked() { pick = Some(code.to_string()) } }
                        });
                        if let Some(l) = pick { self.sub_settings = Some(job(ctx, &self.st, "/api/settings/subtitles", &[], Some(json!({"lang": l})))) }
                    } else if !matches!(peek(&self.sub_settings), Some(Err(_))) { ui.spinner(); }
                });
            });
            group(ui, "P2P Torrents", |ui| {
                title_row(ui, true, "Enable P2P torrent streaming", "Stream torrent-only addons natively without debrid (exposes your IP to peers unless using a VPN)", |ui| {
                    if let Some(Ok(v)) = peek(&self.p2p_settings) {
                        let mut on = v["on"] == true;
                        if pill_toggle(ui, &mut on) { self.p2p_settings = Some(job(ctx, &self.st, "/api/settings/p2p", &[], Some(json!({ "on": on })))) }
                    } else if !matches!(peek(&self.p2p_settings), Some(Err(_))) { ui.spinner(); }
                });
            });
            }
            3 => group(ui, "Theme", |ui| {
                title_row(ui, true, "Appearance", "Cinema (TV look), Boreal (light), or Harbor (classic)", |ui| {
                    let cur = THEME.load(std::sync::atomic::Ordering::Relaxed);
                    for (i, pal) in PALS.iter().enumerate().rev() { // right-to-left, so reversed to read Cinema, Boreal, Harbor
                        if pill(ui, pal.name, cur == i, 13.5) && cur != i {
                            THEME.store(i, std::sync::atomic::Ordering::Relaxed);
                            let _ = std::fs::write("theme.txt", pal.name);
                            apply(ctx);
                        }
                    }
                });
            }),
            _ => group(ui, "Credits", |ui| {
                row(ui, true, |ui| ui.horizontal(|ui| {
                    ui.vertical(|ui| { ui.label(bold("MewtFlick").size(14.5)); ui.label(RichText::new(concat!("Version ", env!("CARGO_PKG_VERSION"))).color(pl().weak).size(12.5)); });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { ui.add(egui::Image::new(egui::include_image!("../assets/tmdb.png")).maintain_aspect_ratio(true).max_width(100.0)); });
                }));
                row(ui, false, |ui| ui.horizontal_wrapped(|ui| {
                    let state = self.app_update.as_ref().and_then(|c| c.lock().unwrap().clone());
                    let busy = self.app_update.is_some() && state.is_none();
                    let dl_state = self.app_update_dl.as_ref().map(|c| c.lock().unwrap().clone());
                    let dl_busy = matches!(dl_state, Some(UpdateDl::Working(_)));
                    if matches!(dl_state, Some(UpdateDl::ReadyToExit)) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.add_enabled(!busy && !dl_busy, plain_btn(if busy { "Checking…" } else { "Check for updates" })).clicked() {
                        let cell = Arc::new(Mutex::new(None));
                        self.app_update = Some(cell.clone());
                        self.app_update_dl = None;
                        let ctx = ctx.clone();
                        thread::spawn(move || {
                            let res = ureq::get("https://api.github.com/repos/mewtcor/mewtflick/releases/latest")
                                .header("User-Agent", "MewtFlick")
                                .config().timeout_global(Some(Duration::from_secs(10))).build().call()
                                .map_err(|_| "Could not reach GitHub".to_string())
                                .and_then(|mut r| r.body_mut().read_to_string().map_err(|_| "Invalid response".to_string()))
                                .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|_| "Invalid response".to_string()))
                                .and_then(|v| parse_release_info(&v));
                            *cell.lock().unwrap() = Some(res);
                            ctx.request_repaint();
                        });
                    }
                    match state {
                        Some(Ok(rel)) => {
                            let cur = env!("CARGO_PKG_VERSION");
                            if !is_newer_version(&rel.tag, cur) {
                                ui.label(RichText::new(format!("Up to date (v{cur})")).color(pl().green).size(13.0));
                            } else {
                                ui.label(bold(format!("Update available: {}", rel.tag)).color(pl().accent).size(13.0));
                                if let Some(url) = rel.download_url.clone() {
                                    if !dl_busy && ui.add(accent_btn("Download & Update")).clicked() {
                                        let cell = Arc::new(Mutex::new(UpdateDl::Working(format!("Downloading {}…", rel.asset_name))));
                                        self.app_update_dl = Some(cell.clone());
                                        let ctx2 = ctx.clone();
                                        let asset_name = rel.asset_name.clone();
                                        thread::spawn(move || download_and_apply_update(url, asset_name, cell, ctx2));
                                    }
                                }
                                ui.hyperlink_to("Release notes", &rel.html_url);
                            }
                        }
                        Some(Err(e)) => { ui.label(RichText::new(e).color(pl().warn).size(13.0)); }
                        None => {}
                    }
                    match dl_state {
                        Some(UpdateDl::Working(msg)) => { ui.spinner(); ui.label(RichText::new(msg).color(pl().weak).size(13.0)); }
                        Some(UpdateDl::ReadyToExit) => { ui.label(RichText::new("Restarting MewtFlick…").color(pl().green).size(13.0)); }
                        Some(UpdateDl::Error(e)) => { ui.label(RichText::new(e).color(pl().warn).size(13.0)); }
                        None => {}
                    }
                }));
                row(ui, false, |ui| { ui.label(RichText::new("This product uses the TMDB API but is not endorsed or certified by TMDB.").color(pl().weak).size(12.5)); });
                row(ui, false, |ui| {
                    ui.hyperlink_to("TMDB", "https://www.themoviedb.org/");
                    ui.hyperlink_to("Logo by Travis Bell, CC BY-SA 4.0 (Wikimedia Commons)", "https://commons.wikimedia.org/wiki/File:Tmdb.new.logo.svg");
                    ui.hyperlink_to("Logo license", "https://creativecommons.org/licenses/by-sa/4.0/");
                });
            }),
        }
    }
    // Portrait posters keep their proportions in both catalogue and resume rows.
    fn card(ui: &mut egui::Ui, act: &mut Act, m: &Value, progress: Option<f32>, removable: bool, watched: bool) -> egui::Rect { // the poster's rect
        let size = if progress.is_some() && !is_harbor() { WIDE } else { POSTER };
        ui.vertical(|ui| {
            ui.set_width(size.x);
            let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
            let mut cut = false; // the name did not fit on the card
            // only posters on screen are fetched and decoded; a scrolled-off row costs nothing, which keeps memory flat
            if ui.is_rect_visible(rect) {
                let p = ui.painter();
                p.rect_filled(rect, 12.0, pl().panel);
                let poster = s(m, "poster");
                let name = |size: f32, wrap: f32| p.layout(s(m, "name").to_string(), FontId::new(size, FontFamily::Name("bold".into())), pl().text, wrap);
                if s(m, "type") == "tv" && !poster.starts_with("http") { // live items have no art: draw the title and the sport and time on the card
                    let wrap = size.x - 28.0;
                    p.galley(rect.min + vec2(14.0, 18.0), name(22.0, wrap), pl().text);
                    let info = p.layout(s(m, "description").to_string(), FontId::proportional(13.0), pl().accent, wrap);
                    p.galley(rect.left_bottom() + vec2(14.0, -18.0 - info.size().y), info, pl().accent);
                } else {
                    let g = name(15.0, size.x - 28.0); // under the art: what shows while it loads, or when there is none
                    p.galley(rect.center() - g.size() / 2.0, g, pl().text);
                    if progress.is_none() || !Self::cover(ui, &imdb_art(m, "background"), rect, 12.0, 0.3) { Self::cover(ui, poster, rect, 12.0, 0.5); }
                }
                if progress.is_some() || resp.hovered() { // the name over a dark foot, always on the wide cards and under the pointer on posters
                    let (r12, dark) = (egui::Rect::from_min_max(rect.left_bottom() - vec2(0.0, 12.0), rect.right_bottom()), Color32::from_black_alpha(215));
                    fade(p, egui::Rect::from_min_max(rect.left_bottom() - vec2(0.0, 88.0), r12.right_top()), false, &[(0.0, Color32::TRANSPARENT), (1.0, dark)]);
                    p.rect_filled(r12, egui::CornerRadius { nw: 0, ne: 0, sw: 12, se: 12 }, dark);
                    let mut g = egui::text::LayoutJob::simple_singleline(s(m, "name").to_string(), FontId::new(14.5, FontFamily::Name("bold".into())), Color32::WHITE);
                    g.wrap = egui::text::TextWrapping::truncate_at_width(size.x - 28.0);
                    let g = p.layout_job(g);
                    cut = g.elided;
                    p.galley(rect.left_bottom() + vec2(14.0, if progress.is_some() { -26.0 } else { -12.0 } - g.size().y), g, Color32::WHITE);
                } else {
                    let rating = s(m, "imdbRating");
                    let year = p.layout_no_wrap(s(m, "releaseInfo").to_string(), FontId::new(12.0, FontFamily::Name("bold".into())), Color32::WHITE);
                    let mut star = egui::text::LayoutJob::default();
                    if !rating.is_empty() { // the star is a Segoe MDL2 glyph: the text fonts have none
                        for (text, font, gap) in [("\u{E735}", FontId::new(10.0, FontFamily::Name("icons".into())), 0.0), (rating, FontId::new(12.0, FontFamily::Name("bold".into())), 4.0)] { star.append(text, gap, egui::TextFormat { valign: egui::Align::Center, ..egui::TextFormat::simple(font, pl().star) }); }
                    }
                    let star = p.layout_job(star);
                    let gap = if year.size().x > 0.0 && star.size().x > 0.0 { 9.0 } else { 0.0 };
                    let w = year.size().x + gap + star.size().x;
                    if w > 0.0 { // year and rating in a pill at the foot
                        let r = egui::Rect::from_center_size(rect.center_bottom() - vec2(0.0, 20.0), vec2(w + 20.0, 22.0));
                        p.rect_filled(r, 11.0, Color32::from_black_alpha(176));
                        let (x, y) = (r.left() + 10.0, r.center().y);
                        let at = x + year.size().x + gap;
                        p.galley(egui::pos2(x, y - year.size().y / 2.0), year, Color32::WHITE);
                        p.galley(egui::pos2(at, y - star.size().y / 2.0), star, Color32::WHITE);
                    }
                }
                if let Some(pr) = progress {
                    let track = egui::Rect::from_min_size(rect.left_bottom() + vec2(14.0, -16.0), vec2(rect.width() - 28.0, 4.0));
                    p.rect_filled(track, 2.0, Color32::from_white_alpha(64));
                    p.rect_filled(egui::Rect::from_min_size(track.min, vec2(track.width() * pr.clamp(0.02, 1.0), 4.0)), 2.0, pl().mark);
                }
                if watched { let c0 = rect.right_top() + vec2(-16.0, 16.0); p.circle_filled(c0, 11.0, pl().green); p.line(vec![c0 + vec2(-5.0, 0.5), c0 + vec2(-1.5, 4.0), c0 + vec2(5.0, -3.5)], Stroke::new(2.0, Color32::BLACK)); } // already watched
                if m["_locked"] == true {
                    let cert = s(m, "_ageCert");
                    let txt = if cert.is_empty() { "LOCKED".to_string() } else { format!("LOCKED · {cert}") };
                    let g = p.layout_no_wrap(txt, FontId::new(11.0, FontFamily::Name("bold".into())), c(0xffd39b));
                    let r = egui::Rect::from_min_size(rect.min + vec2(8.0, 8.0), g.size() + vec2(12.0, 6.0));
                    p.rect_filled(r, 6.0, Color32::from_rgba_unmultiplied(16, 20, 30, 230));
                    p.rect_stroke(r, 6.0, Stroke::new(1.0, Color32::from_white_alpha(60)), StrokeKind::Inside);
                    p.galley(r.min + vec2(6.0, 3.0), g, c(0xffd39b));
                }
                if resp.hovered() { p.rect_stroke(rect, 12.0, Stroke::new(2.0, pl().accent.gamma_multiply(0.85)), StrokeKind::Inside); }
            }
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, s(m, "name")));
            let resp = if cut { resp.on_hover_text(s(m, "name")) } else { resp };
            if resp.clicked() {
                if is_boreal() { act.inspect = Some(m.clone()) }
                else { act.go = Some(View::Detail(s(m, "type").into(), s(m, "id").into(), m["sourceAddon"].as_u64())) }
            }
            if removable { resp.context_menu(|ui| if ui.button("Remove from library").clicked() { act.remove = Some(s(m, "id").into()); ui.close() }); }
            rect
        }).inner
    }
    // a live game: sport tag, the two teams, and the kick-off time, on a card that stretches to fill its row
    fn game_card(ui: &mut egui::Ui, act: &mut Act, m: &Value, w: f32, now: i64) {
        let (sport, when) = sport_of(m);
        let (phase, ago) = game_phase(m, now);
        let red = c(0xff3b4e);
        let col = match phase { 0 => red, 3 => pl().weak.gamma_multiply(0.5), _ => sport_color(sport) };
        let (txt, sub) = if phase == 3 { (pl().weak.gamma_multiply(0.6), pl().weak.gamma_multiply(0.45)) } else { (pl().text, pl().weak) };
        let when = if when.is_empty() { "Live channel" } else { when };
        let status = match phase { 0 => Some((format!("Started {} ago", span(ago)), red)), 1 => Some((format!("Starts in {}", span(-ago)), c(0xf5c542))), 3 => Some(("Finished".to_string(), sub)), _ => None };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 144.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let p = ui.painter().with_clip_rect(rect);
            p.rect_filled(rect, 14.0, if resp.hovered() { pl().raise } else { pl().panel });
            p.rect_filled(egui::Rect::from_min_size(rect.min + vec2(0.0, 20.0), vec2(4.0, rect.height() - 40.0)), 2.0, col);
            let name = s(m, "name");
            let (a, b) = name.split_once(" vs. ").or_else(|| name.split_once(" at ")).unwrap_or((name, ""));
            let x = rect.left() + 20.0;
            let put = |t: &str, y: f32, font: FontId, c: Color32| { let g = p.layout_no_wrap(t.to_string(), font, c); p.galley(egui::pos2(x, rect.top() + y), g, c); };
            put(&sport_label(sport).to_uppercase(), 14.0, FontId::new(11.5, FontFamily::Name("bold".into())), col);
            put(a, 34.0, FontId::new(17.0, FontFamily::Name("bold".into())), txt);
            put(b, 58.0, FontId::new(17.0, FontFamily::Name("bold".into())), sub);
            put(when, 94.0, FontId::proportional(12.5), sub);
            if let Some((t, sc)) = status { put(&t, 114.0, FontId::new(12.5, FontFamily::Name("bold".into())), sc); }
            let tag = match phase { 0 => Some(("LIVE".to_string(), red)), 1 => Some((format!("IN {}", span(-ago).to_uppercase()), c(0xf5c542))), _ => None };
            if let Some((t, tc)) = tag {
                let g = p.layout_no_wrap(t, FontId::new(11.5, FontFamily::Name("bold".into())), if phase == 0 { Color32::WHITE } else { tc });
                let r = egui::Rect::from_min_size(egui::pos2(rect.right() - g.size().x - 26.0, rect.top() + 11.0), g.size() + vec2(12.0, 4.0));
                p.rect_filled(r, 4.0, if phase == 0 { red } else { tc.gamma_multiply(0.18) });
                p.galley(r.min + vec2(6.0, 2.0), g, Color32::WHITE);
            }
            if resp.hovered() { p.rect_stroke(rect, 14.0, Stroke::new(1.5, col), StrokeKind::Inside); }
        }
        if resp.clicked() { act.go = Some(View::Detail(s(m, "type").into(), s(m, "id").into(), m["sourceAddon"].as_u64())) }
    }
    fn cards(ui: &mut egui::Ui, act: &mut Act, metas: &[Value], lib: &Value, cont: bool) { Self::cards_n(ui, act, metas, lib, cont, 60) }
    // a row of ten with big rank numbers over the posters' upper left corners
    fn top_ten(ui: &mut egui::Ui, act: &mut Act, metas: &[Value], lib: &Value) {
        for (i, m) in metas.iter().take(10).enumerate() {
            let rect = Self::card_of(ui, act, m, lib, false);
            if !ui.is_rect_visible(rect) { continue }
            let (at, font) = (rect.min + vec2(9.0, if m["_locked"] == true { 22.0 } else { -6.0 }), FontId::new(64.0, FontFamily::Name("bold".into())));
            for o in [vec2(-2.0, 0.0), vec2(2.0, 0.0), vec2(0.0, -2.0), vec2(0.0, 2.0)] { ui.painter().text(at + o, egui::Align2::LEFT_TOP, i + 1, font.clone(), Color32::from_black_alpha(200)); }
            ui.painter().text(at, egui::Align2::LEFT_TOP, i + 1, font, Color32::WHITE);
        }
    }
    // poster cards in rows that fit the width: horizontal_wrapped only wraps single widgets, so whole cards ran off the right edge
    fn grid(ui: &mut egui::Ui, act: &mut Act, metas: &[&Value], lib: &Value, cont: bool) {
        let gap = ui.spacing().item_spacing.x;
        let cols = (((ui.available_width() + gap) / (if cont { WIDE.x } else { POSTER.x } + gap)).floor() as usize).max(1);
        for row in metas.chunks(cols) { ui.horizontal(|ui| Self::cards_n(ui, act, row.iter().copied(), lib, cont, usize::MAX)); }
    }
    fn cards_n<'a>(ui: &mut egui::Ui, act: &mut Act, metas: impl IntoIterator<Item = &'a Value>, lib: &Value, cont: bool, limit: usize) {
        for m in metas.into_iter().take(limit) { Self::card_of(ui, act, m, lib, cont); } // rows are capped: nobody scrolls through 100 posters
    }
    fn card_of(ui: &mut egui::Ui, act: &mut Act, m: &Value, lib: &Value, cont: bool) -> egui::Rect {
        let p = cont.then(|| {
            let pr = &m["progress"][s(m, "lastVideo")];
            (pr["time"].as_f64().unwrap_or(0.0) / pr["duration"].as_f64().unwrap_or(1.0).max(1.0)) as f32
        });
        let removable = cont || lib.as_array().is_some_and(|l| l.iter().any(|i| i["id"] == m["id"]));
        let watched = lib.as_array().is_some_and(|l| l.iter().any(|i| i["id"] == m["id"] && i["progress"][s(i, "lastVideo")]["watched"] == true));
        Self::card(ui, act, m, p, removable, watched)
    }

    fn cover(ui: &egui::Ui, art: &str, rect: egui::Rect, radius: f32, focus_y: f32) -> bool { // false: nothing to show (yet)
        if !art.starts_with("http") || !ui.is_rect_visible(rect) { return false }
        let img = egui::Image::new(art).corner_radius(radius);
        if let Some(size) = img.load_for_size(ui.ctx(), rect.size()).ok().and_then(|t| t.size()) {
            img.uv(cover_uv_at(size, rect.size(), focus_y)).paint_at(ui, rect);
            return true;
        }
        false
    }

    // Home's first screen: the title's logo, facts, overview and buttons at the lower left, over the page's backdrop
    fn hero(ui: &mut egui::Ui, act: &mut Act, metas: &[Value], selected: &mut usize, best: Option<&Value>, h: f32) {
        let m = &metas[*selected];
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let text_w = (w * 0.5).clamp(240.0, 600.0);
        let body = egui::Rect::from_min_max(rect.min + vec2(0.0, 12.0), egui::pos2(rect.left() + text_w, rect.bottom() - 26.0));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::bottom_up(egui::Align::Min))); // built from the buttons up
        inner.allocate_ui_with_layout(vec2(text_w, 42.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let detail = View::Detail(s(m, "type").into(), s(m, "id").into(), m["sourceAddon"].as_u64());
            if play_btn(ui, "PLAY", true).clicked() {
                if let Some(b) = best { act.play = Some((b.clone(), m.clone())) } else { act.go = Some(detail.clone()) }
            }
            if glass_btn(ui, "Details", true).clicked() { act.go = Some(detail) }
        });
        inner.add_space(14.0);
        let full = s(m, "description");
        let desc = if full.chars().count() <= 170 { full.to_string() } else {
            let cut: String = full.chars().take(170).collect();
            format!("{}\u{2026}", cut.rsplit_once(' ').map_or(cut.as_str(), |x| x.0).trim_end_matches([',', '.', ';', ':']))
        };
        if !desc.is_empty() { inner.add(egui::Label::new(RichText::new(desc).color(glass(0.85)).size(15.0)).wrap()); }
        let info = [s(m, "releaseInfo"), s(m, "runtime"), &rating_text(m)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("   \u{b7}   ");
        inner.add_space(4.0);
        inner.label(bold(info).color(glass(0.82)).size(13.5));
        inner.add_space(10.0);
        title_art(&mut inner, m, vec2(text_w.min(340.0), (h - 190.0).clamp(54.0, 120.0)), if w < 720.0 { 30.0 } else { 44.0 });

        let n = metas.len();
        if n > 1 && w >= 560.0 { // slide bars, the current one long, between two chevrons
            let p = ui.painter().clone();
            let (y, bars) = (rect.bottom() - 47.0, n as f32 * 18.0 + 22.0);
            let left = rect.right() - bars - 46.0;
            for (x, dir, step, tip) in [(left - 24.0, -1.0, n - 1, "Previous feature"), (left + bars + 20.0, 1.0, 1, "Next feature")] {
                let at = egui::pos2(x, y);
                let resp = ui.interact(egui::Rect::from_center_size(at, vec2(36.0, 36.0)), ui.scope_id().with(("feature-step", step)), Sense::click());
                p.circle(at, 16.0, if resp.hovered() { pl().text } else { pl().panel.gamma_multiply(0.75) }, Stroke::new(1.0, glass(0.17)));
                let tip_pt = at + vec2(3.0 * dir, 0.0);
                p.add(egui::Shape::line(vec![tip_pt + vec2(-6.0 * dir, -6.0), tip_pt, tip_pt + vec2(-6.0 * dir, 6.0)], Stroke::new(2.0, if resp.hovered() { pl().bg } else { pl().text })));
                if resp.on_hover_text(tip).clicked() { *selected = (*selected + step) % n }
            }
            let (now, mut x) = (*selected, left);
            for i in 0..n {
                let bar = egui::Rect::from_min_size(egui::pos2(x, y - 2.0), vec2(if i == now { 34.0 } else { 12.0 }, 4.0));
                let resp = ui.interact(bar.expand2(vec2(3.0, 10.0)), ui.scope_id().with(("feature-page", i)), Sense::click());
                p.rect_filled(bar, 2.0, if i == now { pl().text } else { glass(0.32) });
                if resp.on_hover_text(format!("Feature {}", i + 1)).clicked() { *selected = i }
                x = bar.right() + 6.0;
            }
        }
    }

    // Boreal's asymmetric split editorial hero card: crisp white card, left info + Seafoam Emerald CTA, right framed 16:9 art
    fn hero_boreal(ui: &mut egui::Ui, act: &mut Act, metas: &[Value], selected: &mut usize, best: Option<&Value>, backdrop: &str) {
        let m = &metas[*selected];
        let art = if backdrop.starts_with("http") { backdrop } else { s(m, "poster") };
        egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(22.0).inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            let w = ui.available_width();
            let left_w = (w * 0.48).clamp(240.0, 520.0);
            let right_w = (w - left_w - 20.0).max(200.0);
            let h = (right_w * 0.56).clamp(190.0, 290.0);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(vec2(left_w, h), egui::Layout::top_down(egui::Align::Min), |ui| {
                    egui::Frame::new().fill(c(0xe3f0ff)).corner_radius(999.0).inner_margin(egui::Margin::symmetric(10, 3)).show(ui, |ui| {
                        ui.label(bold("FEATURED").color(c(0x12469c)).size(11.0));
                    });
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(bold(s(m, "name")).color(pl().text).size(28.0)).wrap());
                    let info = [s(m, "releaseInfo"), s(m, "runtime"), &rating_text(m)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("  ·  ");
                    if !info.is_empty() { ui.label(RichText::new(info).color(pl().weak).size(13.0)); }
                    let full = s(m, "description");
                    let desc = if full.chars().count() <= 145 { full.to_string() } else {
                        let cut: String = full.chars().take(145).collect();
                        format!("{}\u{2026}", cut.rsplit_once(' ').map_or(cut.as_str(), |x| x.0).trim_end_matches([',', '.', ';', ':']))
                    };
                    if !desc.is_empty() { ui.add_space(4.0); ui.add(egui::Label::new(RichText::new(desc).color(pl().weak).size(13.5)).wrap()); }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let detail = View::Detail(s(m, "type").into(), s(m, "id").into(), m["sourceAddon"].as_u64());
                        let play_b = egui::Button::new(bold("▶  Play now").color(pl().on_accent).size(13.5)).fill(pl().accent).corner_radius(999.0).min_size(vec2(116.0, 36.0));
                        if ui.add(play_b).clicked() {
                            if let Some(b) = best { act.play = Some((b.clone(), m.clone())) } else { act.go = Some(detail.clone()) }
                        }
                        let det_b = egui::Button::new(RichText::new("Details").color(pl().text).size(13.5)).fill(pl().raise).stroke(Stroke::new(1.0, pl().line)).corner_radius(999.0).min_size(vec2(86.0, 36.0));
                        if ui.add(det_b).clicked() { act.go = Some(detail) }
                    });
                });
                ui.add_space(16.0);
                let (rect, _) = ui.allocate_exact_size(vec2(right_w, h), Sense::hover());
                let p = ui.painter();
                p.rect_filled(rect, 16.0, pl().raise);
                if art.starts_with("http") { Self::cover(ui, art, rect, 16.0, 0.3); }
                p.rect_stroke(rect, 16.0, Stroke::new(1.0, pl().line), StrokeKind::Inside);
                let n = metas.len();
                if n > 1 {
                    let bars_w = n as f32 * 16.0 + 18.0;
                    let mut x = rect.right() - bars_w - 12.0;
                    let y = rect.bottom() - 14.0;
                    for i in 0..n {
                        let bar = egui::Rect::from_min_size(egui::pos2(x, y - 2.5), vec2(if i == *selected { 26.0 } else { 10.0 }, 5.0));
                        let resp = ui.interact(bar.expand2(vec2(3.0, 8.0)), ui.scope_id().with(("b-hero-dot", i)), Sense::click());
                        p.rect_filled(bar, 2.5, if i == *selected { Color32::WHITE } else { Color32::from_white_alpha(120) });
                        if resp.clicked() { *selected = i }
                        x = bar.right() + 5.0;
                    }
                }
            });
        });
    }

    // Harbor's classic contained hero card: 14px rounded teal-bordered banner, left-to-right scrim, amber Play button
    fn hero_harbor(ui: &mut egui::Ui, act: &mut Act, metas: &[Value], selected: &mut usize, best: Option<&Value>, backdrop: &str) {
        let m = &metas[*selected];
        let w = ui.available_width();
        let h = (w * 0.34).clamp(240.0, 390.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let p = ui.painter().clone();
        let radius = 14.0;
        p.rect_filled(rect, radius, pl().panel);
        let art = if backdrop.starts_with("http") { backdrop } else { s(m, "poster") };
        if art.starts_with("http") { Self::cover(ui, art, rect, radius, 0.3); }
        let (dark, clear) = (pl().bg.gamma_multiply(0.96), Color32::TRANSPARENT);
        let mut mesh = egui::Mesh::default();
        let mid = rect.left() + rect.width() * 0.65;
        for (x, col) in [(rect.left(), dark), (mid, clear)] {
            mesh.colored_vertex(egui::pos2(x, rect.top()), col);
            mesh.colored_vertex(egui::pos2(x, rect.bottom()), col);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 3, 2);
        p.add(egui::Shape::mesh(mesh));
        p.rect_stroke(rect, radius, Stroke::new(1.0, pl().line), StrokeKind::Inside);

        let text_w = (w * 0.54).clamp(240.0, 620.0);
        let body = egui::Rect::from_min_size(rect.min + vec2(32.0, 0.0), vec2(text_w, h));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
        inner.add_space(((h - 175.0) / 2.0).max(16.0));
        inner.add(egui::Label::new(bold(s(m, "name")).color(pl().text).size(if w < 720.0 { 28.0 } else { 40.0 })).wrap());
        let info = [s(m, "releaseInfo"), s(m, "runtime"), &rating_text(m)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("   \u{b7}   ");
        if !info.is_empty() { inner.add_space(2.0); inner.label(RichText::new(info).color(pl().text).size(13.0)); }
        let full = s(m, "description");
        let desc = if full.chars().count() <= 150 { full.to_string() } else {
            let cut: String = full.chars().take(150).collect();
            format!("{}\u{2026}", cut.rsplit_once(' ').map_or(cut.as_str(), |x| x.0).trim_end_matches([',', '.', ';', ':']))
        };
        if !desc.is_empty() { inner.add_space(6.0); inner.add(egui::Label::new(RichText::new(desc).color(pl().text).size(14.5)).wrap()); }
        inner.add_space(12.0);
        inner.horizontal(|ui| {
            let detail = View::Detail(s(m, "type").into(), s(m, "id").into(), m["sourceAddon"].as_u64());
            let pb = egui::Button::new(bold("▶  Play").color(pl().on_accent).size(14.5)).fill(pl().accent).corner_radius(10.0).min_size(vec2(106.0, 38.0));
            if ui.add(pb).clicked() {
                if let Some(b) = best { act.play = Some((b.clone(), m.clone())) } else { act.go = Some(detail.clone()) }
            }
            let db = egui::Button::new(RichText::new("Details").color(pl().text).size(14.5)).fill(pl().raise).stroke(Stroke::new(1.0, pl().line)).corner_radius(10.0).min_size(vec2(92.0, 38.0));
            if ui.add(db).clicked() { act.go = Some(detail) }
        });
        let n = metas.len();
        if n > 1 {
            let mut x = rect.right() - (n as f32 * 14.0 + 26.0);
            let y = rect.bottom() - 18.0;
            for i in 0..n {
                let bar = egui::Rect::from_min_size(egui::pos2(x, y - 2.5), vec2(if i == *selected { 24.0 } else { 8.0 }, 5.0));
                let resp = ui.interact(bar.expand2(vec2(3.0, 8.0)), ui.scope_id().with(("h-hero-dot", i)), Sense::click());
                p.rect_filled(bar, 2.5, if i == *selected { pl().accent } else { Color32::from_white_alpha(95) });
                if resp.clicked() { *selected = i }
                x = bar.right() + 5.0;
            }
        }
    }
    fn msg<T>(ui: &mut egui::Ui, r: &Option<Result<Value, String>>, f: impl FnOnce(&mut egui::Ui, &Value) -> T) {
        match r { None => { ui.spinner(); } Some(Err(e)) => { ui.colored_label(Color32::LIGHT_RED, e); } Some(Ok(v)) => { f(ui, v); } }
    }
    // The streaming services enabled in installed catalogue addons (e.g. Streaming Catalogs), in a borderless row at the foot of the hero.
    fn provider_tiles(ui: &mut egui::Ui, act: &mut Act, cats: &[Value]) {
        let providers = available_providers(cats);
        if providers.is_empty() { return }
        hscroll("services").show(ui, |ui| {
            ui.horizontal(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let w = ((ui.available_width() + gap) / providers.len() as f32 - gap).clamp(94.0, 140.0);
                for (name, id, col, _, typ) in providers {
                    let (r, resp) = ui.allocate_exact_size(vec2(w, 78.0), Sense::click());
                    let hot = resp.hovered();
                    if hot {
                        ui.painter().rect(r, 14.0, glass(0.09), Stroke::new(1.0, glass(0.16)), StrokeKind::Inside);
                    }
                    let ic = egui::Rect::from_center_size(r.center() - vec2(0.0, 11.0), vec2(40.0, 40.0));
                    if let Some(src) = provider_logo(id) {
                        egui::Image::new(src).corner_radius(10.0).fit_to_exact_size(ic.size()).paint_at(ui, ic);
                    } else {
                        ui.painter().rect_filled(ic, 10.0, c(col));
                        ui.painter().text(ic.center(), egui::Align2::CENTER_CENTER, &name[..1], FontId::new(20.0, FontFamily::Name("bold".into())), Color32::WHITE);
                    }
                    ui.painter().text(r.center_bottom() - vec2(0.0, 14.0), egui::Align2::CENTER_CENTER, name, FontId::new(12.0, FontFamily::Name("bold".into())), if hot { pl().text } else { glass(0.76) });
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Browse what is on this service. Playback uses your installed stream addons.").clicked() {
                        act.go = Some(View::Collection(format!("On {name}"), typ.into(), String::new(), id.into()));
                    }
                }
            });
            ui.add_space(4.0);
        });
    }

    fn heading(ui: &mut egui::Ui, t: &str, see_all: Option<&mut Act>, idx: usize) {
        ui.horizontal(|ui| {
            ui.label(bold(t).size(22.0));
            if let Some(act) = see_all {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Label::new(RichText::new("Browse all →").size(14.0).color(pl().weak)).sense(Sense::click())).clicked() { act.discover = Some(idx) }
                });
            }
        });
    }

    // Cinema top bar: subtle wordmark top-left, centered floating search bar, profile avatar top-right
    fn nav(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, act: &mut Act, install: &mut Option<String>) {
        let (h, full) = (44.0, ui.available_width());
        let (bar, _) = ui.allocate_exact_size(vec2(full, h), Sense::hover());
        // Top-left wordmark (click returns Home)
        let brand_r = egui::Rect::from_min_size(bar.min, vec2(140.0, h));
        let bresp = ui.interact(brand_r, ui.scope_id().with("cbrand"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        draw_mewt_wordmark(ui.painter(), egui::pos2(brand_r.left() + 2.0, brand_r.center().y), 19.0, "ewtFlick", pl().text);
        if bresp.clicked() { act.go = Some(View::Home) }

        // Top-center floating search squircle (borderless at rest, seamless hairline on hover/focus)
        let find_w = (full * 0.34).clamp(180.0, 340.0);
        let search_box = egui::Rect::from_center_size(egui::pos2(bar.center().x, bar.center().y), vec2(find_w, h - 2.0));
        let find = egui::Rect::from_min_size(egui::pos2(search_box.left() + 34.0, search_box.center().y - 12.0), vec2(search_box.width() - 46.0, 24.0));
        let search_hot = ui.rect_contains_pointer(search_box);
        let search_bg_idx = ui.painter().add(egui::Shape::Noop);
        ui.painter().text(egui::pos2(search_box.left() + 18.0, search_box.center().y), egui::Align2::CENTER_CENTER, "\u{E721}", FontId::new(13.5, FontFamily::Name("icons".into())), glass(0.72));
        let r = ui.put(find, egui::TextEdit::singleline(&mut self.query).frame(egui::Frame::NONE).hint_text("Search movies and series…").desired_width(find.width()).align(egui::Align2::LEFT_CENTER).min_size(find.size()).font(FontId::proportional(14.0)));
        let search_active = search_hot || r.has_focus();
        ui.painter().set(search_bg_idx, egui::Shape::Rect(egui::epaint::RectShape::new(
            search_box,
            14.0,
            if search_active { glass(0.10) } else { glass(0.06) },
            if search_active { Stroke::new(1.0, glass(0.20)) } else { Stroke::NONE },
            StrokeKind::Inside,
        )));
        if self.focus_search { r.request_focus(); self.focus_search = false; }
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let q = self.query.trim().to_string();
            if q.starts_with("http") || q.starts_with("stremio://") { *install = Some(q) } else if !q.is_empty() { act.go = Some(View::Search(q)) }
            self.query.clear();
        }
        if r.gained_focus() || r.clicked() { self.recent = Some(job(ctx, &self.st, "/api/recent", &[], None)); self.recent_open = Some(r.rect) }

        // Top-right profile avatar button (borderless at rest, seamless ring on hover)
        let av_r = egui::Rect::from_center_size(egui::pos2(bar.right() - 20.0, bar.center().y), vec2(40.0, 40.0));
        let aresp = ui.interact(av_r, ui.scope_id().with("me"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Profile and settings");
        avatar_round(ui, av_r.center(), 16.0, &self.me());
        if aresp.hovered() || self.me_open.is_some() || matches!(self.view, View::Settings) { ui.painter().circle_stroke(av_r.center(), 19.0, Stroke::new(1.5, glass(0.45))); }
        if aresp.clicked() { self.me_open = if self.me_open.is_some() { None } else { Some(av_r) } }
    }

    // Cinema tight icon bottom dock: compact icons, only the active tab expands to show its label
    fn cinema_dock(&mut self, ctx: &egui::Context, act: &mut Act) {
        if self.prof_gate { return }
        let update = matches!(peek(&self.updates), Some(Ok(v)) if !arr(&v).is_empty());
        let tabs = [
            ("\u{E80F}", "Home", View::Home),
            ("\u{E80A}", "Browse", View::Discover),
            ("\u{E7F4}", "Live", View::Live),
            ("\u{E8F1}", "Library", View::Library),
            ("\u{EA86}", "Addons", View::Addons),
            ("\u{E713}", "Settings", View::Settings),
        ];
        egui::Area::new(egui::Id::unique("cinema_dock")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -14.0)).show(ctx, |ui| {
            let (h, icon_w, active_w, gap, pad) = (44.0, 38.0, 98.0, 4.0, 6.0);
            let widths: Vec<f32> = tabs.iter().map(|(_, _, v)| if std::mem::discriminant(&self.view) == std::mem::discriminant(v) { active_w } else { icon_w }).collect();
            let total_w = pad * 2.0 + widths.iter().sum::<f32>() + gap * (tabs.len() as f32 - 1.0);
            let (dock, _) = ui.allocate_exact_size(vec2(total_w, h), Sense::hover());
            ui.painter().add(egui::Shadow { offset: [0, 10], blur: 26, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(dock, 15.0));
            ui.painter().rect_filled(dock, 15.0, pl().panel.gamma_multiply(0.88));
            let mut x = dock.left() + pad;
            for (i, (icon, label, v)) in tabs.into_iter().enumerate() {
                let w = widths[i];
                let r = egui::Rect::from_min_size(egui::pos2(x, dock.top() + 5.0), vec2(w, h - 10.0));
                let on = std::mem::discriminant(&self.view) == std::mem::discriminant(&v);
                let resp = ui.interact(r, ui.scope_id().with(("dock_tab", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(label);
                let pressed = resp.is_pointer_button_down_on();
                let fg = if pressed { pl().bg } else if on || resp.hovered() { pl().text } else { glass(0.68) };
                if pressed {
                    ui.painter().rect_filled(r, 10.0, pl().text);
                } else if on {
                    ui.painter().rect(r, 10.0, if resp.hovered() { glass(0.22) } else { glass(0.16) }, Stroke::new(1.0, glass(0.24)), StrokeKind::Inside);
                } else if resp.hovered() {
                    ui.painter().rect(r, 10.0, glass(0.10), Stroke::new(1.0, glass(0.15)), StrokeKind::Inside);
                }
                if on {
                    ui.painter().text(egui::pos2(r.left() + 18.0, r.center().y), egui::Align2::CENTER_CENTER, icon, FontId::new(13.5, FontFamily::Name("icons".into())), fg);
                    ui.painter().text(egui::pos2(r.left() + 33.0, r.center().y), egui::Align2::LEFT_CENTER, label, FontId::new(13.0, FontFamily::Name("bold".into())), fg);
                } else {
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, icon, FontId::new(14.5, FontFamily::Name("icons".into())), fg);
                }
                if update && v == View::Addons { ui.painter().circle_filled(egui::pos2(r.right() - 7.0, r.top() + 7.0), 3.5, pl().mark); }
                if resp.clicked() { act.go = Some(v) }
                x += w + gap;
            }
        });
    }

    // Boreal left docked sidebar: brand mark, vertical pill nav, bottom profile card
    fn boreal_sidebar(&mut self, root: &mut egui::Ui, act: &mut Act) {
        let update = matches!(peek(&self.updates), Some(Ok(v)) if !arr(&v).is_empty());
        let tabs = [("Home", View::Home), ("Browse", View::Discover), ("Live", View::Live), ("Library", View::Library), ("Addons", View::Addons)];
        egui::Panel::left("boreal_nav").resizable(false).exact_size(204.0)
            .frame(egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).inner_margin(egui::Margin::same(16)))
            .show(root, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let (r, bresp) = ui.allocate_exact_size(vec2(150.0, 24.0), Sense::click());
                    draw_mewt_wordmark(ui.painter(), egui::pos2(r.left(), r.center().y), 18.0, "ewtFlick", pl().text);
                    if bresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { act.go = Some(View::Home) }
                    ui.label(RichText::new("Boreal").color(pl().weak).size(11.5));
                });
                ui.add_space(18.0);
                for (label, v) in tabs {
                    let on = std::mem::discriminant(&self.view) == std::mem::discriminant(&v);
                    let fill = if on { c(0xe3f0ff) } else { Color32::TRANSPARENT };
                    let fg = if on { c(0x12469c) } else { pl().weak };
                    let btn = egui::Button::new(if on { bold(label).color(fg).size(14.0) } else { RichText::new(label).color(fg).size(14.0) })
                        .fill(fill).corner_radius(12.0).min_size(vec2(ui.available_width(), 36.0));
                    let resp = ui.add(btn);
                    if update && v == View::Addons { ui.painter().circle_filled(egui::pos2(resp.rect.right() - 14.0, resp.rect.center().y), 4.0, pl().mark); }
                    if resp.clicked() { act.go = Some(v) }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    egui::Frame::new().fill(pl().bg).stroke(Stroke::new(1.0, pl().line)).corner_radius(16.0).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                        let me = self.me();
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                            avatar_round(ui, r.center(), 15.0, &me);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(bold(s(&me, "name")).color(pl().text).size(13.0));
                                ui.horizontal(|ui| {
                                    if ui.add(egui::Label::new(RichText::new("Settings").color(pl().mark).size(11.5)).sense(Sense::click())).clicked() { act.go = Some(View::Settings) }
                                    ui.label(RichText::new("·").color(pl().weak).size(11.5));
                                    if ui.add(egui::Label::new(RichText::new("Switch").color(pl().weak).size(11.5)).sense(Sense::click())).clicked() { act.go = Some(View::Profiles) }
                                });
                            });
                        });
                    });
                });
            });
    }

    // Boreal top header strip inside the main canvas: dual-weight title + pill search + server chip
    fn boreal_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, act: &mut Act, install: &mut Option<String>) {
        ui.horizontal(|ui| {
            let (b_word, l_word) = match &self.view {
                View::Home => ("Discover", "tonight"),
                View::Discover => ("Browse", "catalog"),
                View::Live => ("Live", "now"),
                View::Library => ("Your", "library"),
                View::Addons => ("Installed", "addons"),
                View::Settings => ("App", "settings"),
                View::Profiles => ("Viewer", "profiles"),
                View::Search(q) => ("Search", q.as_str()),
                View::Collection(t, _, _, _) => (t.as_str(), ""),
                View::Anime(_) => ("Anime", "catalog"),
                View::Detail(_, _, _) => ("Title", "details"),
            };
            ui.label(bold(b_word).color(pl().text).size(22.0));
            if !l_word.is_empty() { ui.label(RichText::new(l_word).color(pl().weak).size(22.0)); }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(999.0).inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.query).frame(egui::Frame::NONE).hint_text("Search movies, series…").desired_width(220.0).font(FontId::proportional(13.5)));
                    if self.focus_search { r.request_focus(); self.focus_search = false; }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let q = self.query.trim().to_string();
                        if q.starts_with("http") || q.starts_with("stremio://") { *install = Some(q) } else if !q.is_empty() { act.go = Some(View::Search(q)) }
                        self.query.clear();
                    }
                    if r.gained_focus() || r.clicked() { self.recent = Some(job(ctx, &self.st, "/api/recent", &[], None)); self.recent_open = Some(r.rect) }
                });
            });
        });
    }

    // Boreal docked right-hand Quick Inspect sheet
    fn boreal_inspect_sheet(&mut self, root: &mut egui::Ui, act: &mut Act) {
        let Some(m) = self.inspect.clone() else { return };
        let mut close = false;
        egui::Panel::right("boreal_inspect").resizable(false).exact_size(270.0)
            .frame(egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).inner_margin(egui::Margin::same(16)))
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.label(bold("QUICK INSPECT").color(pl().weak).size(11.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("✕").color(pl().weak)).fill(pl().bg).corner_radius(999.0)).clicked() { close = true }
                    });
                });
                ui.add_space(10.0);
                let art = if s(&m, "background").starts_with("http") { s(&m, "background") } else { s(&m, "poster") };
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 146.0), Sense::hover());
                ui.painter().rect_filled(rect, 14.0, pl().raise);
                if art.starts_with("http") { Self::cover(ui, art, rect, 14.0, 0.3); }
                ui.add_space(10.0);
                ui.add(egui::Label::new(bold(s(&m, "name")).color(pl().text).size(18.0)).wrap());
                let meta = [s(&m, "releaseInfo"), &rating_text(&m)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("  ·  ");
                if !meta.is_empty() { ui.label(RichText::new(meta).color(pl().weak).size(12.5)); }
                let desc = s(&m, "description");
                if !desc.is_empty() {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(desc).color(pl().weak).size(12.5)).wrap());
                }
                ui.add_space(14.0);
                let detail = View::Detail(s(&m, "type").into(), s(&m, "id").into(), m["sourceAddon"].as_u64());
                if ui.add(egui::Button::new(bold("▶  Open & Play").color(pl().on_accent).size(13.5)).fill(pl().accent).corner_radius(999.0).min_size(vec2(ui.available_width(), 38.0))).clicked() {
                    act.go = Some(detail.clone());
                    close = true;
                }
                ui.add_space(6.0);
                if ui.add(egui::Button::new(RichText::new("Episodes & Sources").color(pl().text).size(13.0)).fill(pl().raise).stroke(Stroke::new(1.0, pl().line)).corner_radius(999.0).min_size(vec2(ui.available_width(), 34.0))).clicked() {
                    act.go = Some(detail);
                    close = true;
                }
            });
        if close { self.inspect = None }
    }

    // Harbor classic top bar: amber m wordmark + bordered pill tabs on the left, search + profile on the right
    fn harbor_nav(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, act: &mut Act, install: &mut Option<String>) {
        let update = matches!(peek(&self.updates), Some(Ok(v)) if !arr(&v).is_empty());
        let tabs = [("Home", View::Home), ("Browse", View::Discover), ("Live", View::Live), ("Library", View::Library), ("Addons", View::Addons)];
        ui.horizontal(|ui| {
            let (r, bresp) = ui.allocate_exact_size(vec2(124.0, 28.0), Sense::click());
            draw_mewt_wordmark(ui.painter(), egui::pos2(r.left(), r.center().y), 20.0, "ewtFlick", pl().text);
            if bresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { act.go = Some(View::Home) }
            ui.add_space(18.0);
            let (pill, _) = ui.allocate_exact_size(vec2(tabs.len() as f32 * 84.0 + 8.0, 40.0), Sense::hover());
            ui.painter().rect(pill, 20.0, pl().panel, Stroke::new(1.0, pl().line), StrokeKind::Inside);
            for (i, (label, v)) in tabs.into_iter().enumerate() {
                let on = std::mem::discriminant(&self.view) == std::mem::discriminant(&v);
                let r = egui::Rect::from_min_size(pill.min + vec2(4.0 + i as f32 * 84.0, 4.0), vec2(84.0, 32.0));
                let resp = ui.interact(r, ui.scope_id().with(("htab", i)), Sense::click());
                if on { ui.painter().rect_filled(r, 16.0, pl().text); }
                let col = if on { pl().bg } else if resp.hovered() { pl().text } else { pl().weak };
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::new(13.5, FontFamily::Name("bold".into())), col);
                if update && i == 4 { ui.painter().circle_filled(egui::pos2(r.right() - 10.0, r.top() + 8.0), 4.0, pl().accent); }
                if resp.clicked() { act.go = Some(v) }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (ar, aresp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                avatar_round(ui, ar.center(), 16.0, &self.me());
                if aresp.hovered() || self.me_open.is_some() || matches!(self.view, View::Settings) { ui.painter().circle_stroke(ar.center(), 17.5, Stroke::new(2.0, pl().accent)); }
                if aresp.on_hover_text("Profile and settings").clicked() { self.me_open = if self.me_open.is_some() { None } else { Some(ar) } }
                ui.add_space(8.0);
                egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(10.0).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.query).frame(egui::Frame::NONE).hint_text("Search…").desired_width(170.0).font(FontId::proportional(13.5)));
                    if self.focus_search { r.request_focus(); self.focus_search = false; }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let q = self.query.trim().to_string();
                        if q.starts_with("http") || q.starts_with("stremio://") { *install = Some(q) } else if !q.is_empty() { act.go = Some(View::Search(q)) }
                        self.query.clear();
                    }
                    if r.gained_focus() || r.clicked() { self.recent = Some(job(ctx, &self.st, "/api/recent", &[], None)); self.recent_open = Some(r.rect) }
                });
            });
        });
    }

    // What the app has to say (opening a player, an error) in a pill at the lower right
    fn notice(&mut self, ctx: &egui::Context) {
        let status = self.status.lock().unwrap().clone();
        if status.is_empty() { return }
        egui::Area::new(egui::Id::unique("notice")).order(egui::Order::Foreground).anchor(egui::Align2::RIGHT_BOTTOM, vec2(-20.0, -18.0)).show(ctx, |ui| {
            egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, glass(0.12))).corner_radius(20.0).inner_margin(egui::Margin::symmetric(16, 9)).show(ui, |ui| {
                ui.set_max_width(420.0);
                ui.label(RichText::new(status).color(pl().text));
            });
        });
    }

    fn play(&mut self, x: &Value, m: &Value, typ: &str, vid: &str, label: &str) {
        let cur = self.status.lock().unwrap().clone();
        if self.player.is_some() || self.pending.lock().unwrap().is_some() || cur == "Opening player…" || cur == "Connecting to P2P peers…" { return }
        let (st, status, pending, x, m, typ, vid, label) = (self.st.clone(), self.status.clone(), self.pending.clone(), x.clone(), m.clone(), typ.to_string(), vid.to_string(), label.to_string());
        let is_p2p = s(&x, "url").is_empty() && !s(&x, "infoHash").is_empty();
        *status.lock().unwrap() = if is_p2p { "Connecting to P2P peers…".into() } else { "Opening player…".into() };
        thread::spawn(move || open(&st, &status, &pending, &x, &m, &typ, &vid, &label));
    }

    fn play_trailer(&mut self, id: String, title: String) {
        if self.player.is_some() || self.pending.lock().unwrap().is_some() || *self.status.lock().unwrap() == "Opening player…" { return }
        let (status, pending) = (self.status.clone(), self.pending.clone());
        *status.lock().unwrap() = "Opening player…".into();
        thread::spawn(move || {
            let title = format!("{title} Trailer");
            let url = format!("https://www.youtube.com/watch?v={id}");
            match crate::player::Mpv::new(&url, None, &[], &[], &title, "eng") {
                Ok(mpv) => {
                    *pending.lock().unwrap() = Some((Arc::new(mpv), title, None, None, Value::Null));
                    status.lock().unwrap().clear();
                }
                Err(e) => *status.lock().unwrap() = format!("Could not open trailer: {e}"),
            }
        });
    }

    // the next episode: pick its best source (cached first, same quality as the last one) and open it
    fn play_next(&mut self, n: Next) {
        let (st, status, pending) = (self.st.clone(), self.status.clone(), self.pending.clone());
        *status.lock().unwrap() = "Opening player…".into();
        thread::spawn(move || {
            let q = HashMap::from([("type".to_string(), n.typ.clone()), ("id".to_string(), n.vid.clone())]);
            let list = core::api(&st, "/api/streams", &q, None).ok().flatten().unwrap_or(Value::Null);
            let p2p = core::p2p_enabled(&st);
            let mut v: Vec<&Value> = arr(&list).iter().filter(|x| !s(x, "url").is_empty() || (p2p && !s(x, "infoHash").is_empty())).collect();
            v.sort_by_key(|x| if !s(x, "url").is_empty() { if App::cached(x) { 0 } else { 1 } } else { 2 });
            match v.iter().find(|x| App::cached(x) && App::quality(x) == n.q).or(v.first()) {
                Some(x) => open(&st, &status, &pending, x, &n.m, &n.typ, &n.vid, &n.label),
                None => *status.lock().unwrap() = "No sources for the next episode".into(),
            }
        });
    }

    // Real-Debrid names start "[RD+]" when cached, "[RD download]" when it must be fetched first
    fn cached(x: &Value) -> bool { let n = s(x, "name"); n.starts_with('[') && n.find("+]").is_some_and(|p| p < 6) }

    // Stremio-style player: video fills the window (libmpv into our GL surface); back/title/fullscreen on top,
    // seek bar, play, volume and the speed / subtitles / audio menus along the bottom. Controls hide after 3s without mouse movement.
    fn player_ui(&mut self, root: &mut egui::Ui, ctx: &egui::Context) {
        let mut p = self.player.take().unwrap();
        ctx.request_repaint_after(Duration::from_millis(16));
        let mpv = p.mpv.clone();
        let rect = root.max_rect();
        let (white, accent) = (Color32::WHITE, pl().mark);
        if !p.closing {
            p.time = mpv.num("time-pos").unwrap_or(p.time);
            p.dur = mpv.num("duration").unwrap_or(p.dur);
            if p.saved.elapsed() > Duration::from_secs(10) {
                p.saved = Instant::now();
                if let Some(target) = &p.progress { core::save_progress(&self.st, &target.id, &target.video, p.time, p.dur) }
            }
        }
        // a failed load leaves mpv idle with its path cleared, so the stream URL is remembered while it is loaded
        let idle = mpv.flag("idle-active");
        if !idle { p.started = true; if p.src.is_none() { p.src = mpv.get("path") } }
        let failed = p.started && idle;
        let loading = !failed && !p.closing && p.note.is_empty() && mpv.num("time-pos").is_none(); // file still being opened: a huge remote MKV can take 8 s
        let mut want_fix = false;
        let paused = mpv.flag("pause");
        if paused && !loading && !failed && !p.closing && p.started {
            p.paused_at.get_or_insert_with(Instant::now);
            if !p.xray_dismissed && p.pop == Pop::None {
                p.pop = Pop::XRay;
            }
        } else {
            if p.paused_at.take().is_some() && p.pop == Pop::XRay { p.pop = Pop::None; }
            p.xray_dismissed = false;
        }
        let xray_alpha = ctx.animate_value_with_time(egui::Id::unique("xray_fade"), if p.pop == Pop::XRay { 1.0 } else { 0.0 }, 0.18);
        if ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down()) { p.moved = Instant::now() }
        if let Some(target) = p.progress.as_ref().filter(|_| !p.closing && !loading && !failed && p.dur > 0.0) {
            if let Some(act) = scrobble_due(p.scrob, paused, p.time, p.dur) { p.scrob = act; core::scrobble(&self.st, &target.typ, &target.video, act, p.time, p.dur) }
        }
        let show = p.moved.elapsed() < Duration::from_secs(3) || paused || p.pop != Pop::None || loading;
        let (mut back, mut fs, mut toggle, mut go_next, mut top) = (false, false, false, false, false);
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Space) { toggle = true }
            if i.key_pressed(egui::Key::ArrowLeft) { mpv.cmd(&["seek", "-10"]) }
            if i.key_pressed(egui::Key::ArrowRight) { mpv.cmd(&["seek", "10"]) }
            if i.key_pressed(egui::Key::ArrowUp) { mpv.cmd(&["add", "volume", "5"]) }
            if i.key_pressed(egui::Key::ArrowDown) { mpv.cmd(&["add", "volume", "-5"]) }
            if i.key_pressed(egui::Key::M) { mpv.cmd(&["cycle", "mute"]) }
            if i.key_pressed(egui::Key::C) {
                let vis = mpv.flag("sub-visibility");
                mpv.set("sub-visibility", if vis { "no" } else { "yes" });
                p.toast = Some((format!("Subtitles: {}", if vis { "off" } else { "on" }), Instant::now()));
            }
            if i.key_pressed(egui::Key::B) {
                mpv.cmd(&["cycle", "audio"]);
                p.toast = Some(("Switched audio track".into(), Instant::now()));
            }
            for (key, delta, fallback) in [(egui::Key::PageUp, "1", "Next chapter"), (egui::Key::PageDown, "-1", "Previous chapter")] {
                if i.key_pressed(key) {
                    mpv.cmd(&["add", "chapter", delta]);
                    let ch = mpv.get("chapter-metadata/title").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| fallback.into());
                    p.toast = Some((format!("Chapter: {ch}"), Instant::now()));
                }
            }
            if p.dur > 0.0 {
                for (d, key) in [egui::Key::Num0, egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8, egui::Key::Num9].into_iter().enumerate() {
                    if i.key_pressed(key) {
                        let target = (d as f64 / 10.0) * p.dur;
                        mpv.cmd(&["seek", &target.to_string(), "absolute"]);
                        p.time = target;
                        p.toast = Some((format!("Jump to {}%", d * 10), Instant::now()));
                    }
                }
            }
            if i.key_pressed(egui::Key::F) { fs = true }
            if i.key_pressed(egui::Key::T) { want_fix = true }
            for (key, d) in [(egui::Key::OpenBracket, -0.1), (egui::Key::CloseBracket, 0.1)] { if i.key_pressed(key) { let v = mpv.num("audio-delay").unwrap_or(0.0) + d; mpv.set("audio-delay", &format!("{v:.2}")); p.toast = Some((format!("Audio delay {v:+.1} s"), Instant::now())) } }
            for (key, d) in [(egui::Key::Z, -0.5), (egui::Key::X, 0.5)] { if i.key_pressed(key) { let v = mpv.num("sub-delay").unwrap_or(0.0) + d; mpv.set("sub-delay", &format!("{v:.2}")); p.toast = Some((format!("Subtitle delay {v:+.1} s"), Instant::now())) } }
            if i.key_pressed(egui::Key::A) { // original, 16:9, 4:3, fill (crop to the window)
                p.aspect = (p.aspect + 1) % 4;
                let (asp, pan, name) = [("-1", "0", "Original"), ("16:9", "0", "16:9"), ("4:3", "0", "4:3"), ("-1", "1", "Fill")][p.aspect as usize];
                mpv.set("video-aspect-override", asp); mpv.set("panscan", pan);
                p.toast = Some((format!("Aspect: {name}"), Instant::now()));
            }
            if i.key_pressed(egui::Key::P) { top = true }
            if i.key_pressed(egui::Key::S) {
                let dir = std::env::var("USERPROFILE").map(|h| format!("{h}\\Pictures")).unwrap_or_default();
                let name: String = p.title.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
                let file = format!("{dir}\\mewtflick-{name}-{}.png", core::now_ms() / 1000);
                mpv.cmd(&["screenshot-to-file", &file, "video"]);
                p.toast = Some(("Screenshot saved to Pictures".into(), Instant::now()));
            }
            if i.key_pressed(egui::Key::N) {
                p.audio_dsp = (p.audio_dsp + 1) % 3;
                let name = apply_audio_dsp(&mpv, p.audio_dsp);
                p.toast = Some((format!("Audio: {name}"), Instant::now()));
            }
            if i.key_pressed(egui::Key::I) {
                if p.pop == Pop::XRay { p.pop = Pop::None; if paused { p.xray_dismissed = true; } }
                else { p.pop = Pop::XRay; }
            }
            if i.key_pressed(egui::Key::H) { p.pop = if p.pop == Pop::Keys { Pop::None } else { Pop::Keys } }
            if i.key_pressed(egui::Key::Escape) || i.pointer.button_pressed(egui::PointerButton::Extra1) { if self.fullscreen { fs = true } else { back = true } }
            if p.pop == Pop::None && i.smooth_scroll_delta.y.abs() > 0.1 {
                let step = if i.smooth_scroll_delta.y > 0.0 { 5.0 } else { -5.0 };
                let v = (mpv.num("volume").unwrap_or(100.0) + step).clamp(0.0, 130.0);
                mpv.set("volume", &format!("{v:.0}"));
                p.toast = Some((format!("Volume {v:.0}%"), Instant::now()));
            }
        });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(root, |ui| {
            let m2 = mpv.clone();
            ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |info, _| m2.render(info.screen_size_px[0] as i32, info.screen_size_px[1] as i32))) });
            let screen = ui.interact(rect, ui.scope_id().with("video"), Sense::click());
            if screen.double_clicked() { fs = true } else if screen.clicked() { if p.pop != Pop::None { if p.pop == Pop::XRay && paused { p.xray_dismissed = true; } p.pop = Pop::None } else { toggle = true } }
            if failed || !p.note.is_empty() { // load failed, or a Real-Debrid transcode retry is under way
                let msg = if p.note.is_empty() { "Playback failed" } else { p.note.as_str() };
                ui.painter().text(rect.center() - vec2(0.0, 30.0), egui::Align2::CENTER_CENTER, msg, FontId::new(20.0, FontFamily::Name("bold".into())), Color32::WHITE);
                if failed && p.fix.is_none() && ui.put(egui::Rect::from_center_size(rect.center() + vec2(0.0, 20.0), vec2(190.0, 40.0)), egui::Button::new(bold("Try transcoded (T)").color(pl().on_accent)).fill(pl().accent).corner_radius(10.0)).clicked() { want_fix = true }
            }
            if loading {
                ui.painter().text(rect.center() - vec2(0.0, 30.0), egui::Align2::CENTER_CENTER, "Opening stream…", FontId::new(20.0, FontFamily::Name("bold".into())), Color32::WHITE);
                ui.put(egui::Rect::from_center_size(rect.center() + vec2(0.0, 20.0), vec2(32.0, 32.0)), egui::Spinner::new());
            }
            // a skip button, or the Up next card (both shown even with the controls hidden)
            let now = p.progress.as_ref().filter(|_| !loading && !failed).and_then(|t| offer(&t.skips.lock().unwrap(), p.time, p.dur, p.next.is_some(), p.nx_off));
            if now != Some(Offer::UpNext) { p.nx_at = None }
            match (now, &p.next) {
                (Some(Offer::Skip(label, end)), _) => {
                    if ui.put(egui::Rect::from_min_size(rect.right_bottom() - vec2(200.0, 230.0), vec2(170.0, 40.0)), egui::Button::new(bold(&label).color(pl().on_accent)).fill(pl().accent).corner_radius(10.0)).clicked() { mpv.cmd(&["seek", &end.to_string(), "absolute"]) }
                }
                (Some(Offer::UpNext), Some(n)) => {
                    // counts playback time, so a pause holds it; a seek back within the credits starts it again
                    let at = p.nx_at.filter(|at| at - p.time <= 10.5).unwrap_or(p.time + 10.0);
                    p.nx_at = Some(at);
                    let left = (at - p.time).max(0.0);
                    let card = egui::Rect::from_min_size(rect.right_bottom() - vec2(350.0, 300.0), vec2(320.0, 112.0));
                    ui.interact(card, ui.scope_id().with("upnext"), Sense::click()); // a click on the card must not pause the video under it
                    ui.painter().rect(card, 14.0, pl().panel, Stroke::new(1.0, pl().line), StrokeKind::Inside);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(card.shrink(14.0)), |ui| {
                        ui.label(RichText::new("Up next").color(pl().weak).size(12.5));
                        ui.add(egui::Label::new(bold(&n.label).color(pl().text).size(15.0)).truncate());
                        ui.horizontal(|ui| {
                            let play = if p.auto { format!("Play now ({})", left.ceil()) } else { "Play now".into() };
                            if ui.add(accent_btn(&play)).clicked() { go_next = true }
                            if ui.add(plain_btn("Keep watching")).clicked() { // hides the card only, like Back on the TV
                                p.nx_off = true;
                                if p.auto { p.toast = Some(("The next episode starts when this one ends".into(), Instant::now())) }
                            }
                        });
                    });
                    if p.auto && left <= 0.0 && !paused { go_next = true }
                }
                _ => {}
            }
            if let Some((msg, at)) = &p.toast { if at.elapsed() < Duration::from_secs(2) { ui.painter().text(rect.center_top() + vec2(0.0, 150.0), egui::Align2::CENTER_CENTER, msg, FontId::new(20.0, FontFamily::Name("bold".into())), Color32::WHITE); } }
            if self.fullscreen {
                let now_txt = local_now_label();
                if !now_txt.is_empty() {
                    let pos = if show { rect.right_top() + vec2(-92.0, 60.0) } else { rect.right_top() + vec2(-28.0, 26.0) };
                    ui.painter().text(pos, egui::Align2::RIGHT_CENTER, &now_txt, FontId::new(15.0, FontFamily::Name("bold".into())), Color32::from_white_alpha(if show { 200 } else { 115 }));
                }
            }
            if !show { ctx.set_cursor_icon(egui::CursorIcon::None); return }
            let pt = ui.painter().clone();
            // Soft cinematic pause dim strictly BEHIND the top and bottom HUD so Play/Seek/Volume stay 100% bright
            if xray_alpha > 0.01 {
                pt.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(7, 8, 13, (172.0 * xray_alpha) as u8));
            }
            pt.rect_filled(egui::Rect::from_min_size(rect.min, vec2(rect.width(), 120.0)), 0.0, Color32::from_black_alpha(110));
            pt.rect_filled(egui::Rect::from_min_max(rect.left_bottom() - vec2(0.0, 170.0), rect.right_bottom()), 0.0, Color32::from_black_alpha(130));
            let font = |s: f32| FontId::new(s, FontFamily::Name("bold".into()));
            // top: back, title, fullscreen
            let b = egui::Rect::from_center_size(rect.min + vec2(50.0, 60.0), vec2(48.0, 48.0));
            icon(&pt, b.center(), BACK, 30.0);
            if ui.interact(b, ui.scope_id().with("back"), Sense::click()).clicked() { back = true }
            if p.pop != Pop::XRay {
                pt.text(rect.min + vec2(100.0, 52.0), egui::Align2::LEFT_CENTER, &p.title, font(22.0), white);
                let mut badge = stream_badge(&mpv);
                if p.audio_dsp > 0 {
                    if !badge.is_empty() { badge.push_str("  ·  "); }
                    badge.push_str(audio_dsp_spec(p.audio_dsp).0);
                }
                if let Some(p2p) = crate::torrent::active_status() {
                    if !badge.is_empty() { badge.push_str("  ·  "); }
                    badge.push_str(&p2p);
                }
                if !badge.is_empty() {
                    pt.text(rect.min + vec2(100.0, 78.0), egui::Align2::LEFT_CENTER, &badge, FontId::proportional(13.0), Color32::from_white_alpha(175));
                }
            }
            let f = egui::Rect::from_center_size(rect.right_top() + vec2(-50.0, 60.0), vec2(48.0, 48.0));
            icon(&pt, f.center(), if self.fullscreen { WINDOWED } else { FULL }, 26.0);
            if ui.interact(f, ui.scope_id().with("fs"), Sense::click()).clicked() { fs = true }

            // seek bar
            let y = rect.bottom() - 100.0;
            let bar = egui::Rect::from_min_max(egui::pos2(rect.left() + 130.0, y - 3.0), egui::pos2(rect.right() - 130.0, y + 3.0));
            let r = ui.interact(bar.expand2(vec2(0.0, 14.0)), ui.scope_id().with("seek"), Sense::click_and_drag());
            if let (Some(pos), true) = (r.interact_pointer_pos(), p.dur > 0.0) { if r.dragged() || r.clicked() { p.scrub = Some(((pos.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * p.dur) } }
            if r.drag_stopped() || r.clicked() { if let Some(t) = p.scrub.take() { mpv.cmd(&["seek", &t.to_string(), "absolute"]); p.time = t } }
            let shown = p.scrub.unwrap_or(p.time);
            let frac = if p.dur > 0.0 { (shown / p.dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
            pt.rect_filled(bar, 3.0, Color32::from_white_alpha(60));
            pt.rect_filled(egui::Rect::from_min_max(bar.min, egui::pos2(bar.left() + bar.width() * frac, bar.bottom())), 3.0, accent);
            if p.dur > 0.0 {
                if let Some(target) = &p.progress {
                    for (_, s0, e0) in target.skips.lock().unwrap().iter() {
                        for &ts in [s0, e0] {
                            if ts > 5.0 && ts < p.dur - 5.0 {
                                let tx = bar.left() + bar.width() * (ts / p.dur).clamp(0.0, 1.0) as f32;
                                pt.rect_filled(egui::Rect::from_center_size(egui::pos2(tx, y), vec2(3.0, 10.0)), 1.5, c(0xffc94d));
                            }
                        }
                    }
                }
            }
            pt.circle_filled(egui::pos2(bar.left() + bar.width() * frac, y), 9.0, accent);
            if r.hovered() && p.dur > 0.0 {
                if let Some(hp) = r.hover_pos() {
                    let ht = ((hp.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * p.dur;
                    let hx = hp.x.clamp(bar.left() + 42.0, bar.right() - 42.0);
                    let pill = egui::Rect::from_center_size(egui::pos2(hx, y - 26.0), vec2(78.0, 24.0));
                    pt.rect_filled(pill, 12.0, Color32::from_black_alpha(210));
                    pt.text(pill.center(), egui::Align2::CENTER_CENTER, clock(ht), FontId::new(12.5, FontFamily::Name("bold".into())), white);
                }
            }
            pt.text(egui::pos2(rect.left() + 28.0, y), egui::Align2::LEFT_CENTER, clock(shown), font(16.0), white);
            pt.text(egui::pos2(rect.right() - 28.0, y), egui::Align2::RIGHT_CENTER, clock(p.dur), font(16.0), white);
            let ends = ends_at_label((p.dur - shown).max(0.0));
            if !ends.is_empty() {
                pt.text(egui::pos2(rect.right() - 28.0, y - 22.0), egui::Align2::RIGHT_CENTER, &ends, FontId::proportional(13.0), Color32::from_white_alpha(180));
            }

            // bottom row: play/pause, volume, speed / subtitles / audio
            let y2 = rect.bottom() - 48.0;
            let pb = egui::Rect::from_center_size(egui::pos2(rect.left() + 56.0, y2), vec2(48.0, 48.0));
            icon(&pt, pb.center(), if paused { PLAY } else { PAUSE }, 30.0);
            if ui.interact(pb, ui.scope_id().with("pp"), Sense::click()).clicked() { toggle = true }
            let vx = if p.next.is_some() { 56.0 } else { 0.0 }; // room for the next-episode button
            if p.next.is_some() {
                let nb = egui::Rect::from_center_size(egui::pos2(rect.left() + 112.0, y2), vec2(40.0, 40.0));
                icon(&pt, nb.center(), NEXT, 26.0);
                if ui.interact(nb, ui.scope_id().with("next"), Sense::click()).on_hover_text("Next episode").clicked() { go_next = true }
            }
            let vol = mpv.num("volume").unwrap_or(100.0);
            let vb = egui::Rect::from_min_max(egui::pos2(rect.left() + 170.0 + vx, y2 - 3.0), egui::pos2(rect.left() + 330.0 + vx, y2 + 3.0));
            let muted = mpv.flag("mute");
            let sp = egui::Rect::from_center_size(egui::pos2(rect.left() + 130.0 + vx, y2), vec2(40.0, 40.0));
            icon(&pt, sp.center(), if muted { MUTE } else { VOL }, 26.0);
            if ui.interact(sp, ui.scope_id().with("mute"), Sense::click()).clicked() { mpv.cmd(&["cycle", "mute"]) }
            let vr = ui.interact(vb.expand2(vec2(0.0, 12.0)), ui.scope_id().with("vol"), Sense::click_and_drag());
            if let (Some(pos), true) = (vr.interact_pointer_pos(), vr.dragged() || vr.clicked() || vr.is_pointer_button_down_on()) { mpv.set("volume", &format!("{:.0}", ((pos.x - vb.left()) / vb.width()).clamp(0.0, 1.0) * 130.0)) }
            let vf = (vol / 130.0).clamp(0.0, 1.0) as f32; // mpv allows up to 130%
            pt.rect_filled(vb, 3.0, Color32::from_white_alpha(60));
            pt.rect_filled(egui::Rect::from_min_max(vb.min, egui::pos2(vb.left() + vb.width() * vf, vb.bottom())), 3.0, accent);
            pt.circle_filled(egui::pos2(vb.left() + vb.width() * vf, y2), 7.0, white);
            let speed = mpv.num("speed").unwrap_or(1.0);
            let mut x = rect.right() - 40.0;
            for (label, pop) in [("Keys", Pop::Keys), ("Audio", Pop::Audio), ("Subtitles", Pop::Subs), (&*format!("{speed}x"), Pop::Speed)] {
                let w = 20.0 + label.chars().count() as f32 * 10.0;
                let br = egui::Rect::from_min_max(egui::pos2(x - w, y2 - 18.0), egui::pos2(x, y2 + 18.0));
                let on = p.pop == pop;
                pt.rect_filled(br, 18.0, if on { white } else { Color32::from_white_alpha(40) });
                pt.text(br.center(), egui::Align2::CENTER_CENTER, label, font(15.0), if on { Color32::BLACK } else { white });
                if ui.interact(br, ui.scope_id().with(label), Sense::click()).clicked() {
                    if on && pop == Pop::XRay && paused { p.xray_dismissed = true; }
                    p.pop = if on { Pop::None } else { pop }
                }
                x -= w + 10.0;
            }
        });

        // Layout 1: Vertically Centered Two-Column Cinema Pause Stage (unobstructed HUD, top-down layout, zero overlap)
        if show && xray_alpha > 0.01 {
            let a = xray_alpha;
            let c_white = Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * a) as u8);
            let c_mid = Color32::from_rgba_unmultiplied(255, 255, 255, (215.0 * a) as u8);
            let c_dim = Color32::from_rgba_unmultiplied(255, 255, 255, (145.0 * a) as u8);
            let c_gold = Color32::from_rgba_unmultiplied(245, 197, 66, (255.0 * a) as u8);

            let cur_vid = p.progress.as_ref().map(|t| t.video.clone()).unwrap_or_default();
            let mut ep_parts = cur_vid.split(':');
            let _ = ep_parts.next();
            let cur_s: Option<i64> = ep_parts.next().and_then(|x| x.parse().ok());
            let cur_e: Option<i64> = ep_parts.next().and_then(|x| x.parse().ok());
            let eyebrow = match (cur_s, cur_e) {
                (Some(sn), Some(en)) => format!("SEASON {sn}  ·  EPISODE {en}"),
                _ => "FEATURE FILM".to_string(),
            };
            let title_txt = if !s(&p.meta, "name").is_empty() { s(&p.meta, "name").to_string() } else { p.title.clone() };

            let stage_w = (rect.width() - 120.0).clamp(640.0, 1120.0);
            let stage_x = rect.center().x - stage_w * 0.5;
            let band_top = rect.top() + 96.0;
            let band_bot = rect.bottom() - 178.0;
            let stage_h = (band_bot - band_top).min(430.0).max(260.0);
            let stage_y = band_top + ((band_bot - band_top - stage_h) * 0.5).max(0.0);
            let gap = 56.0;
            let left_w = ((stage_w - gap) * 0.58).max(320.0);
            let right_w = (stage_w - gap - left_w).max(260.0);
            let mut jump_ep: Option<Next> = None;

            egui::Area::new(egui::Id::unique("xray_stage"))
                .fixed_pos(egui::pos2(stage_x, stage_y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    ui.set_width(stage_w);
                    ui.set_min_height(stage_h);
                    ui.horizontal_top(|ui| {
                        // Left editorial column (normal top-down flow — zero overlap)
                        ui.vertical(|ui| {
                            ui.set_width(left_w);
                            ui.label(bold(&eyebrow).size(12.5).color(c_dim));
                            ui.add_space(4.0);
                            ui.label(bold(&title_txt).size(38.0).color(c_white));
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                let mut any = false;
                                if !s(&p.meta, "releaseInfo").is_empty() { ui.label(bold(s(&p.meta, "releaseInfo")).size(15.5).color(c_mid)); any = true; }
                                if !s(&p.meta, "runtime").is_empty() {
                                    if any { ui.label(RichText::new("·").size(15.5).color(c_dim)); }
                                    ui.label(bold(s(&p.meta, "runtime")).size(15.5).color(c_mid)); any = true;
                                }
                                let rating = if !s(&p.meta, "imdbRating").is_empty() { format!("IMDb {}", s(&p.meta, "imdbRating")) } else if !s(&p.meta, "tmdbRating").is_empty() { format!("TMDB {}", s(&p.meta, "tmdbRating")) } else { String::new() };
                                if !rating.is_empty() {
                                    if any { ui.label(RichText::new("·").size(15.5).color(c_dim)); }
                                    ui.label(bold(rating).size(15.5).color(c_gold));
                                }
                            });
                            let desc = s(&p.meta, "description");
                            if !desc.is_empty() {
                                ui.add_space(12.0);
                                let short = if desc.chars().count() > 240 {
                                    let cut: String = desc.chars().take(240).collect();
                                    let trimmed = cut.rfind(' ').map_or(cut.as_str(), |i| &cut[..i]).trim_end_matches([' ', ',', ';', '-']);
                                    format!("{trimmed}…")
                                } else { desc.to_string() };
                                ui.label(RichText::new(short).size(15.5).color(c_mid));
                            }
                            let cast: Vec<&str> = arr(&p.meta["cast"]).iter().filter_map(|c| c.as_str().or_else(|| c["name"].as_str())).take(6).collect();
                            if !cast.is_empty() {
                                ui.add_space(16.0);
                                ui.label(bold("CAST").size(11.5).color(c_dim));
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                                    for name in cast {
                                        ui.add(
                                            egui::Button::new(RichText::new(name).size(13.5).color(c_white))
                                                .wrap_mode(egui::TextWrapMode::Extend)
                                                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * a) as u8))
                                                .stroke(Stroke::NONE)
                                                .min_size(vec2(0.0, 30.0))
                                                .corner_radius(15.0)
                                                .sense(Sense::hover()),
                                        );
                                    }
                                });
                            }
                            ui.add_space(14.0);
                            let mut tel: Vec<String> = Vec::new();
                            let sb = stream_badge(&mpv);
                            if !sb.is_empty() { tel.push(sb); }
                            tel.push(audio_dsp_spec(p.audio_dsp).0.into());
                            if let Some(fps) = mpv.num("estimated-vf-fps").filter(|&f| f > 1.0) { tel.push(format!("{fps:.1} fps")); }
                            if let Some(p2p) = crate::torrent::active_status() { tel.push(p2p); }
                            ui.label(RichText::new(tel.join("  ·  ")).size(13.0).color(c_dim));
                        });

                        ui.add_space(gap);

                        // Right adaptive column: Sound Mode + Up Next Episodes / Chapters
                        ui.vertical(|ui| {
                            ui.set_width(right_w);
                            ui.label(bold("SOUND MODE").size(11.5).color(c_dim));
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                                let pw = ((right_w - 16.0) / 3.0).max(80.0);
                                for (idx, name) in [(0u8, "Cinema"), (1, "Night Mode"), (2, "Dialogue+")] {
                                    let active = p.audio_dsp == idx;
                                    let btn = egui::Button::new(bold(name).size(13.5).color(if active { c_white } else { c_mid }))
                                        .wrap_mode(egui::TextWrapMode::Extend)
                                        .fill(if active { Color32::from_rgba_unmultiplied(255, 255, 255, (64.0 * a) as u8) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (22.0 * a) as u8) })
                                        .stroke(if active { Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (92.0 * a) as u8)) } else { Stroke::NONE })
                                        .min_size(vec2(pw, 36.0)).corner_radius(18.0);
                                    if ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        p.audio_dsp = idx;
                                        let label = apply_audio_dsp(&mpv, idx);
                                        p.toast = Some((format!("Audio: {label}"), Instant::now()));
                                    }
                                }
                            });

                            ui.add_space(20.0);
                            let mut series_eps: Vec<&Value> = Vec::new();
                            if let (Some(sn), Some(en)) = (cur_s, cur_e) {
                                let unaired_map = unaired(arr(&p.meta["videos"]), now_secs());
                                let mut eps: Vec<&Value> = arr(&p.meta["videos"]).iter()
                                    .filter(|v| v["season"].as_i64() == Some(sn) && v["episode"].as_i64().unwrap_or(0) >= en && !unaired_map.contains_key(s(v, "id")))
                                    .collect();
                                eps.sort_by_key(|v| v["episode"].as_i64().unwrap_or(0));
                                series_eps = eps.into_iter().take(4).collect();
                            }
                            if !series_eps.is_empty() {
                                ui.label(bold(format!("UP NEXT IN SEASON {}", cur_s.unwrap_or(1))).size(11.5).color(c_dim));
                                ui.add_space(8.0);
                                for ep in series_eps {
                                    let ep_num = ep["episode"].as_i64().unwrap_or(0);
                                    let ep_id = s(ep, "id");
                                    let is_cur = ep_id == cur_vid;
                                    let ep_name = if !s(ep, "name").is_empty() { s(ep, "name") } else if !s(ep, "title").is_empty() { s(ep, "title") } else { "Episode" };
                                    let fill = if is_cur { Color32::from_rgba_unmultiplied(255, 255, 255, (44.0 * a) as u8) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (18.0 * a) as u8) };
                                    let stroke = if is_cur { Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (64.0 * a) as u8)) } else { Stroke::NONE };
                                    let resp = egui::Frame::new().fill(fill).stroke(stroke).corner_radius(13.0).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                                        ui.set_width(right_w - 28.0);
                                        ui.horizontal(|ui| {
                                            let badge_bg = if is_cur { Color32::from_rgba_unmultiplied(232, 72, 85, (255.0 * a) as u8) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * a) as u8) };
                                            let (br, _) = ui.allocate_exact_size(vec2(38.0, 34.0), Sense::hover());
                                            ui.painter().rect_filled(br, 9.0, badge_bg);
                                            ui.painter().text(br.center(), egui::Align2::CENTER_CENTER, format!("E{ep_num}"), FontId::new(13.0, FontFamily::Name("bold".into())), c_white);
                                            ui.add_space(6.0);
                                            ui.vertical(|ui| {
                                                ui.add(egui::Label::new(bold(ep_name).size(14.5).color(c_white)).truncate());
                                                ui.label(RichText::new(if is_cur { "Playing now" } else { "Click to play" }).size(12.0).color(c_dim));
                                            });
                                        });
                                    }).response;
                                    if !is_cur && ui.interact(resp.rect, ui.scope_id().with(("xep", ep_id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        let q = p.next.as_ref().map_or("", |n| n.q);
                                        jump_ep = Some(Next { m: p.meta.clone(), typ: "series".into(), vid: ep_id.into(), label: format!("{} S{}E{ep_num}", s(&p.meta, "name"), cur_s.unwrap_or(1)), q });
                                    }
                                    ui.add_space(6.0);
                                }
                            } else {
                                let ch_n = mpv.num("chapter-list/count").unwrap_or(0.0) as i64;
                                if ch_n > 0 {
                                    ui.label(bold("CHAPTERS").size(11.5).color(c_dim));
                                    ui.add_space(8.0);
                                    let cur_ch = mpv.num("chapter").unwrap_or(0.0) as i64;
                                    let start = (cur_ch - 1).max(0);
                                    let end = (start + 4).min(ch_n);
                                    for ci in start..end {
                                        let cname = mpv.get(&format!("chapter-list/{ci}/title")).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("Chapter {}", ci + 1));
                                        let ctime = mpv.num(&format!("chapter-list/{ci}/time")).unwrap_or(0.0);
                                        let is_cur = ci == cur_ch;
                                        let fill = if is_cur { Color32::from_rgba_unmultiplied(255, 255, 255, (44.0 * a) as u8) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (18.0 * a) as u8) };
                                        let stroke = if is_cur { Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (64.0 * a) as u8)) } else { Stroke::NONE };
                                        let resp = egui::Frame::new().fill(fill).stroke(stroke).corner_radius(13.0).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                                            ui.set_width(right_w - 28.0);
                                            ui.horizontal(|ui| {
                                                let badge_bg = if is_cur { Color32::from_rgba_unmultiplied(232, 72, 85, (255.0 * a) as u8) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * a) as u8) };
                                                let (br, _) = ui.allocate_exact_size(vec2(38.0, 34.0), Sense::hover());
                                                ui.painter().rect_filled(br, 9.0, badge_bg);
                                                ui.painter().text(br.center(), egui::Align2::CENTER_CENTER, format!("{:02}", ci + 1), FontId::new(13.0, FontFamily::Name("bold".into())), c_white);
                                                ui.add_space(6.0);
                                                ui.vertical(|ui| {
                                                    ui.add(egui::Label::new(bold(cname).size(14.5).color(c_white)).truncate());
                                                    ui.label(RichText::new(clock(ctime)).size(12.0).color(c_dim));
                                                });
                                            });
                                        }).response;
                                        if ui.interact(resp.rect, ui.scope_id().with(("xch", ci)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                            mpv.cmd(&["seek", &ctime.to_string(), "absolute"]);
                                            p.time = ctime;
                                        }
                                        ui.add_space(6.0);
                                    }
                                } else {
                                    let dirs: Vec<&str> = arr(&p.meta["director"]).iter().filter_map(Value::as_str).collect();
                                    if !dirs.is_empty() {
                                        ui.label(bold("DIRECTED BY").size(11.5).color(c_dim));
                                        ui.add_space(4.0);
                                        ui.label(bold(dirs.join(", ")).size(15.5).color(c_white));
                                        ui.add_space(14.0);
                                    }
                                    let genres: Vec<&str> = arr(&p.meta["genres"]).iter().filter_map(Value::as_str).take(4).collect();
                                    if !genres.is_empty() {
                                        ui.label(bold("GENRES").size(11.5).color(c_dim));
                                        ui.add_space(4.0);
                                        ui.label(RichText::new(genres.join("  ·  ")).size(14.5).color(c_mid));
                                    }
                                }
                            }
                        });
                    });
                });
            if let Some(nx) = jump_ep {
                p.next = Some(nx);
                go_next = true;
            }
        }

        // menus (neutral obsidian Cinema glass panel, bottom right — for Audio / Subtitles / Speed / Keys)
        if show && p.pop != Pop::None && p.pop != Pop::XRay {
            let tr = tracks(&mpv);
            let subs: Vec<&Track> = tr.iter().filter(|t| t.kind == "sub").collect();
            let pop_h = 290.0;
            let pop_y = (rect.bottom() - pop_h - 190.0).max(rect.top() + 100.0);
            egui::Area::new(egui::Id::unique("pop")).fixed_pos(egui::pos2((rect.right() - 700.0).max(rect.left() + 24.0), pop_y)).order(egui::Order::Foreground).show(ctx, |ui| {
                egui::Frame::new().fill(Color32::from_rgba_unmultiplied(0x0E, 0x10, 0x16, 0xEE)).stroke(Stroke::new(1.0, Color32::from_white_alpha(24))).corner_radius(16.0).inner_margin(22.0).show(ui, |ui| {
                    ui.set_width(640.0); ui.set_height(pop_h);
                    let item = |ui: &mut egui::Ui, on: bool, t: &str, sub: &str| -> bool {
                        let r = egui::Frame::new().fill(if on { Color32::from_white_alpha(22) } else { Color32::TRANSPARENT }).corner_radius(10.0).inner_margin(egui::Margin::symmetric(12, 7)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(t).size(16.0).color(Color32::WHITE));
                            if !sub.is_empty() { ui.label(RichText::new(sub).size(12.0).color(Color32::from_gray(150))); }
                        }).response;
                        ui.interact(r.rect, ui.scope_id().with(t).with(sub).with(on), Sense::click()).clicked()
                    };
                    match p.pop {
                        Pop::Subs => { egui::ScrollArea::vertical().id_salt("subs").show(ui, |ui| ui.columns(3, |cols| {
                            let cur = mpv.get("sid").unwrap_or_default();
                            let cur_lang = subs.iter().find(|t| t.id.to_string() == cur).map(|t| t.lang.clone());
                            let sel = p.sub_lang.clone().or(cur_lang);
                            cols[0].label(bold("Subtitles Languages").size(17.0).color(Color32::WHITE));
                            if item(&mut cols[0], cur == "no", "OFF", "") { mpv.set("sid", "no"); p.sub_lang = None }
                            let mut langs: Vec<String> = vec![]; for t in &subs { if !langs.contains(&t.lang) { langs.push(t.lang.clone()) } }
                            let pref = SUB_PREF.lock().unwrap();
                            for l in &langs { if item(&mut cols[0], sel.as_deref() == Some(l) && cur != "no", l, "") { p.sub_lang = Some(l.clone()); if let Some(t) = pick_preferred_sub(&subs, l, &pref.0, &pref.1) { mpv.set("sid", &t.id.to_string()) } } }
                            cols[1].label(bold("Subtitles Variants").size(17.0).color(Color32::WHITE));
                            let mut shown: Vec<&Track> = subs.iter().copied().filter(|t| Some(&t.lang) == sel.as_ref()).collect();
                            // preferred provider first, then embedded, then each addon's tracks in the addon's own order (not download order)
                            shown.sort_by_key(|t| (!is_preferred_sub(t, &pref.0, &pref.1), t.external, sub_source(t, &pref.1).map_or(usize::MAX, |(i, _)| i)));
                            let mut ext = 0; for t in shown {
                                if t.external { ext += 1 }
                                let source = if t.external { sub_source(t, &pref.1).map_or("External", |(_, addon)| addon) } else { "Embedded" };
                                if item(&mut cols[1], t.selected, &if t.title.is_empty() { "Subtitles".to_string() } else if t.external { format!("{} {ext}", t.title) } else { t.title.clone() }, source) { mpv.set("sid", &t.id.to_string()) }
                            }
                            cols[2].label(bold("Subtitles Settings").size(17.0).color(Color32::WHITE));
                            for (name, prop, step, unit, scale) in [("Delay", "sub-delay", 0.1, "s", 1.0), ("Size", "sub-scale", 0.1, "%", 100.0), ("Vertical Position", "sub-pos", 1.0, "%", 1.0)] {
                                let v = mpv.num(prop).unwrap_or(0.0);
                                cols[2].label(RichText::new(name).size(13.0).color(Color32::from_gray(170)));
                                cols[2].horizontal(|ui| {
                                    if ui.add(egui::Button::new("−").min_size(vec2(34.0, 30.0)).corner_radius(15.0)).clicked() { mpv.set(prop, &format!("{:.2}", v - step)) }
                                    ui.label(RichText::new(format!("{:.*}{unit}", (step < 1.0 && scale == 1.0) as usize, v * scale)).size(15.0).color(Color32::WHITE));
                                    if ui.add(egui::Button::new("+").min_size(vec2(34.0, 30.0)).corner_radius(15.0)).clicked() { mpv.set(prop, &format!("{:.2}", v + step)) }
                                    if prop == "sub-delay" {
                                        if v.abs() > 0.01 && ui.add(egui::Button::new("0").min_size(vec2(30.0, 30.0)).corner_radius(15.0)).on_hover_text("Reset delay").clicked() { mpv.set(prop, "0") }
                                        ui.label(RichText::new("Z / X").size(12.0).color(Color32::from_gray(130)));
                                    }
                                });
                            }
                        })); }
                        Pop::Audio => { ui.label(bold("Audio").size(17.0).color(Color32::WHITE));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Sound").size(13.0).color(Color32::from_gray(170)));
                                for (idx, name) in [(0u8, "Cinema"), (1, "Night Mode"), (2, "Dialogue+")] {
                                    let active = p.audio_dsp == idx;
                                    let btn = egui::Button::new(RichText::new(name).size(13.0).color(if active { Color32::BLACK } else { Color32::WHITE }))
                                        .fill(if active { Color32::WHITE } else { Color32::from_white_alpha(28) })
                                        .min_size(vec2(0.0, 28.0)).corner_radius(14.0);
                                    if ui.add(btn).clicked() {
                                        p.audio_dsp = idx;
                                        let label = apply_audio_dsp(&mpv, idx);
                                        p.toast = Some((format!("Audio: {label}"), Instant::now()));
                                    }
                                }
                                ui.label(RichText::new("key N").size(12.0).color(Color32::from_gray(130)));
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let v = mpv.num("audio-delay").unwrap_or(0.0);
                                ui.label(RichText::new("Delay").size(13.0).color(Color32::from_gray(170)));
                                if ui.add(egui::Button::new("−").min_size(vec2(34.0, 30.0)).corner_radius(15.0)).clicked() { mpv.set("audio-delay", &format!("{:.2}", v - 0.1)) }
                                ui.label(RichText::new(format!("{v:+.1}s")).size(15.0).color(Color32::WHITE));
                                if ui.add(egui::Button::new("+").min_size(vec2(34.0, 30.0)).corner_radius(15.0)).clicked() { mpv.set("audio-delay", &format!("{:.2}", v + 0.1)) }
                                ui.label(RichText::new("keys [ and ]").size(12.0).color(Color32::from_gray(130)));
                            });
                            egui::ScrollArea::vertical().show(ui, |ui| {
                            for t in tr.iter().filter(|t| t.kind == "audio") {
                                let ch = match t.ch.as_str() { "" => String::new(), "1" => "Mono".into(), "2" => "2.0".into(), "6" => "5.1".into(), "8" => "7.1".into(), n => format!("{n}ch") };
                                let detail = [t.title.clone(), t.codec.to_uppercase(), ch, if t.default { "Default".into() } else { String::new() }].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
                                if item(ui, t.selected, &t.lang, &detail) { mpv.set("aid", &t.id.to_string()) }
                            }
                        }); }
                        Pop::XRay => {}
                        Pop::Keys => { ui.label(bold("Keyboard Shortcuts").size(17.0).color(Color32::WHITE)); ui.columns(2, |cols| {
                            for (n, (k, what)) in [("Space", "Play / pause"), ("← →", "Seek 10 s"), ("0–9", "Jump 0%–90%"), ("PgUp / PgDn", "Next / previous chapter"), ("↑ ↓", "Volume"), ("M", "Mute"), ("C", "Toggle subtitles"), ("B", "Cycle audio"), ("N", "Night Mode / Dialogue+"), ("I", "Universal X-Ray overlay"), ("F", "Fullscreen"), ("[  ]", "Audio delay −/+ 0.1 s"), ("Z  X", "Subtitle delay −/+ 0.5 s"), ("A", "Aspect: original, 16:9, 4:3, fill"), ("P", "Always on top"), ("S", "Screenshot to Pictures"), ("T", "Try transcoded"), ("H", "This list"), ("Esc", "Back")].into_iter().enumerate() {
                                cols[n % 2].horizontal(|ui| { ui.label(bold(k).size(14.0).color(pl().accent)); ui.label(RichText::new(what).size(14.0).color(Color32::WHITE)); });
                            }
                        }); }
                        _ => { ui.label(bold("Playback Speed").size(17.0).color(Color32::WHITE)); for sp in [0.5, 0.75, 1.0, 1.25, 1.5, 2.0] { if item(ui, mpv.num("speed") == Some(sp), &format!("{sp}x"), "") { mpv.set("speed", &sp.to_string()) } } }
                    }
                });
            });
        }

        if want_fix && p.fix.is_none() {
            if let Some(url) = p.src.clone() {
                let cell = Arc::new(Mutex::new(None));
                p.fix = Some(cell.clone());
                p.note = "Asking Real-Debrid for a transcoded stream…".into();
                let ctx = ctx.clone();
                thread::spawn(move || { *cell.lock().unwrap() = Some(core::rd_transcode(&url)); ctx.request_repaint() });
            }
        }
        let fixed = p.fix.as_ref().and_then(|cell| cell.lock().unwrap().take());
        match fixed {
            Some(Ok(url)) => { // reopen at the same spot; the new stream is not a Real-Debrid link, so a second failure just reports it
                mpv.set("start", &(p.time as u64).to_string());
                mpv.cmd(&["loadfile", &url]);
                (p.fix, p.src, p.started, p.note) = (None, None, false, String::new());
            }
            Some(Err(e)) => { p.fix = None; p.note = format!("Transcode failed: {e}") }
            None => {}
        }
        if toggle { mpv.cmd(&["cycle", "pause"]) }
        if top {
            self.on_top = !self.on_top;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal }));
            p.toast = Some((format!("Always on top: {}", if self.on_top { "on" } else { "off" }), Instant::now()));
        }
        if fs { self.fullscreen = !self.fullscreen; ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen)) }
        let eof = mpv.flag("eof-reached");
        if (back || go_next || eof) && !p.closing { // save, then let the GL callback free the render context before mpv is destroyed
            p.closing = true;
            p.advance = !back && p.next.is_some() && (go_next || p.auto); // next button, or the episode ended on its own
            if let Some(target) = &p.progress {
                let time = if p.advance && p.nx_at.is_some() { p.time.max(p.dur * 0.95) } else { p.time }; // left from the credits: counts as watched
                core::save_progress(&self.st, &target.id, &target.video, time, p.dur);
                if !matches!(p.scrob, "" | "stop") { core::scrobble(&self.st, &target.typ, &target.video, "stop", time, p.dur) }
            }
            mpv.request_stop();
        }
        if p.closing && mpv.freed() {
            crate::torrent::stop_active_async();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title("MewtFlick".into()));
            if self.fullscreen { self.fullscreen = false; ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false)) }
            if self.on_top { self.on_top = false; ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal)) }
            if p.progress.is_some() {
                self.lib_at = Instant::now() - Duration::from_secs(10); // pick up the new progress at once
                self.library = Some(job(ctx, &self.st, "/api/library", &[], None)); // Home's resume cards read this
            }
            if p.advance { self.after = p.next.take() }
        } else { self.player = Some(p) }
    }


    // "4K" / "1080p" / "720p" / "SD", read from the stream's name and title text
    fn quality(x: &Value) -> &'static str {
        let t = format!("{} {}", s(x, "name"), s(x, "title")).to_lowercase();
        if t.contains("2160") || t.contains("4k") { "4K" } else if t.contains("1080") { "1080p" } else if t.contains("720") { "720p" } else { "SD" }
    }

    fn movie_details(&self, ui: &mut egui::Ui, act: &mut Act, m: &Value) {
        ui.scope(|ui| {
        let width = ui.available_width();
        title_art(ui, m, vec2(width.min(340.0), 130.0), if width > 500.0 { 40.0 } else { 30.0 });
        ui.add_space(4.0);
        let genre_list: Vec<&str> = (if m["genres"].is_array() { arr(&m["genres"]) } else { arr(&m["genre"]) }).iter().filter_map(|v| v.as_str()).collect();
        let info = [s(m, "releaseInfo"), s(m, "runtime"), &rating_text(m)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("   ·   ");
        if !info.is_empty() { ui.add(egui::Label::new(bold(info).color(glass(0.82)).size(13.5)).wrap()); }
        if !genre_list.is_empty() {
            let typ = if s(m, "type") == "series" { "series" } else { "movie" };
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for g in genre_list.iter().take(5) {
                    let gid = genre_id_for(g, typ);
                    let w = ui.painter().layout_no_wrap((*g).into(), FontId::proportional(12.0), pl().text).size().x;
                    let (r, resp) = ui.allocate_exact_size(vec2(w + 22.0, 26.0), Sense::click());
                    let clickable = !gid.is_empty();
                    let resp = if clickable { resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Browse {g}")) } else { resp };
                    let pressed = clickable && resp.is_pointer_button_down_on();
                    let hot = clickable && resp.hovered();
                    let (fill, stroke, ink) = if pressed { (pl().text, Stroke::NONE, pl().bg) }
                        else if hot { (glass(0.14), Stroke::new(1.0, glass(0.22)), pl().text) }
                        else { (glass(0.07), Stroke::NONE, glass(0.82)) };
                    ui.painter().rect(r, 13.0, fill, stroke, StrokeKind::Inside);
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, *g, FontId::proportional(12.0), ink);
                    if clickable && resp.clicked() {
                        act.go = Some(View::Collection(format!("{g} {}", if typ == "series" { "series" } else { "movies" }), typ.into(), gid.into(), String::new()));
                    }
                }
            });
        }
        if !s(m, "tagline").is_empty() { ui.label(RichText::new(s(m, "tagline")).italics().color(pl().weak)); }
        if !s(m, "description").is_empty() { ui.add(egui::Label::new(RichText::new(s(m, "description")).color(glass(0.88)).size(15.0)).wrap()); }
        ui.add_space(12.0);
        let streams = self.streams.as_ref().and_then(|(_, _, j)| peek(&Some(j.clone())));
        let p2p = core::p2p_enabled(&self.st);
        let best = streams.as_ref().and_then(|r| r.as_ref().ok()).and_then(|l| Self::best_stream(l, p2p));
        let saved = arr(&self.mylist_last["list"]).iter().any(|item| s(item, "id") == s(m, "id"));
        let list_answer = peek(&self.mylist); // only an error stays here: an answer is taken over at once
        let list_busy = self.mylist.is_some() && list_answer.is_none();
        ui.horizontal_wrapped(|ui| {
            if s(m, "type") == "movie" {
            let text = if streams.is_none() { "Loading sources…" } else if best.is_some() { "PLAY" } else { "No source available" };
            if play_btn(ui, text, best.is_some()).on_hover_text("Plays the best source").clicked() {
                act.play = best.map(|x| (x.clone(), m.clone()));
            }
            }
            let trailer = trailer_id(m);
            if glass_btn(ui, "Trailer", trailer.is_some()).on_disabled_hover_text("No trailer available").clicked() {
                act.trailer = trailer.map(|id| (id.to_owned(), s(m, "name").to_owned()));
            }
            if !s(m, "id").starts_with("livetv:game:") { // live games stay out of the library
            let text = if list_busy { "Updating My List…" } else if saved { "✓ My List" } else { "+ My List" };
            if glass_btn(ui, text, !list_busy && !self.mylist_last.is_null()).clicked() {
                act.list = Some(if saved { json!({ "remove": m["id"] }) } else { json!({ "add": m }) });
            }
            if peek(&self.library).and_then(|r| r.ok()).is_some_and(|lib| lib[s(m, "id")].is_object()) {
                if glass_btn(ui, "✕ Remove progress", true).clicked() { act.remove = Some(s(m, "id").to_string()) }
            }
            }
        });
        if let Some(Err(error)) = list_answer { ui.colored_label(pl().warn, error); }
        ui.add_space(18.0);
        let cast = arr(&m["cast"]);
        if !cast.is_empty() {
            ui.label(bold("Cast").size(18.0));
            hscroll("detail_cast").show(ui, |ui| {
                ui.horizontal_top(|ui| for person in cast {
                    let name = person.as_str().unwrap_or_else(|| s(person, "name"));
                    if name.is_empty() { continue }
                    let cresp = ui.vertical(|ui| {
                        ui.set_width(88.0);
                        let portrait = ["portrait", "photo", "image", "profile"].iter().map(|key| s(person, key)).find(|url| url.starts_with("https://") || url.starts_with("http://"));
                        if let Some(url) = portrait {
                            ui.add(egui::Image::new(url).maintain_aspect_ratio(true).fit_to_exact_size(vec2(72.0, 96.0)).corner_radius(8.0));
                        } else {
                            let initials: String = name.split_whitespace().filter_map(|part| part.chars().next()).take(2).flat_map(char::to_uppercase).collect();
                            let (rect, _) = ui.allocate_exact_size(vec2(72.0, 96.0), Sense::hover());
                            ui.painter().rect_filled(rect, 8.0, pl().raise);
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, initials, FontId::proportional(24.0), pl().weak);
                        }
                        ui.add(egui::Label::new(RichText::new(name).size(13.0)).wrap());
                    }).response;
                    if ui.interact(cresp.rect, ui.scope_id().with(("cast", name)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Search {name}")).clicked() {
                        act.go = Some(View::Search(name.to_string()));
                    }
                });
            });
            ui.add_space(16.0);
        }
        let facts: Vec<(&str, String)> = [("Director", &m["director"]), ("Creator", &m["creator"]), ("Language", &m["language"]), ("Released", &m["released"])].into_iter().map(|(label, value)| {
            let text = if value.is_array() { join(value) } else { value.as_str().unwrap_or("").to_owned() };
            (label, if label == "Released" { text.split('T').next().unwrap_or("").to_owned() } else { text })
        }).filter(|(_, text)| !text.is_empty()).collect();
        if !facts.is_empty() {
            let (fill, stroke) = if pl().light { (Color32::from_white_alpha(175), Stroke::new(1.0, pl().line)) } else { (Color32::from_white_alpha(9), Stroke::NONE) };
            egui::Frame::new().fill(fill).stroke(stroke).corner_radius(18.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, (label, text)) in facts.iter().enumerate() {
                    row(ui, i == 0, |ui| ui.horizontal_wrapped(|ui| {
                        ui.add_sized(vec2(80.0, 16.0), egui::Label::new(RichText::new(*label).color(pl().weak).size(13.0)).halign(egui::Align::Min));
                        if matches!(*label, "Director" | "Creator") {
                            for (j, person) in text.split(',').map(str::trim).filter(|s| !s.is_empty()).enumerate() {
                                if j > 0 { ui.label(RichText::new("·").color(pl().weak).size(13.0)); }
                                if ui.add(egui::Label::new(bold(person).size(13.5)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Search {person}")).clicked() {
                                    act.go = Some(View::Search(person.to_string()));
                                }
                            }
                        } else {
                            ui.add(egui::Label::new(bold(text.as_str()).size(13.5)).wrap());
                        }
                    }));
                }
            });
        }
        });
    }

    // "More like this": TMDB's related titles under the details, one poster row (left out when TMDB has none or no key is set)
    fn more_like(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, act: &mut Act, typ: &str, id: &str, lib: &Value) {
        if !core::valid_tmdb_id(typ, id) { return }
        if self.similar.as_ref().is_none_or(|x| x.0 != id) { self.similar = Some((id.into(), job(ctx, &self.st, "/api/similar", &[("type", typ), ("id", id)], None))) }
        let Some(Ok(v)) = peek(&self.similar.as_ref().map(|x| x.1.clone())) else { return };
        if arr(&v).is_empty() { return }
        ui.add_space(24.0);
        Self::heading(ui, "More like this", None, 0);
        hscroll(("similar", id)).show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, act, arr(&v), lib, false)); });
        ui.add_space(16.0);
    }

    fn movie_sources(&mut self, ui: &mut egui::Ui, m: &Value) {
        let (fill, stroke) = if pl().light { (pl().panel.gamma_multiply(0.96), Stroke::new(1.0, pl().line)) } else { (Color32::from_white_alpha(10), Stroke::NONE) };
        egui::Frame::new().fill(fill).stroke(stroke).corner_radius(20.0).inner_margin(18.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold("Sources").size(20.0));
            if let Some((vid, label, j)) = self.streams.clone() {
                Self::msg(ui, &peek(&Some(j)), |ui, list| self.stream_rows(ui, list, m, "movie", &vid, &label));
            }
        });
    }

    fn best_stream(list: &Value, p2p: bool) -> Option<&Value> {
        let direct = || arr(list).iter().filter(|x| !s(x, "url").is_empty());
        direct().find(|x| Self::cached(x))
            .or_else(|| direct().next())
            .or_else(|| if p2p { arr(list).iter().find(|x| s(x, "url").is_empty() && !s(x, "infoHash").is_empty()) } else { None })
    }

    // right-hand drawer of the details page: quality chips, then playable stream rows (cached "RD+" first, row 0 = "Best"),
    // followed by clickable external links (e.g. WatchHub) and a clear notice if torrent-only sources were hidden
    fn stream_rows(&mut self, ui: &mut egui::Ui, list: &Value, m: &Value, typ: &str, vid: &str, label: &str) {
        let p2p = core::p2p_enabled(&self.st);
        let mut playable: Vec<&Value> = arr(list).iter().filter(|x| !s(x, "url").is_empty() || (p2p && !s(x, "infoHash").is_empty())).collect();
        let external: Vec<&Value> = arr(list).iter().filter(|x| {
            s(x, "url").is_empty() && { let u = s(x, "externalUrl"); u.starts_with("https://") || u.starts_with("http://") }
        }).collect();
        let hidden_torrents = if p2p { 0 } else { arr(list).iter().filter(|x| s(x, "url").is_empty() && !s(x, "infoHash").is_empty()).count() };
        playable.sort_by_key(|x| {
            if !s(x, "url").is_empty() {
                let n = s(x, "name");
                if n.starts_with('[') && n.find("+]").is_some_and(|p| p < 6) { 0 } else { 1 }
            } else { 2 }
        }); // stable: cached debrid first, then direct HTTP, then P2P torrents
        if !playable.is_empty() {
            ui.horizontal_wrapped(|ui| for (q, name) in [("", "All"), ("4K", "4K"), ("1080p", "1080p"), ("720p", "720p")] {
                let on = self.quality == q;
                if ui.add(egui::Button::new(bold(name).color(if on { pl().bg } else { pl().text })).fill(if on { pl().text } else { pl().raise }).corner_radius(18.0).min_size(vec2(0.0, 32.0))).clicked() { self.quality = q }
            });
            let shown: Vec<&Value> = playable.iter().copied().filter(|x| self.quality.is_empty() || Self::quality(x) == self.quality).collect();
            if shown.is_empty() {
                ui.label(RichText::new(format!("No {} streams available.", self.quality)).color(pl().weak));
            }
            for (i, x) in shown.into_iter().enumerate() {
                let n = s(x, "name");
                let is_p2p = s(x, "url").is_empty() && !s(x, "infoHash").is_empty();
                let cached = !is_p2p && n.starts_with('[') && n.find("+]").is_some_and(|p| p < 6);
                let r = egui::Frame::new().fill(pl().raise).corner_radius(12.0).inner_margin(12.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(bold(Self::quality(x)).size(16.0));
                        if is_p2p {
                            ui.label(RichText::new("P2P").color(pl().warn).size(12.0));
                        } else {
                            ui.label(RichText::new(if cached { "Cached" } else { "Downloads first" }).color(if cached { pl().green } else { pl().warn }).size(12.0));
                        }
                        ui.label(RichText::new(s(x, "addonName")).color(pl().weak).size(12.0));
                        if i == 0 { ui.label(RichText::new("Best").color(pl().accent).size(12.0)); }
                    });
                    let t = if !s(x, "title").is_empty() { s(x, "title") } else { s(x, "description") };
                    ui.label(RichText::new(if t.is_empty() { n.replace('\n', " ") } else { t.to_string() }).color(pl().weak).size(12.0));
                }).response;
                let click = ui.interact(r.rect, ui.scope_id().with(("stream", r.rect.min.y as i32)), Sense::click());
                if click.hovered() || i == 0 { ui.painter().rect_stroke(r.rect, 12.0, Stroke::new(if click.hovered() { 2.0 } else { 1.0 }, pl().accent), StrokeKind::Inside); }
                if click.clicked() { self.play(x, m, typ, vid, label) }
            }
        }
        if !external.is_empty() {
            if !playable.is_empty() { ui.add_space(10.0); }
            ui.label(RichText::new("Watch externally").color(pl().weak).size(12.5));
            for (i, x) in external.iter().enumerate() {
                let ext_url = s(x, "externalUrl");
                let heading = {
                    let n = s(x, "name").replace('\n', " ");
                    if !n.trim().is_empty() { n } else { s(x, "addonName").to_string() }
                };
                let desc = if !s(x, "title").is_empty() { s(x, "title") } else { s(x, "description") };
                let r = egui::Frame::new().fill(pl().raise).corner_radius(12.0).inner_margin(12.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(bold(&heading).size(14.5));
                        ui.label(RichText::new("Opens in browser ↗").color(pl().accent).size(12.0));
                        if !s(x, "addonName").is_empty() && s(x, "addonName") != heading {
                            ui.label(RichText::new(s(x, "addonName")).color(pl().weak).size(12.0));
                        }
                    });
                    if !desc.is_empty() { ui.label(RichText::new(desc).color(pl().weak).size(12.0)); }
                }).response;
                let click = ui.interact(r.rect, ui.scope_id().with(("ext_stream", i, r.rect.min.y as i32)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                if click.hovered() { ui.painter().rect_stroke(r.rect, 12.0, Stroke::new(1.5, pl().accent), StrokeKind::Inside); }
                if click.clicked() { ui.ctx().open_url(egui::OpenUrl::new_tab(ext_url)); }
            }
        }
        if hidden_torrents > 0 {
            if !playable.is_empty() || !external.is_empty() { ui.add_space(8.0); }
            let noun = if hidden_torrents == 1 { "source" } else { "sources" };
            let msg = format!("{hidden_torrents} P2P torrent {noun} hidden — add a Real-Debrid key in Settings → Accounts, or enable P2P torrent streaming in Settings → Playback.");
            ui.add(egui::Label::new(RichText::new(msg).color(pl().weak).size(12.5)).wrap());
            if ui.add(egui::Button::new(bold("Enable P2P streaming").color(pl().text)).fill(pl().raise).corner_radius(16.0).min_size(vec2(0.0, 30.0))).clicked() {
                self.p2p_settings = Some(job(ui.ctx(), &self.st, "/api/settings/p2p", &[], Some(json!({ "on": true }))));
            }
        } else if playable.is_empty() && external.is_empty() {
            ui.add(egui::Label::new(RichText::new("No streams found. Add a Real-Debrid key in Settings → Accounts, or install a stream addon on the Addons page.").color(pl().weak)).wrap());
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        if self.player.is_none() {
            if let Some(n) = self.after.take() { self.play_next(n) }
            let st_now = self.status.lock().unwrap().clone();
            if st_now == "Opening player…" || st_now == "Connecting to P2P peers…" { ctx.request_repaint_after(std::time::Duration::from_millis(100)) } // the play thread can't wake egui itself
            let ready = self.pending.lock().unwrap().take();
            if let Some((mpv, title, progress, next, meta)) = ready {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("MewtFlick — {title}")));
                self.player = Some(Player { next, advance: false, mpv, progress, title, meta, time: 0.0, dur: 0.0, saved: Instant::now(), moved: Instant::now(), pop: Pop::None, sub_lang: None, scrub: None, closing: false, src: None, started: false, fix: None, note: String::new(), toast: None, aspect: 0, audio_dsp: 0, paused_at: None, xray_dismissed: false, auto: core::auto_next(&self.st), nx_off: false, nx_at: None, scrob: "" });
            }
        }
        if self.player.is_some() { self.player_ui(root, ctx); return }
        let mut act = Act::default();
        if self.pin.is_none() && !self.prof_gate {
            let wants_kb = ctx.egui_wants_keyboard_input();
            ctx.input(|i| {
                if !wants_kb && (i.key_pressed(egui::Key::Slash) || (i.modifiers.command && i.key_pressed(egui::Key::K))) {
                    self.focus_search = true;
                } else if (!wants_kb && i.key_pressed(egui::Key::Escape)) || i.pointer.button_pressed(egui::PointerButton::Extra1) {
                    if self.me_open.is_some() { self.me_open = None }
                    else if self.recent_open.is_some() { self.recent_open = None }
                    else if self.inspect.is_some() { self.inspect = None }
                    else if !matches!(self.view, View::Home | View::Profiles) { act.go = Some(View::Home) }
                }
            });
        }
        let mut install: Option<String> = None;
        let mut open_cfg: Option<String> = None;
        let mut share: Option<String> = None;
        let mut replace: Option<(u64, String)> = None;
        if matches!(self.view, View::Detail(..) | View::Home) { // Home too: the TV sync writes the library in the background and Home's resume cards read it
            ctx.request_repaint_after(std::time::Duration::from_secs(5));
            if let Some(j) = self.lib_poll.clone() { if let Some(r) = peek(&Some(j.clone())) { if r.is_ok() { self.library = Some(j) } self.lib_poll = None } }
            if peek(&self.updates).is_some() && self.updates_at.elapsed() > std::time::Duration::from_secs(30 * 60) { self.updates = None } // the dot blinks off for a moment while the new check runs
            if self.updates.is_none() { self.updates_at = std::time::Instant::now(); self.updates = Some(job(ctx, &self.st, "/api/updates", &[], None)) }
            if self.lib_poll.is_none() && self.lib_at.elapsed() > std::time::Duration::from_secs(5) { self.lib_at = std::time::Instant::now(); self.lib_poll = Some(job(ctx, &self.st, "/api/library", &[], None)) }
        }
        let lib = peek(&self.library).and_then(|r| r.ok()).unwrap_or(Value::Null);
        if let Some(Ok(v)) = peek(&self.mylist) { self.mylist_last = v; self.mylist = None }

        root.painter().rect_filled(root.max_rect(), 0.0, pl().bg);
        let shown = std::mem::take(&mut self.back); // last frame's picture: the page below names it again if it is still wanted
        if !is_boreal() && !is_harbor() {
            if let Some((art, dim)) = &shown { backdrop(root, art, *dim) }
        }
        if is_boreal() {
            self.boreal_sidebar(root, &mut act);
            self.boreal_inspect_sheet(root, &mut act);
            egui::Panel::top("boreal_top").show_separator_line(true)
                .frame(egui::Frame::new().fill(pl().panel.gamma_multiply(0.88)).inner_margin(egui::Margin::symmetric(24, 10)))
                .show(root, |ui| self.boreal_header(ui, ctx, &mut act, &mut install));
        } else if is_harbor() {
            egui::Panel::top("harbor_top").show_separator_line(true)
                .frame(egui::Frame::new().fill(pl().bg).inner_margin(egui::Margin::symmetric(24, 10)))
                .show(root, |ui| self.harbor_nav(ui, ctx, &mut act, &mut install));
        } else {
            egui::Panel::top("top").show_separator_line(false).frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(24, 14))).show(root, |ui| self.nav(ui, ctx, &mut act, &mut install));
        }
        self.notice(ctx);

        let side = (root.max_rect().width() * 0.04).clamp(24.0, 90.0) as i8;
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(0)).show(root, |ui| {
            let panel = ui.max_rect();
            let mut scroll = egui::ScrollArea::vertical().auto_shrink(false);
            if std::mem::take(&mut self.to_top) { scroll = scroll.vertical_scroll_offset(0.0) }
            // the margin is inside the scroll area, so its bar runs along the window edge and not over the page
            let scrolled = scroll.show(ui, |ui| egui::Frame::new().inner_margin(egui::Margin::symmetric(side, 0)).show(ui, |ui| { match self.view.clone() {
                View::Profiles => self.who(ui, ctx),
                View::Home => {
                    let cont: Vec<Value> = arr(&lib).iter().filter(|i| !s(i, "lastVideo").is_empty() && i["progress"][s(i, "lastVideo")]["watched"] != true).cloned().collect();
                    let tier = self.effective_tier();
                    ui.add_space(6.0);
                    if !self.cowatch.is_empty() {
                        let names: Vec<String> = arr(&self.prof_list["profiles"]).iter().filter(|p| self.cowatch.iter().any(|id| id == s(p, "id"))).map(|p| s(p, "name").to_string()).collect();
                        let tier_lbl = match tier { "kids" => "Kids", "teen" => "Teen", _ => "Adult" };
                        let mut end_cw = false;
                        egui::Frame::new().fill(Color32::from_white_alpha(12)).corner_radius(16.0).inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(bold(format!("Watching with {}", names.join(", "))).size(13.5));
                                ui.label(RichText::new(format!("· {tier_lbl} safe ceiling")).color(pl().weak).size(13.0));
                                ui.add_space(8.0);
                                if pill(ui, if self.cowatch_hide_seen { "Hiding watched ✓" } else { "Show watched" }, self.cowatch_hide_seen, 12.5) {
                                    self.cowatch_hide_seen = !self.cowatch_hide_seen;
                                }
                                if ui.add(plain_btn("End co-watch")).clicked() { end_cw = true; }
                            });
                        });
                        if end_cw { self.clear_cowatch(); }
                        ui.add_space(8.0);
                    }
                    let cats = peek(&self.catalogs);
                    let mut featured = if let Some(Ok(c)) = &cats {
                        if let Some(mix) = &self.feature_mix { mix.clone() } else {
                            let mut ready = Vec::new();
                            let mut pending = false;
                            for (i, catalog) in arr(c).iter().enumerate().filter(|(_, c)| s(c, "type") == "movie") {
                                match peek(&Some(self.row(ctx, catalog, i))) {
                                    Some(Ok(metas)) => ready.push((catalog.clone(), metas)),
                                    Some(Err(_)) => {},
                                    None => pending = true,
                                }
                            }
                            let mix = banner_mix(&ready, &self.feature_random);
                            if !pending { self.feature_mix = Some(mix.clone()) }
                            mix
                        }
                    } else { Vec::new() };
                    // On Kids/Teen profiles, adult Cinemeta catalogues can filter down to empty — seed Hero from the tier's movie row.
                    if featured.is_empty() && tier != "adult" {
                        let hero_key = if tier == "kids" { "kids_movies" } else { "teen_movies" };
                        if let Some(Ok(res)) = peek(&self.trend_rows.get(hero_key).cloned()) {
                            featured = arr(&res["items"]).iter().take(5).cloned().collect();
                        }
                    }
                    if !featured.is_empty() {
                        self.featured = self.featured.min(featured.len().saturating_sub(1));
                        if let Some(m) = featured.get(self.featured) {
                            if self.hero.as_ref().is_none_or(|h| h.0 != s(m, "id")) {
                                self.hero = Some((s(m, "id").into(), job(ctx, &self.st, "/api/streams", &[("type", "movie"), ("id", s(m, "id"))], None)));
                            }
                            let list = peek(&self.hero.as_ref().map(|h| h.1.clone())).and_then(|r| r.ok());
                            let p2p = core::p2p_enabled(&self.st);
                            let best = list.as_ref().and_then(|l| Self::best_stream(l, p2p));
                            let mut backdrop = s(m, "background").to_string();
                            if !backdrop.starts_with("http") && core::valid_tmdb_id("movie", s(m, "id")) {
                                if self.hero_art.as_ref().is_none_or(|h| h.0 != s(m, "id")) {
                                    self.hero_art = Some((s(m, "id").into(), job(ctx, &self.st, "/api/tmdb", &[("type", "movie"), ("id", s(m, "id"))], None)));
                                }
                                backdrop = peek(&self.hero_art.as_ref().map(|h| h.1.clone())).and_then(|r| r.ok()).map(|v| s(&v, "background").to_string()).unwrap_or_default();
                            }
                            if is_boreal() {
                                Self::hero_boreal(ui, &mut act, &featured, &mut self.featured, best, &backdrop);
                                ui.add_space(14.0);
                            } else if is_harbor() {
                                Self::hero_harbor(ui, &mut act, &featured, &mut self.featured, best, &backdrop);
                                ui.add_space(14.0);
                            } else {
                                self.back = Some((if backdrop.starts_with("http") { backdrop } else { s(m, "poster").to_string() }, 0.0));
                                Self::hero(ui, &mut act, &featured, &mut self.featured, best, (panel.height() - 180.0).max(310.0));
                            }
                        }
                    }
                    let cinema = !is_boreal() && !is_harbor();
                    let cat_list = cats.as_ref().and_then(|r| r.as_ref().ok()).map_or(&[][..], arr);
                    if !cinema { Self::provider_tiles(ui, &mut act, cat_list); }
                    if !cont.is_empty() {
                        ui.add_space(if cinema { 6.0 } else { 14.0 });
                        Self::heading(ui, "Continue Watching", None, 0);
                        hscroll("cont").show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, &mut act, &cont, &lib, true)); });
                    }
                    if cinema && !available_providers(cat_list).is_empty() {
                        ui.add_space(14.0);
                        Self::provider_tiles(ui, &mut act, cat_list);
                    }
                    let watchlist = self.server_row("/api/trakt/watchlist");
                    if !arr(&watchlist).is_empty() {
                        ui.add_space(14.0);
                        Self::heading(ui, "Your Trakt watchlist", None, 0);
                        hscroll("watchlist").show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, &mut act, arr(&watchlist), &lib, false)); });
                    }
                    if tier == "kids" || tier == "teen" {
                        let defs: &[(&str, &str, &str, &str, &str)] = if tier == "kids" {
                            &[
                                ("kids_movies", "Top Kids Movies", "movie", "10751", ""),
                                ("kids_series", "Kids & Animated Series", "series", "16", ""),
                                ("kids_anim", "Animated Movies", "movie", "16", ""),
                                ("kids_disney", "On Disney+", "movie", "", "337"),
                            ]
                        } else {
                            &[
                                ("teen_movies", "Top Teen Movies", "movie", "", ""),
                                ("teen_series", "Top Teen Series", "series", "", ""),
                                ("teen_action", "Action & Adventure", "movie", "28", ""),
                                ("teen_scifi", "Sci-Fi & Fantasy", "series", "10765", ""),
                            ]
                        };
                        let mut any_shown = false;
                        let mut any_pending = false;
                        let mut using_addon_fallback = false;
                        for (idx, (key, title, ty, genre, prov)) in defs.iter().enumerate() {
                            let j = self.trend_rows.entry((*key).to_string()).or_insert_with(|| {
                                job(ctx, &self.st, "/api/trending", &[("type", ty), ("genre", genre), ("provider", prov)], None)
                            }).clone();
                            match peek(&Some(j)) {
                                Some(Ok(res)) if !arr(&res["items"]).is_empty() => {
                                    any_shown = true;
                                    if s(&res, "source") == "addon" { using_addon_fallback = true; }
                                    ui.add_space(14.0);
                                    Self::heading(ui, title, None, 0);
                                    let filtered: Vec<Value> = if !self.cowatch.is_empty() && self.cowatch_hide_seen {
                                        arr(&res["items"]).iter().filter(|m| !self.cowatch_seen.contains(s(m, "id"))).cloned().collect()
                                    } else {
                                        arr(&res["items"]).to_vec()
                                    };
                                    hscroll(("tier_row", *key)).show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            if idx < 2 { Self::top_ten(ui, &mut act, &filtered, &lib) }
                                            else { Self::cards(ui, &mut act, &filtered, &lib, false) }
                                        });
                                    });
                                }
                                Some(_) => {}
                                None => { any_pending = true; }
                            }
                        }
                        if any_pending && !any_shown {
                            ui.add_space(20.0);
                            ui.spinner();
                        } else if !any_pending && !any_shown {
                            ui.add_space(24.0);
                            egui::Frame::new().fill(Color32::from_white_alpha(9)).corner_radius(16.0).inner_margin(18.0).show(ui, |ui| {
                                ui.label(bold("Add a TMDB API key to enable Kids & Teen catalogues").size(15.0));
                                ui.add_space(4.0);
                                ui.label(RichText::new("Kids and Teen profiles verify official age ratings through TMDB and hide unrated titles for safety. Switch to Admin → Settings → Accounts and add a free TMDB v3 API key.").color(pl().weak).size(13.0));
                            });
                        } else if using_addon_fallback {
                            ui.add_space(18.0);
                            egui::Frame::new().fill(Color32::from_white_alpha(7)).corner_radius(14.0).inner_margin(14.0).show(ui, |ui| {
                                ui.label(RichText::new("Showing genre-filtered catalogues (no TMDB key). Add a free TMDB API key in Admin → Settings → Accounts for official PG / PG-13 rating verification and more rows.").color(pl().weak).size(12.5));
                            });
                        }
                    } else {
                        let mut top10_shown = [false; 2];
                        for (ti, (ty, title)) in [("movie", "Top 10 Movies"), ("series", "Top 10 Series")].into_iter().enumerate() { // Cinemeta's popular list, as on the TV
                            let Some(Ok(cv)) = &cats else { continue };
                            let Some((i, c)) = arr(cv).iter().enumerate().find(|(_, c)| s(c, "id") == "top" && s(c, "type") == ty && s(c, "addonName").to_ascii_lowercase().contains("cinemeta")) else { continue };
                            let Some(Ok(metas)) = peek(&Some(self.row(ctx, c, i))) else { continue };
                            if arr(&metas).is_empty() { continue }
                            top10_shown[ti] = true;
                            ui.add_space(14.0);
                            Self::heading(ui, title, None, 0);
                            hscroll(("top10", ty)).show(ui, |ui| { ui.horizontal(|ui| Self::top_ten(ui, &mut act, arr(&metas), &lib)); });
                        }
                        for (ti, ty) in ["movie", "series"].into_iter().enumerate() {
                            let j = self.trend_rows.entry(ty.to_string()).or_insert_with(|| job(ctx, &self.st, "/api/trending", &[("type", ty)], None)).clone();
                            match peek(&Some(j)) {
                                Some(Ok(res)) if !arr(&res["items"]).is_empty() && s(&res, "source") != "addon" => {
                                    ui.add_space(14.0);
                                    Self::heading(ui, if ty == "movie" { "Trending Movies This Week" } else { "Trending Series This Week" }, None, 0);
                                    hscroll(("trend", ty)).show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, &mut act, arr(&res["items"]), &lib, false)); });
                                }
                                Some(_) if !top10_shown[ti] => Self::msg(ui, &cats, |ui, cats| { // no TMDB key (or TMDB is down): fall back only if Top 10 isn't already showing this catalogue
                                    if let Some((i, c)) = arr(cats).iter().enumerate().find(|(_, c)| s(c, "type") == ty) {
                                        ui.add_space(14.0);
                                        Self::heading(ui, &catalog_label(c), Some(&mut act), i);
                                        let j = self.row(ctx, c, i);
                                        Self::msg(ui, &j.lock().unwrap().clone(), |ui, metas| {
                                            hscroll(i).show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, &mut act, arr(metas), &lib, false)); });
                                        });
                                    }
                                }),
                                Some(_) => {}
                                None => { ui.add_space(14.0); ui.spinner(); }
                            }
                        }
                    }
                    for rail in arr(&self.server_row("/api/rails")["rails"]).iter().filter(|r| !arr(&r["items"]).is_empty()) {
                        ui.add_space(14.0);
                        Self::heading(ui, &format!("New & popular on {}", s(rail, "name")), None, 0);
                        hscroll(("rail", s(rail, "name"))).show(ui, |ui| { ui.horizontal(|ui| Self::cards(ui, &mut act, arr(&rail["items"]), &lib, false)); });
                    }
                    ui.add_space(24.0);
                }
                View::Discover => {
                    let cats = peek(&self.catalogs);
                    let anime_addon = match &cats {
                        Some(Ok(cv)) => arr(cv).iter().find(|c| s(c, "type") == "anime" || s(c, "addonName").to_lowercase().contains("kitsu")).and_then(|c| c["addon"].as_u64()).map(|a| a as usize),
                        _ => None,
                    };
                    if self.browse_type == "anime" && anime_addon.is_none() {
                        self.browse_type = "movie";
                        self.browse_job = None;
                    }
                    let hide_horror = s(&self.me(), "ageTier") == "kids";
                    if hide_horror && self.browse_genre == "Horror" {
                        self.browse_genre.clear();
                        self.browse_page = 1;
                        self.browse_job = None;
                    }
                    let mut refetch = false;
                    ui.add_space(8.0);

                    // Row 1: Mode switcher (Discover | Catalogues) + Type switcher / Catalogue picker + Service & Sort
                    ui.horizontal(|ui| {
                        // Discover | Catalogues segmented control
                        egui::Frame::new().fill(glass(0.05)).corner_radius(20.0).inner_margin(3.0).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for (idx, label) in [(0usize, "Discover"), (1, "Catalogues")] {
                                if pill(ui, label, self.browse_mode == idx, 14.0) && self.browse_mode != idx {
                                    self.browse_mode = idx;
                                    if idx == 0 && self.browse_job.is_none() { refetch = true }
                                }
                            }
                        });

                        if self.browse_mode == 0 {
                            ui.add_space(6.0);
                            // Movies | Series | (Anime) segmented control
                            egui::Frame::new().fill(glass(0.05)).corner_radius(20.0).inner_margin(3.0).show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                let mut types: Vec<(&str, &'static str)> = vec![("Movies", "movie"), ("Series", "series")];
                                if anime_addon.is_some() { types.push(("Anime", "anime")) }
                                for (label, typ) in types {
                                    if pill(ui, label, self.browse_type == typ, 14.0) && self.browse_type != typ {
                                        self.browse_type = typ;
                                        if typ != "anime" {
                                            if !self.browse_genre.is_empty() && genre_id_for(&self.browse_genre, typ).is_empty() {
                                                self.browse_genre.clear();
                                            }
                                            if typ != "movie" && self.browse_sort == "boxoffice" {
                                                self.browse_sort.clear();
                                            }
                                        }
                                        self.browse_page = 1;
                                        self.browse_anime_step = 0;
                                        refetch = true;
                                    }
                                }
                            });

                            if self.browse_type == "anime" {
                                if let (Some(addon), Some(Ok(cv))) = (anime_addon, &cats) {
                                    let list: Vec<&Value> = arr(cv).iter().filter(|c| c["addon"].as_u64() == Some(addon as u64)).collect();
                                    let cur = list.iter().find(|c| s(c, "id") == self.browse_anime_cat).or_else(|| list.iter().find(|c| c["skip"] == true)).or(list.first()).copied();
                                    if let Some(cur) = cur {
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            egui::ComboBox::from_id_salt("browse_anime_cat").selected_text(s(cur, "name")).width(190.0).show_ui(ui, |ui| {
                                                for c in &list {
                                                    if ui.selectable_label(s(cur, "id") == s(c, "id"), s(c, "name")).clicked() && s(cur, "id") != s(c, "id") {
                                                        self.browse_anime_cat = s(c, "id").to_string();
                                                        self.browse_page = 1;
                                                        self.browse_anime_step = 0;
                                                        refetch = true;
                                                    }
                                                }
                                            });
                                            ui.label(RichText::new("List").color(pl().weak));
                                        });
                                    }
                                }
                            } else {
                                let gid = genre_id_for(&self.browse_genre, self.browse_type);
                                let unfiltered = gid.is_empty() && self.browse_provider.is_empty();
                                let opts: Vec<(&str, &str)> = [
                                    ("trending", "Trending"),
                                    ("popular", "Popular"),
                                    ("rating", "Top rated"),
                                    ("newest", "Newest"),
                                    ("oldest", "Oldest"),
                                    ("boxoffice", "Box office"),
                                ].into_iter().filter(|(v, _)| (*v != "trending" || unfiltered) && (*v != "boxoffice" || self.browse_type == "movie")).collect();
                                let cur_sort = if !self.browse_sort.is_empty() && opts.iter().any(|(v, _)| *v == self.browse_sort) {
                                    self.browse_sort.clone()
                                } else if unfiltered { "trending".to_string() } else { "popular".to_string() };
                                let sort_label = opts.iter().find(|(v, _)| *v == cur_sort.as_str()).map_or("Popular", |o| o.1);
                                let cat_list = cats.as_ref().and_then(|r| r.as_ref().ok()).map_or(&[][..], arr);
                                let avail_svcs = available_providers(cat_list);
                                if !self.browse_provider.is_empty() && !avail_svcs.iter().any(|p| p.1 == self.browse_provider) {
                                    self.browse_provider.clear();
                                    self.browse_page = 1;
                                    refetch = true;
                                }
                                let svc_label = avail_svcs.iter().find(|p| p.1 == self.browse_provider).map_or("All Services", |p| p.0);

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    egui::ComboBox::from_id_salt("browse_sort").selected_text(format!("Sort: {sort_label}")).width(155.0).show_ui(ui, |ui| {
                                        for (v, l) in &opts {
                                            if ui.selectable_label(cur_sort.as_str() == *v, *l).clicked() && cur_sort.as_str() != *v {
                                                self.browse_sort = (*v).to_string();
                                                self.browse_page = 1;
                                                refetch = true;
                                            }
                                        }
                                    });
                                    if !avail_svcs.is_empty() {
                                        egui::ComboBox::from_id_salt("browse_service").selected_text(svc_label).width(145.0).show_ui(ui, |ui| {
                                            if ui.selectable_label(self.browse_provider.is_empty(), "All Services").clicked() && !self.browse_provider.is_empty() {
                                                self.browse_provider.clear();
                                                self.browse_page = 1;
                                                refetch = true;
                                            }
                                            for (name, id, _, _, _) in &avail_svcs {
                                                if ui.selectable_label(self.browse_provider == *id, *name).clicked() && self.browse_provider != *id {
                                                    self.browse_provider = (*id).to_string();
                                                    if self.browse_sort == "trending" { self.browse_sort.clear() }
                                                    self.browse_page = 1;
                                                    refetch = true;
                                                }
                                            }
                                        });
                                    }
                                });
                            }
                        } else if let Some(Ok(cv)) = &cats {
                            let all = arr(cv);
                            let ids: Vec<usize> = (0..all.len()).filter(|&k| s(&all[k], "type") != "tv").collect();
                            if !ids.is_empty() {
                                let i = if ids.contains(&self.disc) { self.disc } else { ids[0] };
                                ui.add_space(6.0);
                                egui::ComboBox::from_id_salt("disc").selected_text(catalog_label(&all[i])).width(300.0).show_ui(ui, |ui| {
                                    for &k in &ids { if ui.selectable_label(i == k, catalog_label(&all[k])).clicked() { self.disc = k } }
                                });
                            }
                        }
                    });

                    if self.browse_mode == 0 {
                        if self.browse_type == "anime" {
                            ui.add_space(10.0);
                            if let Some(addon) = anime_addon {
                                if refetch || self.browse_job.is_none() { self.browse_job = self.browse_anime_job(ctx, addon); }
                                Self::msg(ui, &cats, |ui, cv| {
                                    let list: Vec<&Value> = arr(cv).iter().filter(|c| c["addon"].as_u64() == Some(addon as u64)).collect();
                                    let cur = list.iter().find(|c| s(c, "id") == self.browse_anime_cat).or_else(|| list.iter().find(|c| c["skip"] == true)).or(list.first()).copied();
                                    Self::msg(ui, &peek(&self.browse_job), |ui, metas| {
                                        let items = arr(metas);
                                        if self.browse_page == 1 { self.browse_anime_step = items.len() }
                                        Self::grid(ui, &mut act, &items.iter().collect::<Vec<_>>(), &lib, false);
                                        if cur.is_some_and(|c| c["skip"] == true) {
                                            ui.add_space(12.0);
                                            ui.horizontal(|ui| {
                                                let page = self.browse_page;
                                                let mut to = None;
                                                if ui.add_enabled(page > 1, egui::Button::new("« First").corner_radius(14.0)).clicked() { to = Some(1) }
                                                if ui.add_enabled(page > 1, egui::Button::new("‹ Previous").corner_radius(14.0)).clicked() { to = Some(page - 1) }
                                                ui.label(bold(format!("Page {page}")));
                                                if ui.add_enabled(!items.is_empty() && items.len() >= self.browse_anime_step, egui::Button::new("Next ›").corner_radius(14.0)).clicked() { to = Some(page + 1) }
                                                if let Some(p) = to { self.browse_page = p; self.browse_job = self.browse_anime_job(ctx, addon); self.to_top = true; }
                                            });
                                            ui.add_space(24.0);
                                        }
                                    });
                                });
                            }
                        } else {
                            // Row 2: Horizontal genre pill strip
                            ui.add_space(10.0);
                            hscroll("browse_genres").show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if pill(ui, "All", self.browse_genre.is_empty(), 14.0) && !self.browse_genre.is_empty() {
                                        self.browse_genre.clear();
                                        self.browse_page = 1;
                                        refetch = true;
                                    }
                                    for (name, mid, tid) in GENRES {
                                        if hide_horror && name == "Horror" { continue }
                                        let gid = if self.browse_type == "series" { tid } else { mid };
                                        if gid.is_empty() { continue }
                                        let on = self.browse_genre == name;
                                        if pill(ui, name, on, 14.0) {
                                            if on { self.browse_genre.clear() } else { self.browse_genre = name.to_string() }
                                            if !self.browse_genre.is_empty() && self.browse_sort == "trending" { self.browse_sort.clear() }
                                            self.browse_page = 1;
                                            refetch = true;
                                        }
                                    }
                                });
                            });

                            // Context heading + Reset filters button when filtered
                            ui.add_space(8.0);
                            let type_label = if self.browse_type == "series" { "Series" } else { "Movies" };
                            let svc_name = PROVIDERS.iter().find(|p| p.1 == self.browse_provider).map(|p| p.0);
                            let heading = match (self.browse_genre.as_str(), svc_name) {
                                ("", None) => format!("Trending {type_label}"),
                                (g, None) => format!("{g} {type_label}"),
                                ("", Some(sv)) => format!("{type_label} on {sv}"),
                                (g, Some(sv)) => format!("{g} {type_label} on {sv}"),
                            };
                            let has_filters = !self.browse_genre.is_empty() || !self.browse_provider.is_empty();
                            ui.horizontal(|ui| {
                                ui.label(bold(&heading).size(20.0));
                                if has_filters {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if pill(ui, "Reset filters", false, 12.5) {
                                            self.browse_genre.clear();
                                            self.browse_provider.clear();
                                            self.browse_sort.clear();
                                            self.browse_page = 1;
                                            refetch = true;
                                        }
                                    });
                                }
                            });
                            ui.add_space(6.0);

                            if refetch || self.browse_job.is_none() { self.browse_job = Some(self.browse_discover_job(ctx)); }
                            match peek(&self.browse_job) {
                                None => { ui.spinner(); }
                                Some(Err(e)) => {
                                    ui.colored_label(Color32::LIGHT_RED, &e);
                                    ui.add_space(8.0);
                                    if pill(ui, "Switch to Catalogues", false, 13.5) { self.browse_mode = 1; }
                                }
                                Some(Ok(res)) => {
                                    self.browse_pages = res["pages"].as_u64().unwrap_or(1).max(1) as u32;
                                    let items = arr(&res["items"]);
                                    if items.is_empty() {
                                        ui.add_space(16.0);
                                        ui.label(RichText::new("No titles match these filters.").color(pl().weak));
                                    } else {
                                        Self::grid(ui, &mut act, &items.iter().collect::<Vec<_>>(), &lib, false);
                                        ui.add_space(12.0);
                                        ui.horizontal(|ui| {
                                            let (page, last) = (self.browse_page, self.browse_pages);
                                            let mut to = None;
                                            if ui.add_enabled(page > 1, egui::Button::new("« First").corner_radius(14.0)).clicked() { to = Some(1) }
                                            if ui.add_enabled(page > 1, egui::Button::new("‹ Previous").corner_radius(14.0)).clicked() { to = Some(page - 1) }
                                            ui.label(bold(format!("Page {page} of {last}")));
                                            if ui.add_enabled(page < last, egui::Button::new("Next ›").corner_radius(14.0)).clicked() { to = Some(page + 1) }
                                            if ui.add_enabled(page < last, egui::Button::new("Last »").corner_radius(14.0)).clicked() { to = Some(last) }
                                            if let Some(p) = to { self.browse_page = p; self.browse_job = Some(self.browse_discover_job(ctx)); self.to_top = true; }
                                        });
                                    }
                                    ui.add_space(24.0);
                                }
                            }
                        }
                    } else {
                        // Catalogues mode: installed addon catalogues with infinite scroll
                        ui.add_space(10.0);
                        Self::msg(ui, &cats, |ui, cats| {
                            let all = arr(cats);
                            let ids: Vec<usize> = (0..all.len()).filter(|&k| s(&all[k], "type") != "tv").collect();
                            let i = if ids.contains(&self.disc) { self.disc } else { let Some(&first) = ids.first() else { return }; first };
                            let j = self.row(ctx, &all[i], i);
                            let first = j.lock().unwrap().clone();
                            Self::msg(ui, &first, |ui, metas| {
                                let more = self.more.entry(i).or_default();
                                match peek(&more.pending) {
                                    Some(Ok(page)) => {
                                        more.pending = None;
                                        let fresh: Vec<Value> = arr(&page).iter().filter(|m| !arr(metas).iter().chain(&more.items).any(|x| x["id"] == m["id"])).cloned().collect();
                                        if fresh.is_empty() { more.done = true } else { more.items.extend(fresh) }
                                    }
                                    Some(Err(_)) => { more.pending = None; more.done = true }
                                    None => {}
                                }
                                Self::grid(ui, &mut act, &arr(metas).iter().chain(&more.items).collect::<Vec<_>>(), &lib, false);
                                let (end, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                                if more.pending.is_some() { ui.spinner(); }
                                else if !more.done && ui.is_rect_visible(end) {
                                    let skip = (arr(metas).len() + more.items.len()).to_string();
                                    let c = &all[i];
                                    more.pending = Some(job(ctx, &self.st, "/api/catalog", &[("addon", &c["addon"].to_string()), ("type", s(c, "type")), ("id", s(c, "id")), ("skip", &skip)], None));
                                }
                            });
                        });
                    }
                }
                View::Live => {
                    ui.add_space(8.0);
                    let tab_id = ui.scope_id().with("live_tab");
                    let mut tab = ui.data(|d| d.get_temp::<usize>(tab_id)).unwrap_or(0);
                    // ponytail: the addon tags channels "news" in the description; every other tv item is a sport
                    let cats = peek(&self.catalogs);
                    let mut totals = [0usize; 4]; // sports, news, kids, entertainment (the last two have no source yet)
                    if let Some(Ok(cv)) = &cats {
                        for (i, c) in arr(cv).iter().enumerate().filter(|(_, c)| s(c, "type") == "tv") {
                            if let Some(Ok(v)) = self.row(ctx, c, i).lock().unwrap().clone() {
                                for m in arr(&v) { totals[(sport_of(m).0 == "news") as usize] += 1 }
                            }
                        }
                    }
                    ui.horizontal(|ui| for (n, label) in ["Sports", "News", "Kids", "Entertainment"].into_iter().enumerate() { if pill(ui, &format!("{label}  {}", totals[n]), tab == n, 14.0) { tab = n } });
                    ui.data_mut(|d| d.insert_temp(tab_id, tab));
                    let (mut retry, mut start) = (false, false);
                    Self::msg(ui, &cats, |ui, cats| {
                        let mut any = false;
                        for (i, c) in arr(cats).iter().enumerate().filter(|(_, c)| tab <= 1 && s(c, "type") == "tv") {
                            any = true;
                            ui.add_space(14.0);
                            let j = self.row(ctx, c, i);
                            Self::msg(ui, &j.lock().unwrap().clone(), |ui, metas| {
                                let metas: Vec<&Value> = arr(metas).iter().filter(|m| (sport_of(m).0 == "news") == (tab == 1)).collect();
                                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                                ctx.request_repaint_after(std::time::Duration::from_secs(30)); // LIVE badges and countdowns tick over
                                let (qid, sid) = (ui.scope_id().with(("q", i)), ui.scope_id().with(("status", i)));
                                let mut q = ui.data(|d| d.get_temp::<String>(qid)).unwrap_or_default();
                                let mut status = ui.data(|d| d.get_temp::<u8>(sid)).unwrap_or(0); // 0 all, 1 live, 2 upcoming, 3 finished
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(egui::TextEdit::singleline(&mut q).hint_text("Search team or league").desired_width(220.0));
                                    let n = |f: &dyn Fn(u8) -> bool| metas.iter().filter(|m| f(game_phase(m, now).0)).count();
                                    for (k, label, cnt) in [(1u8, "Live now", n(&|p| p == 0)), (2, "Upcoming", n(&|p| p == 1 || p == 2)), (3, "Finished", n(&|p| p == 3)), (0, "All", metas.len())] {
                                        if pill(ui, &format!("{label}  {cnt}"), status == k, 14.0) { status = k }
                                    }
                                });
                                ui.data_mut(|d| { d.insert_temp(qid, q.clone()); d.insert_temp(sid, status) });
                                let ql = q.trim().to_lowercase();
                                let metas: Vec<&Value> = metas.into_iter().filter(|m| {
                                    let ph = game_phase(m, now).0;
                                    (ql.is_empty() || s(m, "name").to_lowercase().contains(&ql) || sport_of(m).0.contains(&ql))
                                        && match status { 1 => ph == 0, 2 => ph == 1 || ph == 2, 3 => ph == 3, _ => true }
                                }).collect();
                                let mut sports: Vec<&str> = vec![];
                                for m in &metas { let k = sport_of(m).0; if !sports.contains(&k) { sports.push(k) } }
                                let fid = ui.scope_id().with(("sport", i));
                                let mut pick = ui.data(|d| d.get_temp::<String>(fid)).unwrap_or_default();
                                if !sports.contains(&pick.as_str()) { pick.clear() } // a sport that vanished from the list falls back to All
                                if tab == 0 { ui.horizontal_wrapped(|ui| {
                                    if pill(ui, &format!("All  {}", metas.len()), pick.is_empty(), 14.0) { pick.clear() }
                                    for k in &sports {
                                        let n = metas.iter().filter(|m| sport_of(m).0 == *k).count();
                                        if pill(ui, &format!("{}  {n}", sport_label(k)), pick == *k, 14.0) { pick = k.to_string() }
                                    }
                                }); }
                                ui.data_mut(|d| d.insert_temp(fid, pick.clone()));
                                let gap = ui.spacing().item_spacing.x;
                                let cols = (((ui.available_width() + gap) / (300.0 + gap)).floor() as usize).max(1);
                                let w = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
                                // sections by time instead of by sport: live first, finished last and dimmed
                                for (ph, title) in [(0u8, "Live now"), (1, "Starting soon"), (2, "Later"), (4, "Channels"), (3, "Finished")] {
                                    let mut games: Vec<&Value> = metas.iter().copied().filter(|m| (pick.is_empty() || sport_of(m).0 == pick) && game_phase(m, now).0 == ph).collect();
                                    if games.is_empty() { continue }
                                    games.sort_by_key(|m| start_secs(sport_of(m).1).unwrap_or(0));
                                    ui.add_space(18.0);
                                    if tab == 0 { ui.horizontal(|ui| {
                                        ui.label(bold(title).size(22.0).color(match ph { 0 => Color32::from_rgb(0xff, 0x3b, 0x4e), 3 => pl().weak, _ => pl().accent }));
                                        ui.label(RichText::new(format!("{} game{}", games.len(), if games.len() == 1 { "" } else { "s" })).size(13.0).color(pl().weak));
                                    }); }
                                    for row in games.chunks(cols) { ui.horizontal(|ui| for m in row { Self::game_card(ui, &mut act, m, w, now) }); }
                                }
                                if metas.is_empty() { ui.add_space(24.0); ui.label(RichText::new("No games match.").color(pl().weak)); }
                            });
                        }
                        if !any {
                            ui.add_space(24.0);
                            if tab > 1 { ui.label(RichText::new("No source for this category yet.").color(pl().weak)); }
                            else {
                                // an addon that was down at startup is dropped from the list, so "no tv catalogs" usually means the local Live TV server is not running
                                ui.label(RichText::new("No Live TV channels. Install a Stremio-compatible Live TV addon or start your local Live TV server, then retry.").color(pl().weak));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Start server").clicked() { retry = true; start = true }
                                    if ui.button("Retry").clicked() { retry = true }
                                });
                            }
                        }
                    });
                    if retry { // re-read every addon manifest, then rebuild the catalog list
                        self.rows.clear(); self.more.clear();
                        self.catalogs = Some(job(ctx, &self.st, "/api/catalogs", &[("refresh", "1"), ("start", if start { "1" } else { "0" })], None));
                    }
                }
                View::Search(q) => {
                    ui.add_space(8.0);
                    Self::heading(ui, &format!("Results for \"{q}\""), None, 0);
                    Self::msg(ui, &peek(&self.page), |ui, metas| Self::grid(ui, &mut act, &arr(metas).iter().collect::<Vec<_>>(), &lib, false));
                }
                View::Collection(title, typ, genre, provider) => {
                    ui.add_space(8.0);
                    Self::heading(ui, &title, None, 0);
                    let unfiltered = genre.is_empty() && provider.is_empty();
                    let mut refetch = false;
                    let opts: Vec<(&str, &str)> = [("popular", "Popular"), ("trending", "Trending"), ("newest", "Newest"), ("oldest", "Oldest"), ("rating", "Top rated"), ("boxoffice", "Box office")].into_iter()
                        .filter(|(v, _)| (*v != "trending" || unfiltered) && (*v != "boxoffice" || typ == "movie")).collect();
                    let shown = peek(&self.page).and_then(|r| r.ok()).and_then(|v| v["sort"].as_str().map(String::from)); // the sort the backend used (it restores the remembered one)
                    let cur = if !self.coll_sort.is_empty() { self.coll_sort.clone() } else if let Some(used) = shown { used } else if unfiltered { "trending".into() } else { "popular".into() };
                    ui.horizontal(|ui| {
                        // Movies | Series segmented control: the lit segment is what you are looking at, the other one switches to it
                        let mut other = coll_switch(&typ, &genre, &provider, &title);
                        let can_switch = other.is_some();
                        egui::Frame::new().fill(pl().raise).corner_radius(20.0).inner_margin(3.0).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for (label, is_movie) in [("Movies", true), ("Series", false)] {
                                let on = (typ == "movie") == is_movie;
                                let seg = ui.add_enabled_ui(on || can_switch, |ui| pill(ui, label, on, 14.5));
                                if !on && !can_switch { seg.response.on_hover_text("TMDB has no matching genre for this type"); }
                                else if seg.inner && !on { act.go = other.take() }
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            egui::ComboBox::from_id_salt("coll_sort").selected_text(opts.iter().find(|(v, _)| *v == cur).map_or("Popular", |o| o.1)).width(150.0).show_ui(ui, |ui| {
                                for (v, l) in &opts { if ui.selectable_label(cur == *v, *l).clicked() && cur != *v { self.coll_sort = v.to_string(); self.coll_page = 1; refetch = true } }
                            });
                            ui.label(RichText::new("Sort by").color(pl().weak));
                        });
                    });
                    ui.add_space(8.0);
                    Self::msg(ui, &peek(&self.page), |ui, res| {
                        self.coll_pages = res["pages"].as_u64().unwrap_or(1).max(1) as u32;
                        Self::grid(ui, &mut act, &arr(&res["items"]).iter().collect::<Vec<_>>(), &lib, false);
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            let (page, last) = (self.coll_page, self.coll_pages);
                            let mut to = None;
                            if ui.add_enabled(page > 1, egui::Button::new("« First").corner_radius(14.0)).clicked() { to = Some(1) }
                            if ui.add_enabled(page > 1, egui::Button::new("‹ Previous").corner_radius(14.0)).clicked() { to = Some(page - 1) }
                            ui.label(bold(format!("Page {page} of {last}")));
                            if ui.add_enabled(page < last, egui::Button::new("Next ›").corner_radius(14.0)).clicked() { to = Some(page + 1) }
                            if ui.add_enabled(page < last, egui::Button::new("Last »").corner_radius(14.0)).clicked() { to = Some(last) }
                            if let Some(p) = to { self.coll_page = p; refetch = true }
                        });
                        ui.add_space(24.0);
                    });
                    if refetch { self.page = Some(self.collection_job(ctx, &typ, &genre, &provider)) }
                }
                View::Anime(addon) => {
                    ui.add_space(8.0);
                    Self::heading(ui, "Anime", None, 0);
                    let mut refetch = false;
                    Self::msg(ui, &peek(&self.catalogs), |ui, cats| {
                        let list: Vec<&Value> = arr(cats).iter().filter(|c| c["addon"].as_u64() == Some(addon as u64)).collect();
                        let Some(cur) = self.anime_cat(cats, addon) else { ui.label(RichText::new("This addon has no catalogues.").color(pl().weak)); return };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Show").color(pl().weak));
                            egui::ComboBox::from_id_salt("anime_cat").selected_text(s(&cur, "name")).width(190.0).show_ui(ui, |ui| {
                                for c in &list { if ui.selectable_label(s(&cur, "id") == s(c, "id"), s(c, "name")).clicked() && s(&cur, "id") != s(c, "id") { self.coll_sort = s(c, "id").to_string(); self.coll_page = 1; self.coll_step = 0; refetch = true } }
                            });
                        });
                        ui.add_space(8.0);
                        // the addon does not report a total, so there is no "of N" or Last; Next stays on while a page comes back full. A catalogue that cannot page (Trending) is one page.
                        Self::msg(ui, &peek(&self.page), |ui, metas| {
                            let items = arr(metas);
                            if self.coll_page == 1 { self.coll_step = items.len() }
                            Self::grid(ui, &mut act, &items.iter().collect::<Vec<_>>(), &lib, false);
                            if cur["skip"] == true {
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    let page = self.coll_page;
                                    let mut to = None;
                                    if ui.add_enabled(page > 1, egui::Button::new("« First").corner_radius(14.0)).clicked() { to = Some(1) }
                                    if ui.add_enabled(page > 1, egui::Button::new("‹ Previous").corner_radius(14.0)).clicked() { to = Some(page - 1) }
                                    ui.label(bold(format!("Page {page}")));
                                    if ui.add_enabled(!items.is_empty() && items.len() >= self.coll_step, egui::Button::new("Next ›").corner_radius(14.0)).clicked() { to = Some(page + 1) }
                                    if let Some(p) = to { self.coll_page = p; refetch = true }
                                });
                                ui.add_space(24.0);
                            }
                        });
                    });
                    if refetch { self.page = self.anime_job(ctx, addon) }
                }
                View::Library => {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        egui::Frame::new().fill(pl().panel).corner_radius(24.0).inner_margin(4.0).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if pill(ui, "Library", self.lib_tab == 0, 14.5) { self.lib_tab = 0; }
                                if pill(ui, "Cinema Passport", self.lib_tab == 1, 14.5) { self.lib_tab = 1; }
                            });
                        });
                    });
                    ui.add_space(12.0);
                    // titles only saved with the old "+ Add to library" have no progress: they are in My List now
                    let played = Value::Array(arr(&lib).iter().filter(|i| i["progress"].as_object().is_some_and(|p| !p.is_empty())).cloned().collect());
                    let list = arr(&self.mylist_last["list"]);
                    if self.lib_tab == 1 {
                        let st = passport_stats(arr(&lib));
                        let prof_name = s(&self.me(), "name").to_string();
                        ui.horizontal(|ui| {
                            ui.label(bold(format!("{prof_name}'s Cinema Passport")).size(22.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(plain_btn("Copy stats")).clicked() {
                                    let txt = format!("{prof_name}'s MewtFlick Cinema Passport: {} movies · {} episodes · {:.1} hrs watched · {} saved", st.movies_done, st.episodes_done, st.est_hours, list.len());
                                    ctx.copy_text(txt);
                                    *self.status.lock().unwrap() = "Passport stats copied".into();
                                }
                            });
                        });
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            for (num, lbl) in [
                                (st.movies_done.to_string(), "Movies finished"),
                                (st.episodes_done.to_string(), "Episodes watched"),
                                (format!("{:.1} h", st.est_hours), "Est. hours watched"),
                                (list.len().to_string(), "Saved in My List"),
                            ] {
                                egui::Frame::new().fill(Color32::from_white_alpha(if pl().light { 18 } else { 11 })).corner_radius(16.0).inner_margin(egui::Margin::symmetric(20, 14)).show(ui, |ui| {
                                    ui.set_min_width(150.0);
                                    ui.vertical(|ui| {
                                        ui.label(bold(num).size(26.0));
                                        ui.label(RichText::new(lbl).color(pl().weak).size(12.5));
                                    });
                                });
                            }
                        });
                        ui.add_space(20.0);
                        Self::heading(ui, "Watched Poster Wall", None, 0);
                        if st.watched_titles.is_empty() {
                            ui.colored_label(pl().weak, "Finish a movie or episode to start stamping your Cinema Passport.");
                        } else {
                            Self::grid(ui, &mut act, &st.watched_titles.iter().collect::<Vec<_>>(), &played, false);
                        }
                    } else {
                        Self::heading(ui, "My List", None, 0);
                        if let Some(Err(e)) = peek(&self.mylist) { ui.colored_label(pl().warn, e); }
                        if self.mylist_last["stale"] == true { ui.colored_label(pl().weak, "Home server unreachable: this is the last copy."); }
                        if !list.is_empty() { Self::grid(ui, &mut act, &list.iter().collect::<Vec<_>>(), &played, false) }
                        else if !self.mylist_last.is_null() { ui.colored_label(pl().weak, "Nothing saved yet. Press + My List on a title to keep it here."); }
                        if !arr(&played).is_empty() {
                            ui.add_space(18.0);
                            Self::heading(ui, "Watched and in progress", None, 0);
                            Self::grid(ui, &mut act, &arr(&played).iter().collect::<Vec<_>>(), &played, true);
                        }
                    }
                }
                View::Addons => {
                    if let Some((i, base)) = self.configuring.clone() {
                        ctx.request_repaint_after(std::time::Duration::from_millis(500));
                        let c = clipboard_text();
                        let c = c.trim();
                        if c != base && c.contains("manifest.json") && (c.starts_with("https://") || c.starts_with("stremio://")) {
                            self.configuring = None;
                            replace = Some((i, c.to_string()));
                        }
                    }
                    if let Some((base, j)) = self.cfg_open.clone() {
                        let done = j.lock().unwrap().clone();
                        match done { Some(Ok(_)) => { self.config_new = Some(base); self.cfg_open = None } Some(Err(e)) => { self.cfg_err = Some(e); self.cfg_open = None } None => {} }
                    }
                    if let Some(base) = self.config_new.clone() {
                        ctx.request_repaint_after(std::time::Duration::from_millis(500));
                        let c = clipboard_text();
                        let c = c.trim();
                        if c != base && c.contains("manifest.json") && (c.starts_with("https://") || c.starts_with("stremio://")) { self.config_new = None; install = Some(c.to_string()) }
                    }
                    let view_before = (self.addon_tab, self.addon_kind);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        egui::Frame::new().fill(pl().panel).corner_radius(24.0).inner_margin(4.0).show(ui, |ui| {
                            ui.horizontal(|ui| for (i, name) in ["Installed", "Community", "Official"].into_iter().enumerate() { if pill(ui, name, self.addon_tab == i, 15.0) { self.addon_tab = i } });
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            egui::Frame::new().fill(pl().panel).corner_radius(20.0).inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.addon_q).frame(egui::Frame::NONE).hint_text("Search addons").desired_width(220.0));
                            });
                        });
                    });
                    ui.horizontal(|ui| for (label, k) in [("All", ""), ("Movies", "movie"), ("Series", "series"), ("Other", "other")] { if pill(ui, label, self.addon_kind == k, 13.0) { self.addon_kind = k } });
                    if let Some(e) = self.cfg_err.clone() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(e).color(pl().weak).size(12.0));
                            if ui.add(egui::Label::new(RichText::new("Dismiss").color(pl().weak).size(12.0).underline()).sense(Sense::click())).clicked() { self.cfg_err = None }
                        });
                    }
                    if self.config_new.is_some() {
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new("Settings opened in your browser. Set it up, then press Install or Copy there: the link is picked up and installed automatically.").color(pl().green).size(12.0)).wrap());
                            if ui.add(egui::Label::new(RichText::new("Cancel").color(pl().weak).size(12.0).underline()).sense(Sense::click())).clicked() { self.config_new = None }
                        });
                    }
                    ui.add_space(6.0);
                    let q = self.addon_q.trim().to_lowercase();
                    if self.addon_tab != view_before.0 || self.addon_kind != view_before.1 { job(ctx, &self.st, "/api/addons-view", &[], Some(json!({ "tab": self.addon_tab, "kind": self.addon_kind }))); }
                    let key = (self.addon_tab, self.addon_kind, q.clone());
                    if key != self.addon_key { self.addon_key = key; self.addon_limit = 30 }
                    let mut more = false;
                    if self.catalogues_stale && peek(&self.page).is_some() { self.catalogues = [None, None]; self.catalogues_stale = false }
                    if self.addon_tab > 0 {
                        let slot = self.addon_tab - 1;
                        if self.catalogues[slot].is_none() { self.catalogues[slot] = Some(job(ctx, &self.st, "/api/community", &[("src", if slot == 1 { "official" } else { "community" })], None)) }
                        Self::msg(ui, &peek(&self.catalogues[slot]), |ui, list| {
                            let shown: Vec<&Value> = arr(list).iter().filter(|a| addon_matches(a, &q, self.addon_kind)).collect();
                            if shown.is_empty() { ui.label(RichText::new("No addons match.").color(pl().weak)); }
                            let total = shown.len();
                            for a in shown.into_iter().take(self.addon_limit) {
                                egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(16.0).inner_margin(12.0).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let logo = s(a, "logo");
                                        // initial first, logo painted over it: a missing or broken logo leaves the initial, never a warning icon
                                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                                        ui.painter().rect_filled(r, 12.0, pl().bg);
                                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, s(a, "name").chars().find(|ch| ch.is_alphanumeric()).unwrap_or('?'), FontId::new(26.0, FontFamily::Name("bold".into())), pl().accent);
                                        if logo.starts_with("http") { paint_logo(ui, logo, r); }
                                        ui.vertical(|ui| {
                                            ui.set_width((ui.available_width() - 120.0).max(120.0));
                                            ui.label(bold(format!("{}  {}", s(a, "name"), s(a, "version"))).size(17.0));
                                            let types: Vec<&str> = arr(&a["types"]).iter().filter_map(|t| t.as_str()).collect();
                                            ui.label(RichText::new(types.join(" · ")).color(pl().weak).size(12.0));
                                            ui.add(egui::Label::new(RichText::new(s(a, "description")).size(13.0)).truncate());
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if a["installed"] == true { ui.label(RichText::new("Installed").color(pl().green)); }
                                            else {
                                                // addons that must be set up first (configurationRequired) get Configure instead of a useless bare Install
                                                if a["required"] == true {
                                                    if ui.add(egui::Button::new(bold("Configure").color(pl().on_accent)).fill(pl().accent).corner_radius(18.0).min_size(vec2(100.0, 34.0))).clicked() { open_cfg = Some(s(a, "url").into()) }
                                                } else {
                                                    if ui.add(egui::Button::new(bold("Install").color(pl().on_accent)).fill(pl().accent).corner_radius(18.0).min_size(vec2(100.0, 34.0))).clicked() { install = Some(s(a, "url").into()) }
                                                    if a["configure"] == true && ui.add(egui::Button::new(bold("Configure").color(pl().accent)).fill(pl().panel).stroke(Stroke::new(1.0, pl().accent)).corner_radius(18.0).min_size(vec2(100.0, 34.0))).on_hover_text("Set it up in the addon's own page first").clicked() { open_cfg = Some(s(a, "url").into()) }
                                                }
                                            }
                                            // catalogue links are public (no keys), unlike installed addon URLs, so only these cards can share
                                            let copied = self.shared.as_deref() == Some(s(a, "url"));
                                            if ui.add(egui::Label::new(RichText::new(if copied { "Link copied" } else { "Share" }).color(if copied { pl().green } else { pl().weak }).size(13.0).underline()).sense(Sense::click())).on_hover_text("Copy the addon's manifest link").clicked() { share = Some(s(a, "url").into()) }
                                        });
                                    });
                                });
                                ui.add_space(6.0);
                            }
                            if total > self.addon_limit && ui.add(egui::Button::new(bold(format!("Show more ({} left)", total - self.addon_limit)).color(pl().accent)).fill(pl().panel).stroke(Stroke::new(1.0, pl().accent)).corner_radius(18.0).min_size(vec2(180.0, 34.0))).clicked() { more = true }
                        });
                        if more { self.addon_limit += 30 }
                    } else {
                    Self::heading(ui, "Installed addons", None, 0);
                    let mut remove: Option<u64> = None;
                    let mut toggle: Option<u64> = None;
                    let mut configure: Option<u64> = None;
                    let mut refresh = false;
                    let newer: Vec<(u64, String)> = match peek(&self.updates) { Some(Ok(v)) => arr(&v).iter().map(|x| (x["idx"].as_u64().unwrap_or(0), s(x, "version").to_string())).collect(), _ => vec![] };
                    let mut movement = None;
                    let install_width = (ui.available_width() * 0.34).clamp(240.0, 360.0);
                    let list_width = (ui.available_width() - install_width - 20.0).max(260.0);
                    ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                    ui.set_width(list_width);
                    ui.label(RichText::new("Drag a card's header up or down. Home follows this order.").color(pl().weak).size(12.0));
                    Self::msg(ui, &peek(&self.page), |ui, list| {
                        for (n, a) in arr(list).iter().enumerate().filter(|(_, a)| addon_matches(a, &q, self.addon_kind)) {
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            let idx = a["idx"].as_u64().unwrap_or(0);
                            let off = a["off"] == true;
                            let mut grip = None; // only the header is draggable, so the links and switch below it keep their clicks
                            let (card_fill, card_stroke) = if pl().light { (pl().panel, Stroke::new(1.0, pl().line)) } else { (Color32::from_white_alpha(9), Stroke::NONE) };
                            let (drop_response, dropped) = ui.dnd_drop_zone::<u64, _>(egui::Frame::new().fill(card_fill).stroke(card_stroke).corner_radius(16.0).inner_margin(14.0), |ui| {
                                ui.set_width(ui.available_width());
                                if off { ui.set_opacity(0.55) }
                                grip = Some(ui.dnd_drag_source(egui::Id::unique(("addon-order", idx)), idx, |ui| ui.horizontal(|ui| {
                                    ui.label(format!("{}", n + 1));
                                    let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                                    ui.painter().rect_filled(r, 12.0, pl().bg);
                                    // no logo in the manifest (Cinemeta) or it fails to load: show the initial
                                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, s(a, "name").chars().find(|ch| ch.is_alphanumeric()).unwrap_or('?'), FontId::new(22.0, FontFamily::Name("bold".into())), pl().accent);
                                    if s(a, "logo").starts_with("http") { paint_logo(ui, s(a, "logo"), r); }
                                    ui.vertical(|ui| {
                                        ui.label(bold(s(a, "name")).size(17.0));
                                        ui.label(RichText::new(format!("v{}  ·  {}", s(a, "version"), join(&a["types"]))).color(pl().weak).size(12.0));
                                    });
                                })).response);
                                ui.add(egui::Label::new(RichText::new(s(a, "description")).color(if off { pl().weak } else { pl().text }).size(13.0)).wrap());
                                if self.configuring.as_ref().is_some_and(|c| c.0 == idx) {
                                    ui.add(egui::Label::new(RichText::new("Settings opened in your browser. Change what you need, then press Install or Copy there: the new link is picked up automatically.").color(pl().green).size(12.0)).wrap());
                                    if ui.add(egui::Label::new(RichText::new("Cancel").color(pl().weak).size(12.0).underline()).sense(Sense::click())).clicked() { self.configuring = None }
                                }
                                if let Some((_, v)) = newer.iter().find(|(i, _)| *i == idx) {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(format!("Update available: v{v}")).color(pl().green).size(12.0));
                                        if ui.add(egui::Label::new(RichText::new("Update now").color(pl().accent).size(12.0).underline()).sense(Sense::click())).clicked() { refresh = true }
                                    });
                                }
                                ui.horizontal(|ui| {
                                    if ui.add(egui::Label::new(RichText::new("Uninstall").color(pl().weak).size(13.0).underline()).sense(Sense::click())).clicked() { remove = Some(idx) }
                                    if a["configurable"] == true && ui.add(egui::Label::new(RichText::new("Configure").color(pl().accent).size(13.0).underline()).sense(Sense::click())).clicked() { configure = Some(idx) }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let mut on = !off;
                                        if pill_toggle(ui, &mut on) { toggle = Some(idx) }
                                    });
                                });
                            });
                            let card = grip.unwrap();
                            if card.has_focus() {
                                ui.painter().rect_stroke(card.rect, 16.0, Stroke::new(1.0, pl().accent), egui::StrokeKind::Outside);
                                if ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp)) && n > 0 {
                                    movement = Some(json!({"idx": idx, "before": list[n - 1]["idx"]}));
                                } else if ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowDown)) && n + 1 < arr(list).len() {
                                    movement = Some(json!({"idx": idx, "before": list[n + 1]["idx"], "after": true}));
                                }
                            }
                            card.on_hover_text("Drag the header onto the upper or lower half of another card");
                            if drop_response.response.dnd_hover_payload::<u64>().is_some_and(|source| *source != idx) {
                                let rect = drop_response.response.rect;
                                let after = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.y > rect.center().y);
                                let y = if after { rect.bottom() } else { rect.top() };
                                ui.painter().line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)], Stroke::new(2.0, pl().accent));
                            }
                            if let Some(source) = dropped { if *source != idx {
                                let after = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.y > drop_response.response.rect.center().y);
                                movement = Some(json!({"idx": *source, "before": idx, "after": after}));
                            } }
                            ui.add_space(6.0);
                            });
                        }
                    });
                    });
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                    ui.set_width(install_width);
                    ui.label(bold("Install by URL").size(20.0));
                    let mut enter = false;
                    ui.vertical(|ui| {
                        egui::Frame::new().fill(pl().panel).corner_radius(20.0).inner_margin(egui::Margin::symmetric(16, 6)).show(ui, |ui| {
                            let r = ui.add(egui::TextEdit::singleline(&mut self.addon_url).frame(egui::Frame::NONE).hint_text("Addon manifest URL (https://…/manifest.json)").desired_width(ui.available_width() - 32.0));
                            enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        });
                        if (ui.add(egui::Button::new(bold("+ Add addon").color(pl().on_accent)).fill(pl().accent).corner_radius(20.0).min_size(vec2(0.0, 34.0))).clicked() || enter) && !self.addon_url.trim().is_empty() { install = Some(self.addon_url.trim().into()); self.addon_url.clear() }
                    });
                    ui.label(RichText::new("A debrid addon URL contains your key: it is stored only in config.json and never displayed.").color(pl().weak).size(12.0));
                    });
                    });
                    if let Some(movement) = movement { self.addons(ctx, json!({ "move": movement })) }
                    else if let Some(i) = remove { self.addons(ctx, json!({ "remove": i })) }
                    else if refresh { self.addons(ctx, json!({ "refresh": true })) }
                    else if let Some(i) = toggle { self.addons(ctx, json!({ "toggle": i })) }
                    else if let Some(i) = configure { self.configuring = Some((i, clipboard_text())); self.addons(ctx, json!({ "configure": i })) }
                    }
                }
                View::Settings => {
                    ui.add_space(18.0);
                    let avail = ui.available_width();
                    let shell_w = avail.min(920.0);
                    let side_pad = ((avail - shell_w) / 2.0).max(0.0);
                    ui.horizontal_top(|ui| {
                        ui.add_space(side_pad);
                        let nav_w = 210.0;
                        let gap = 40.0;
                        let pane_w = (shell_w - nav_w - gap).max(320.0);
                        ui.allocate_ui_with_layout(vec2(nav_w, 420.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                            settings_sidebar(ui, &mut self.settings_tab);
                        });
                        ui.add_space(gap);
                        ui.vertical(|ui| {
                            ui.set_width(pane_w);
                            ui.add_space(4.0);
                            self.settings_pane(ui, ctx);
                            ui.add_space(48.0);
                        });
                    });
                }
                View::Detail(typ, id, _) => {
                    let meta = peek(&self.page);
                    let age_locked = meta.as_ref().and_then(|r| r.as_ref().ok()).is_some_and(|m| m["ageLocked"] == true);
                    if age_locked {
                        let m = meta.as_ref().unwrap().as_ref().unwrap();
                        let reason = s(m, "reason");
                        let pname = s(&self.me(), "name").to_string();
                        ui.add_space(90.0);
                        ui.vertical_centered(|ui| {
                            egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(22.0).inner_margin(32.0).show(ui, |ui| {
                                ui.set_width(480.0);
                                ui.label(bold("Parental Controls").size(28.0));
                                ui.add_space(8.0);
                                let sub = if reason.is_empty() { "Restricted content · Parent PIN required".to_string() } else { format!("{reason} · Parent PIN required") };
                                ui.label(RichText::new(sub).color(pl().weak).size(15.0));
                                ui.add_space(22.0);
                                ui.horizontal_wrapped(|ui| {
                                    if ui.add(accent_btn("Unlock once (Parent PIN)")).clicked() {
                                        let mut pad = PinPad::new("Enter Parent PIN".into(), PinStep::AgeUnlock(typ.clone(), id.clone(), false));
                                        pad.sub = "Unlock this title for this session".into();
                                        self.pin = Some(pad);
                                    }
                                    if ui.add(plain_btn(&format!("Always allow for {pname}"))).clicked() {
                                        let mut pad = PinPad::new("Enter Parent PIN".into(), PinStep::AgeUnlock(typ.clone(), id.clone(), true));
                                        pad.sub = format!("Always allow this title for {pname}");
                                        self.pin = Some(pad);
                                    }
                                    if ui.add(plain_btn("Back")).clicked() { act.go = Some(View::Home); }
                                });
                            });
                        });
                        return;
                    }
                    if typ == "movie" {
                        if let (Some((stream_id, title, _)), Some(Ok(m))) = (&mut self.streams, &meta) {
                            if stream_id == &id { *title = s(m, "name").into(); }
                        }
                    }
                    if let Some(Ok(m)) = &meta {
                        if s(m, "background").starts_with("http") {
                            self.back = Some((s(m, "background").to_string(), 0.35));
                        }
                    }
                    let mut play: Option<(String, String)> = None; // (videoId, label)
                    ui.add_space(8.0);
                    Self::msg(ui, &meta, |ui, m| {
                        if typ == "movie" {
                            if self.streams.is_none() { self.streams = Some((id.clone(), s(m, "name").into(), job(ctx, &self.st, "/api/streams", &[("type", "movie"), ("id", &id)], None))) }
                            let width = ui.available_width();
                            if width >= 900.0 {
                                ui.horizontal_top(|ui| {
                                    let left = (width - 24.0) * 0.56;
                                    ui.allocate_ui_with_layout(vec2(left, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| { ui.set_width(left); self.movie_details(ui, &mut act, m); });
                                    ui.add_space(14.0);
                                    ui.allocate_ui_with_layout(vec2(width - left - 24.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| { self.movie_sources(ui, m); });
                                });
                            } else {
                                self.movie_details(ui, &mut act, m);
                                ui.add_space(24.0);
                                self.movie_sources(ui, m);
                            }
                            return;
                        }
                        ui.columns(2, |cols| {
                            let ui = &mut cols[0];
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            self.movie_details(ui, &mut act, m);
                            });

                            let ui = &mut cols[1];
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            egui::Frame::new().fill(pl().panel.gamma_multiply(0.93)).stroke(Stroke::new(1.0, pl().line)).corner_radius(20.0).inner_margin(18.0).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if typ == "series" && self.streams.is_none() {
                                    let vids = arr(&m["videos"]);
                                    let mut seasons: Vec<i64> = vids.iter().filter_map(|v| v["season"].as_i64()).collect();
                                    seasons.sort(); seasons.dedup();
                                    let cur = self.season.or_else(|| seasons.iter().copied().find(|&n| n > 0).or(seasons.first().copied())).unwrap_or(1);
                                    ui.horizontal_wrapped(|ui| for &n in &seasons { if ui.selectable_label(n == cur, if n == 0 { "Specials".into() } else { format!("Season {n}") }).clicked() { self.season = Some(n) } });
                                    let mut eps: Vec<&Value> = vids.iter().filter(|v| v["season"].as_i64() == Some(cur)).collect();
                                    eps.sort_by_key(|v| v["episode"].as_i64().unwrap_or(0));
                                    let item = arr(&lib).iter().find(|i| s(i, "id") == id);
                                    let soon = unaired(vids, now_secs());
                                    for v in eps {
                                        let airs = soon.get(s(v, "id"));
                                        let seen = item.is_some_and(|i| i["progress"][s(v, "id")]["watched"] == true);
                                        let pr = item.map(|i| &i["progress"][s(v, "id")]);
                                        let pct = pr.map_or(0, |p| (100.0 * p["time"].as_f64().unwrap_or(0.0) / p["duration"].as_f64().unwrap_or(1.0).max(1.0)) as u32);
                                        let name = if !s(v, "name").is_empty() { s(v, "name") } else { s(v, "title") };
                                        let name = if !seen && pct > 0 { format!("{name}   ·   {pct}% watched") } else { name.to_string() };
                                        // the row itself takes the click, under its button
                                        let row = ui.scope_builder(egui::UiBuilder::new().id_salt(("ep", s(v, "id"))).sense(Sense::click()), |ui| egui::Frame::new().fill(pl().bg).corner_radius(10.0).inner_margin(10.0).show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                let can_mark = !seen && airs.is_none() && !s(v, "id").is_empty();
                                                let w = (ui.available_width() - if can_mark { 140.0 } else { 0.0 }).max(80.0);
                                                ui.allocate_ui_with_layout(vec2(w, if airs.is_some() { 38.0 } else { 20.0 }), egui::Layout::top_down(egui::Align::Min), |ui| {
                                                    ui.label(RichText::new(format!("{}{}. {}", if seen { "✓ " } else { "" }, v["episode"], name)).color(if seen || airs.is_some() { pl().weak } else { pl().text }));
                                                    if let Some(when) = airs { ui.label(RichText::new(when).color(pl().weak).size(12.0)); }
                                                });
                                                if can_mark {
                                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                        if ui.add(egui::Button::new(RichText::new("Mark as watched").size(12.0).color(pl().weak)).corner_radius(14.0)).clicked() { act.mark = Some((m.clone(), s(v, "id").into())) }
                                                    });
                                                }
                                            });
                                        })).response;
                                        if airs.is_some() { row.on_hover_text("Not aired yet"); continue }
                                        if row.hovered() { ui.painter().rect_stroke(row.rect, 10.0, Stroke::new(2.0, pl().accent), StrokeKind::Inside); }
                                        if row.clicked() { play = Some((s(v, "id").into(), format!("{} S{}E{}", s(m, "name"), v["season"], v["episode"]))) }
                                    }
                                } else if typ == "series" {
                                    if ui.add(egui::Button::new("‹ Episodes").fill(Color32::TRANSPARENT)).clicked() { self.streams = None }
                                } else if self.streams.is_none() { play = Some((id.clone(), s(m, "name").into())) }

                                if let Some((vid, label, j)) = self.streams.clone() {
                                    ui.label(bold(format!("Sources · {label}")).size(18.0));
                                    Self::msg(ui, &j.lock().unwrap().clone(), |ui, list| self.stream_rows(ui, list, m, &typ, &vid, &label));
                                }
                            });
                            });
                        });
                    });
                    if let Some(Ok(_)) = &meta { self.more_like(ctx, ui, &mut act, &typ, &id, &lib) }
                    if let Some((vid, label)) = play { self.streams = Some((vid.clone(), label, job(ctx, &self.st, "/api/streams", &[("type", &typ), ("id", &vid)], None))) }
                }
            }
            if !is_boreal() && !is_harbor() { ui.add_space(86.0); }
            }));
            if let Some((_, dim)) = &mut self.back { *dim = dim.max((scrolled.state.clamped_offset().y / 400.0).min(0.85)) }
            if self.back != shown { ctx.request_repaint() } // it is painted before the page is, so a change shows on the next frame
        });

        if !is_boreal() && !is_harbor() { self.cinema_dock(ctx, &mut act); }
        self.me_menu(ctx, &mut act);
        self.recent_menu(ctx, &mut act);
        if let Some(m) = act.inspect { self.inspect = Some(m) }
        if !is_boreal() { self.inspect = None }
        if let Some((x, m)) = &act.play { self.play(x, m, "movie", s(m, "id"), s(m, "name")) }
        if let Some((id, title)) = act.trailer { self.play_trailer(id, title) }
        if let Some(change) = act.list { self.mylist = Some(job(ctx, &self.st, "/api/mylist", &[], Some(change))) }
        if let Some((m, vid)) = act.mark { self.lib_poll = None; self.lib_at = Instant::now(); self.library = Some(job(ctx, &self.st, "/api/library", &[], Some(json!({ "add": m, "watched": vid })))) }
        if let Some(id) = act.remove { self.library = Some(job(ctx, &self.st, "/api/library", &[], Some(json!({ "remove": id })))) }
        if let Some(i) = act.discover { self.browse_mode = 1; self.disc = i; act.go = Some(View::Discover) }
        self.pin_modal(ctx);
        if let Some(url) = share { ctx.copy_text(url.clone()); self.shared = Some(url) }
        if let Some(url) = open_cfg { self.cfg_err = None; self.cfg_open = Some((clipboard_text().trim().to_string(), job(ctx, &self.st, "/api/open-configure", &[], Some(json!({ "url": url }))))); }
        if let Some((i, u)) = replace { self.addons(ctx, json!({ "replace": i, "newUrl": u })) } else if let Some(u) = install { self.addons(ctx, json!({ "url": u })) } else if let Some(v) = act.go { self.go(ctx, v) }
    }
}

// ---- viewer profiles (core.rs "viewer profiles"): "Who's watching?", Settings > Profiles and the PIN pad.

/// What the PIN pad is for. Use: pick a locked profile. Check: prove the current PIN, then do `Then`. New1/New2: type a new PIN twice
/// (with the current PIN, empty when the profile had none).
#[derive(Clone)]
enum PinStep { Use(String), Check(String, Then), New1(String, String), New2(String, String, String), AgeUnlock(String, String, bool) }
#[derive(Clone)]
enum Then { ChangePin, RemovePin, Rename(String), Remove }

struct PinPad { title: String, sub: String, typed: String, err: String, step: PinStep, busy: Option<Job> }

impl PinPad {
    fn new(title: String, step: PinStep) -> PinPad { PinPad { title, sub: String::new(), typed: String::new(), err: String::new(), step, busy: None } }
}

/// A profile's square: its initial on its colour.
fn avatar(ui: &egui::Ui, centre: egui::Pos2, half: f32, p: &Value) {
    let col = Color32::from_hex(s(p, "color")).unwrap_or(pl().accent);
    let r = egui::Rect::from_center_size(centre, vec2(half * 2.0, half * 2.0));
    ui.painter().rect_filled(r, half * 0.45, col);
    let letter = s(p, "name").trim().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    ui.painter().text(centre, egui::Align2::CENTER_CENTER, letter, FontId::new(half * 1.1, FontFamily::Name("bold".into())), Color32::WHITE);
}

/// A profile's round avatar (the top bar and its menu): its initial on its colour.
/// Mewt folded-mountain M mark (from Mewt Photos AppHeader, 28x26 coordinate space).
fn draw_mewt_logo(painter: &egui::Painter, rect: egui::Rect, ink: Color32) {
    let pt = |x: f32, y: f32| egui::pos2(rect.left() + x * rect.width() / 28.0, rect.top() + y * rect.height() / 26.0);
    painter.add(egui::Shape::convex_polygon(vec![pt(0.0, 5.0), pt(7.0, 11.0), pt(7.0, 20.0), pt(0.0, 25.0)], ink, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(vec![pt(21.0, 11.0), pt(28.0, 5.0), pt(28.0, 25.0), pt(21.0, 20.0)], ink, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(vec![pt(0.0, 5.0), pt(6.0, 1.0), pt(14.0, 8.0), pt(14.0, 18.0)], c(0x558fe4), Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(vec![pt(14.0, 8.0), pt(22.0, 1.0), pt(28.0, 5.0), pt(14.0, 18.0)], c(0x30d5a0), Stroke::NONE));
}

/// Brand wordmark in "[M-Logo]ewt..." format (logo sits flush as the capital M).
fn draw_mewt_wordmark(painter: &egui::Painter, left_center: egui::Pos2, font_size: f32, suffix: &str, ink: Color32) {
    let lh = font_size * 0.94;
    let lw = lh * (28.0 / 26.0);
    let logo_rect = egui::Rect::from_min_size(egui::pos2(left_center.x, left_center.y - lh * 0.5 - 0.5), vec2(lw, lh));
    draw_mewt_logo(painter, logo_rect, ink);
    painter.text(
        egui::pos2(logo_rect.right() + 1.5, left_center.y),
        egui::Align2::LEFT_CENTER,
        suffix,
        FontId::new(font_size, FontFamily::Name("bold".into())),
        ink,
    );
}

fn avatar_round(ui: &egui::Ui, centre: egui::Pos2, half: f32, p: &Value) {
    ui.painter().circle_filled(centre, half, Color32::from_hex(s(p, "color")).unwrap_or(pl().accent));
    let letter = s(p, "name").trim().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "M".into());
    ui.painter().text(centre, egui::Align2::CENTER_CENTER, letter, FontId::new(half * 1.05, FontFamily::Name("bold".into())), Color32::WHITE);
}

impl App {
    /// The profile in use (Main when the list has not loaded).
    fn me(&self) -> Value {
        let l = arr(&self.prof_list["profiles"]);
        l.iter().find(|p| p["id"] == self.prof_list["current"]).or(l.first()).cloned().unwrap_or_else(|| json!({ "id": "main", "name": "Main" }))
    }

    /// The profile menu under the avatar: the profile's name with Switch profile, then Settings, Manage profiles, and Lock for a
    /// profile with a PIN (back to "Who's watching?", which asks for the PIN again). A click outside it or Esc closes it.
    // the last searches under the empty search box; typing, Escape or a click elsewhere closes it
    fn recent_menu(&mut self, ctx: &egui::Context, act: &mut Act) {
        if let Some(View::Search(q)) = &act.go { self.recent_open = None; job(ctx, &self.st, "/api/recent", &[], Some(json!({ "add": q }))); return }
        let Some(at) = self.recent_open else { return };
        let Some(Ok(list)) = peek(&self.recent) else { return };
        if !self.query.is_empty() { self.recent_open = None }
        if arr(&list).is_empty() || !self.query.is_empty() { return }
        let mut pick: Option<Option<String>> = None; // Some(None): clear the list
        let area = egui::Area::new(egui::Id::unique("recent_menu")).order(egui::Order::Foreground).fixed_pos(at.left_bottom() + vec2(-16.0, 14.0)).show(ctx, |ui| {
            egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(16.0).inner_margin(8.0).shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(140) }).show(ui, |ui| {
                ui.set_width(at.width().max(200.0) + 16.0);
                ui.label(RichText::new("Recent searches").color(pl().weak).size(12.5));
                for q in arr(&list).iter().filter_map(|q| q.as_str()) {
                    if ui.add(egui::Button::new(RichText::new(q).size(14.5)).fill(Color32::TRANSPARENT).truncate().min_size(vec2(ui.available_width(), 30.0))).clicked() { pick = Some(Some(q.to_string())) }
                }
                if ui.add(egui::Button::new(RichText::new("Clear recent").size(12.5).color(pl().weak)).fill(Color32::TRANSPARENT)).clicked() { pick = Some(None) }
            });
        }).response.rect;
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.contains(p) && !at.contains(p)));
        if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) { self.recent_open = None }
        match pick {
            Some(Some(q)) => { self.recent_open = None; job(ctx, &self.st, "/api/recent", &[], Some(json!({ "add": q }))); act.go = Some(View::Search(q)) }
            Some(None) => { self.recent_open = None; job(ctx, &self.st, "/api/recent", &[], Some(json!({ "clear": true }))); }
            None => {}
        }
    }

    fn effective_tier(&self) -> &'static str {
        let me = self.me();
        let mut tiers: Vec<&str> = vec![s(&me, "ageTier")];
        for p in arr(&self.prof_list["profiles"]) {
            if self.cowatch.iter().any(|id| id == s(p, "id")) {
                tiers.push(s(p, "ageTier"));
            }
        }
        strictest_tier(&tiers)
    }

    fn sync_cowatch(&mut self) {
        if self.cowatch.is_empty() {
            core::set_cowatch_tier(None);
            self.cowatch_seen.clear();
        } else {
            let t = self.effective_tier();
            core::set_cowatch_tier(Some(t));
            self.cowatch_seen = core::cowatch_watched_ids(&self.st, &self.cowatch);
        }
        self.trend_rows.clear();
        self.rows.clear();
        self.feature_mix = None;
        self.browse_job = None;
    }

    fn clear_cowatch(&mut self) {
        self.cowatch.clear();
        self.sync_cowatch();
    }

    fn me_menu(&mut self, ctx: &egui::Context, act: &mut Act) {
        let Some(at) = self.me_open else { return };
        let me = self.me();
        let me_id = s(&me, "id").to_string();
        let locked = me["locked"] == true;
        let others: Vec<(String, String, String)> = arr(&self.prof_list["profiles"]).iter()
            .filter(|p| s(p, "id") != me_id)
            .map(|p| (s(p, "id").to_string(), s(p, "name").to_string(), s(p, "ageTier").to_string()))
            .collect();
        let w = 300.0;
        let mut pick: Option<u8> = None;
        let mut toggle_cw: Option<String> = None;
        let mut clear_cw = false;
        let area = egui::Area::new(egui::Id::unique("me_menu")).order(egui::Order::Foreground).fixed_pos(egui::pos2(at.right() - w - 20.0 + 4.0, at.bottom() + 10.0)).show(ctx, |ui| {
            egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(20.0).inner_margin(10.0).shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(140) }).show(ui, |ui| {
                ui.set_width(w);
                let (r, resp) = ui.allocate_exact_size(vec2(w, 70.0), Sense::click());
                let hover = resp.hovered();
                ui.painter().rect(r, 14.0, if hover { pl().raise } else { pl().bg }, Stroke::new(1.0, pl().line), StrokeKind::Inside);
                avatar_round(ui, r.left_center() + vec2(36.0, 0.0), 22.0, &me);
                ui.painter().text(r.left_center() + vec2(70.0, -10.0), egui::Align2::LEFT_CENTER, s(&me, "name"), FontId::new(16.0, FontFamily::Name("bold".into())), pl().text);
                ui.painter().text(r.left_center() + vec2(70.0, 12.0), egui::Align2::LEFT_CENTER, "Switch profile", FontId::proportional(13.0), pl().weak);
                ui.painter().text(r.right_center() - vec2(18.0, 0.0), egui::Align2::CENTER_CENTER, "›", FontId::proportional(24.0), if hover { pl().text } else { pl().weak });
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { pick = Some(0) }
                if !others.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("WATCHING WITH…").color(pl().weak).size(11.0));
                        if !self.cowatch.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(egui::Button::new(RichText::new("Clear").size(11.5).color(pl().weak)).frame(false)).clicked() { clear_cw = true; }
                            });
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for (oid, oname, _) in &others {
                            let on = self.cowatch.iter().any(|x| x == oid);
                            if pill(ui, oname, on, 12.5) { toggle_cw = Some(oid.clone()); }
                        }
                    });
                }
                ui.add_space(6.0);
                let mut items = vec![(1u8, "\u{E713}", "Settings".to_string()), (2, "\u{E716}", "Manage profiles".to_string())]; // Segoe MDL2 glyphs (the "icons" font): gear, people, lock
                if locked { items.push((3, "\u{E72E}", format!("Lock {}", s(&me, "name")))) }
                for (k, icon, label) in items {
                    let (r, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
                    let hover = resp.hovered();
                    if hover { ui.painter().rect_filled(r, 12.0, pl().raise); }
                    ui.painter().text(r.left_center() + vec2(24.0, 0.0), egui::Align2::CENTER_CENTER, icon, FontId::new(16.0, FontFamily::Name("icons".into())), if hover { pl().text } else { pl().weak });
                    ui.painter().text(r.left_center() + vec2(48.0, 0.0), egui::Align2::LEFT_CENTER, label, FontId::new(15.0, FontFamily::Name("bold".into())), pl().text);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { pick = Some(k) }
                }
            });
        }).response.rect;
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.contains(p) && !at.contains(p)));
        if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) { self.me_open = None }
        if clear_cw { self.clear_cowatch(); }
        if let Some(oid) = toggle_cw {
            if let Some(pos) = self.cowatch.iter().position(|x| x == &oid) { self.cowatch.remove(pos); } else { self.cowatch.push(oid); }
            self.sync_cowatch();
        }
        if let Some(k) = pick {
            self.me_open = None;
            match k {
                0 => act.go = Some(View::Profiles),
                1 => { if self.settings_tab == 1 { self.settings_tab = 0 } act.go = Some(View::Settings) }
                2 => { self.settings_tab = 1; act.go = Some(View::Settings) }
                _ => { self.prof_gate = true; act.go = Some(View::Profiles) }
            }
        }
    }

    /// Sends a profile change; the answer becomes the list.
    fn prof_post(&mut self, ctx: &egui::Context, body: Value) { self.profs = Some(job(ctx, &self.st, "/api/profiles", &[], Some(body))) }

    /// Picking a profile: a locked one opens the PIN pad, others switch at once.
    fn pick(&mut self, ctx: &egui::Context, p: &Value) {
        let id = s(p, "id").to_string();
        if p["locked"] == true { self.pin = Some(PinPad::new(format!("Enter the PIN for {}", s(p, "name")), PinStep::Use(id))); return }
        let mut pad = PinPad::new(String::new(), PinStep::Use(id.clone()));
        pad.busy = Some(job(ctx, &self.st, "/api/profiles", &[], Some(json!({ "use": { "id": id } }))));
        self.pin = Some(pad); // no pad is shown without a title; it only waits for the switch
    }

    fn who(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(Ok(v)) = peek(&self.profs) { if v["profiles"].is_array() { self.prof_list = v } }
        let list = arr(&self.prof_list["profiles"]).to_vec();
        ui.add_space(70.0);
        ui.vertical_centered(|ui| {
            ui.label(bold("Who’s watching?").size(34.0));
            ui.label(RichText::new("Each profile has its own Continue Watching, watched marks, library and Trakt.").color(pl().weak).size(14.0));
            ui.add_space(36.0);
            let (w, gap) = (150.0, 28.0);
            let total = list.len() as f32 * (w + gap) - gap;
            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                for p in &list {
                    let (r, resp) = ui.allocate_exact_size(vec2(w, 196.0), Sense::click());
                    let face = egui::Rect::from_min_size(r.min + vec2(15.0, 0.0), vec2(120.0, 120.0));
                    let hover = resp.hovered();
                    if hover { ui.painter().rect_stroke(face.expand(4.0), 30.0, Stroke::new(3.0, pl().text), StrokeKind::Outside); }
                    avatar(ui, face.center(), 60.0, p);
                    ui.painter().text(egui::pos2(r.center().x, face.bottom() + 22.0), egui::Align2::CENTER_CENTER, s(p, "name"), FontId::new(16.0, FontFamily::Name("bold".into())), if hover { pl().text } else { pl().weak });
                    if p["locked"] == true { ui.painter().text(egui::pos2(r.center().x, face.bottom() + 46.0), egui::Align2::CENTER_CENTER, "PIN", FontId::proportional(12.0), pl().weak); }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { self.pick(ctx, p) }
                    ui.add_space(gap);
                }
            });
            ui.add_space(20.0);
            if ui.add(plain_btn("Manage profiles")).clicked() && !self.prof_gate { self.settings_tab = 1; self.go(ctx, View::Settings) }
            if let Some(Err(e)) = peek(&self.profs) { ui.colored_label(pl().warn, e); }
        });
    }

    fn profiles_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.profs.is_none() { self.profs = Some(job(ctx, &self.st, "/api/profiles", &[], None)) }
        let res = peek(&self.profs);
        if let Some(Ok(v)) = &res { if v["profiles"].is_array() { self.prof_list = v.clone() } }
        let list = arr(&self.prof_list["profiles"]).to_vec();
        let cur = s(&self.prof_list, "current").to_string();
        let mut act: Option<Value> = None; // a change to send
        group(ui, "Profiles", |ui| {
            for (i, p) in list.iter().enumerate() {
                let (id, name, locked) = (s(p, "id").to_string(), s(p, "name").to_string(), p["locked"] == true);
                let tier_label = match s(p, "ageTier") { "kids" => "Kids", "teen" | "preteen" => "Teen", _ => "" };
                let hint = [if id == cur { "Watching now" } else { "" }, tier_label, if p["main"] == true { "Admin" } else { "" }, if locked { "Locked with a PIN" } else { "" }]
                    .iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
                title_row(ui, i == 0, &name, &hint, |ui| {
                    if p["main"] != true && ui.add(egui::Button::new(RichText::new("Remove").color(pl().warn)).corner_radius(14.0)).clicked() { self.prof_confirm = Some(id.clone()) }
                    if locked {
                        if ui.add(plain_btn("Remove PIN")).clicked() { self.pin = Some(PinPad::new(format!("Enter the PIN for {name}"), PinStep::Check(id.clone(), Then::RemovePin))) }
                        if ui.add(plain_btn("Change PIN")).clicked() { self.pin = Some(PinPad::new(format!("Enter the current PIN for {name}"), PinStep::Check(id.clone(), Then::ChangePin))) }
                    } else if ui.add(plain_btn("Set PIN")).clicked() {
                        let mut pad = PinPad::new(format!("Choose a PIN for {name}"), PinStep::New1(id.clone(), String::new()));
                        pad.sub = "Four digits, asked whenever someone picks this profile".into();
                        self.pin = Some(pad);
                    }
                    if ui.add(plain_btn("Rename")).clicked() { self.prof_edit = Some((id.clone(), name.clone())) }
                    if id != cur && ui.add(accent_btn("Switch")).clicked() { self.pick(ctx, p) }
                });
                if cur == "main" && p["main"] != true {
                    let cur_tier = match s(p, "ageTier") { "kids" => "kids", "teen" | "preteen" => "teen", _ => "adult" };
                    row(ui, false, |ui| ui.horizontal(|ui| {
                        ui.label(RichText::new("Age level").color(pl().weak).size(13.0));
                        for (t, lbl) in [("kids", "Kids"), ("teen", "Teen"), ("adult", "Adult")] {
                            if pill(ui, lbl, cur_tier == t, 12.5) && cur_tier != t {
                                act = Some(json!({ "edit": { "id": id, "ageTier": t } }));
                            }
                        }
                    }));
                }
                if self.prof_edit.as_ref().is_some_and(|e| e.0 == id) {
                    let mut save = false;
                    let mut cancel = false;
                    row(ui, false, |ui| ui.horizontal(|ui| {
                        let edit = self.prof_edit.as_mut().unwrap();
                        let r = ui.add(egui::TextEdit::singleline(&mut edit.1).char_limit(24).desired_width(260.0));
                        save = ui.add(accent_btn("Save")).clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        cancel = ui.add(plain_btn("Cancel")).clicked();
                    }));
                    if cancel { self.prof_edit = None }
                    if save {
                        let (eid, n) = self.prof_edit.take().unwrap();
                        if locked { self.pin = Some(PinPad::new(format!("Enter the PIN for {name}"), PinStep::Check(eid, Then::Rename(n)))) } else { act = Some(json!({ "edit": { "id": eid, "name": n } })) }
                    }
                }
                if self.prof_confirm.as_deref() == Some(id.as_str()) {
                    let mut go = false;
                    let mut cancel = false;
                    row(ui, false, |ui| ui.horizontal(|ui| {
                        ui.label(format!("Remove {name}? Their Continue Watching, watched marks and library go too."));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            go = ui.add(egui::Button::new(bold("Remove").color(Color32::WHITE)).fill(pl().warn).corner_radius(14.0)).clicked();
                            cancel = ui.add(plain_btn("Cancel")).clicked();
                        });
                    }));
                    if cancel { self.prof_confirm = None }
                    if go {
                        self.prof_confirm = None;
                        if locked { self.pin = Some(PinPad::new(format!("Enter the PIN for {name}"), PinStep::Check(id.clone(), Then::Remove))) } else { act = Some(json!({ "remove": id })) }
                    }
                }
            }
            row(ui, false, |ui| ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut self.prof_new).char_limit(24).hint_text("New profile name").desired_width(260.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.add_enabled(!self.prof_new.trim().is_empty(), accent_btn("Add profile")).clicked() || enter) && !self.prof_new.trim().is_empty() {
                    act = Some(json!({ "add": { "name": std::mem::take(&mut self.prof_new) } }));
                }
            }));
        });
        if cur == "main" {
            let non_main: Vec<(String, String)> = list.iter().filter(|p| p["main"] != true).map(|p| (s(p, "id").to_string(), s(p, "name").to_string())).collect();
            if !non_main.is_empty() {
                if self.age_overrides.is_none() { self.age_overrides = Some(job(ctx, &self.st, "/api/age/overrides", &[], None)) }
                if self.ov_prof.is_empty() || !non_main.iter().any(|(id, _)| id == &self.ov_prof) { self.ov_prof = non_main[0].0.clone(); }
                let ov_res = peek(&self.age_overrides);
                let mut ov_act: Option<Value> = None;
                group(ui, "Title overrides", |ui| {
                    let mut rows: Vec<(String, String, String, String, String)> = Vec::new();
                    if let Some(Ok(v)) = &ov_res {
                        let titles = &v["titles"];
                        if let Some(profs) = v["profiles"].as_object() {
                            for (pid, rules) in profs {
                                let pname = non_main.iter().find(|(id, _)| id == pid).map(|(_, n)| n.clone()).unwrap_or_else(|| pid.clone());
                                if let Some(rmap) = rules.as_object() {
                                    for (k, r) in rmap {
                                        let title = titles[k].as_str().unwrap_or(k).to_string();
                                        rows.push((pid.clone(), pname.clone(), k.clone(), title, r.as_str().unwrap_or("").to_string()));
                                    }
                                }
                            }
                        }
                    }
                    rows.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.3.cmp(&b.3)));
                    if rows.is_empty() {
                        row(ui, true, |ui| { ui.label(RichText::new("No per-profile allow or block rules yet.").color(pl().weak).size(13.0)); });
                    } else {
                        for (i, (pid, pname, key, title, rule)) in rows.into_iter().enumerate() {
                            let hint = format!("{pname} · {key}");
                            title_row(ui, i == 0, &title, &hint, |ui| {
                                if ui.add(plain_btn("Remove")).clicked() {
                                    ov_act = Some(json!({ "profile": pid, "key": key, "rule": "" }));
                                }
                                chip(ui, if rule == "allow" { "Allowed" } else { "Blocked" }, rule == "allow");
                            });
                        }
                    }
                    row(ui, false, |ui| ui.horizontal_wrapped(|ui| {
                        for (pid, pname) in &non_main {
                            if pill(ui, pname, self.ov_prof == *pid, 12.0) { self.ov_prof = pid.clone(); }
                        }
                        ui.add_space(6.0);
                        if pill(ui, "Movie", !self.ov_is_series, 12.0) { self.ov_is_series = false; }
                        if pill(ui, "Series", self.ov_is_series, 12.0) { self.ov_is_series = true; }
                    }));
                    row(ui, false, |ui| ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.ov_key).hint_text("IMDb ID (e.g. tt1234567)").desired_width(220.0));
                        let clean = self.ov_key.trim().to_string();
                        let ok = clean.starts_with("tt") && clean.len() >= 7 && clean[2..].bytes().all(|b| b.is_ascii_digit());
                        let full_key = format!("{}:{clean}", if self.ov_is_series { "tv" } else { "movie" });
                        if ui.add_enabled(ok, accent_btn("Allow")).clicked() {
                            ov_act = Some(json!({ "profile": self.ov_prof, "key": full_key, "rule": "allow" }));
                            self.ov_key.clear();
                        }
                        if ui.add_enabled(ok, plain_btn("Block")).clicked() {
                            ov_act = Some(json!({ "profile": self.ov_prof, "key": full_key, "rule": "block" }));
                            self.ov_key.clear();
                        }
                    }));
                });
                if let Some(Err(e)) = &ov_res { ui.colored_label(pl().warn, e); }
                if let Some(b) = ov_act { self.age_overrides = Some(job(ctx, &self.st, "/api/age/overrides", &[], Some(b))); }
            }
        }
        ui.label(RichText::new("Each profile has its own Continue Watching, watched marks, PIN, age level, and Trakt sign-in stored locally on this PC.").color(pl().weak).size(12.5));
        if let Some(Err(e)) = &res { ui.colored_label(pl().warn, e); }
        if let Some(b) = act { self.prof_post(ctx, b) }
    }

    /// The PIN pad: four dots and a 3x4 keypad; digits can be typed too, Backspace deletes, Esc cancels. Checked as soon as the fourth
    /// digit is in.
    fn pin_modal(&mut self, ctx: &egui::Context) {
        let Some(mut pad) = self.pin.take() else { return };
        // a request in flight: its answer moves the pad on
        if let Some(r) = peek(&pad.busy) {
            pad.busy = None;
            match (r, pad.step.clone()) {
                (Ok(v), PinStep::Use(_)) => {
                    self.prof_list = v; self.prof_gate = false; self.profs = None;
                    self.trakt_settings = None; self.trakt_code = None;
                    self.rows.clear(); self.more.clear(); self.trend_rows.clear(); self.srv_rows.clear();
                    self.mylist = None; self.mylist_last = Value::Null;
                    self.feature_mix = None; self.hero = None; self.hero_art = None;
                    self.library = Some(job(ctx, &self.st, "/api/library", &[], None));
                    self.go(ctx, View::Home);
                    return
                }
                (Ok(_), PinStep::AgeUnlock(typ, id, _)) => {
                    self.streams = None;
                    self.page = Some(job(ctx, &self.st, "/api/meta", &[("type", &typ), ("id", &id)], None));
                    return
                }
                (Ok(_), PinStep::Check(id, then)) => {
                    let typed = std::mem::take(&mut pad.typed);
                    match then {
                        Then::ChangePin => { pad.title = "Choose a new PIN".into(); pad.sub = "Four digits".into(); pad.step = PinStep::New1(id, typed); }
                        Then::RemovePin => { self.prof_post(ctx, json!({ "edit": { "id": id, "pin": "" }, "current": typed })); return }
                        Then::Rename(n) => { self.prof_post(ctx, json!({ "edit": { "id": id, "name": n }, "current": typed })); return }
                        Then::Remove => { self.prof_post(ctx, json!({ "remove": id, "current": typed })); return }
                    }
                }
                (Err(e), _) => { pad.err = e; pad.typed.clear(); if pad.title.is_empty() { return } } // a plain switch that failed: nothing to show a pad for
                _ => {}
            }
        }
        if pad.title.is_empty() { if pad.busy.is_some() { self.pin = Some(pad) } return } // a plain switch, waiting
        let mut cancel = false;
        let mut press: Option<char> = None;
        ctx.input(|i| {
            for e in &i.events { if let egui::Event::Text(t) = e { for ch in t.chars().filter(|c| c.is_ascii_digit()) { press = Some(ch) } } }
            if i.key_pressed(egui::Key::Backspace) || i.key_pressed(egui::Key::Delete) { press = Some('<') }
            if i.key_pressed(egui::Key::Escape) { cancel = true }
        });
        let modal = egui::Modal::new(egui::Id::unique("pin_pad")).frame(egui::Frame::new().fill(pl().panel).stroke(Stroke::new(1.0, pl().line)).corner_radius(20.0).inner_margin(egui::Margin::same(24))).show(ctx, |ui| {
            ui.set_width(260.0);
            ui.vertical_centered(|ui| {
                ui.label(bold(&pad.title).size(19.0));
                ui.add_space(4.0);
                let (msg, col) = if pad.err.is_empty() { (pad.sub.as_str(), pl().weak) } else { (pad.err.as_str(), pl().warn) };
                ui.label(RichText::new(if msg.is_empty() { " " } else { msg }).color(col).size(13.0));
                ui.add_space(10.0);
                let (r, _) = ui.allocate_exact_size(vec2(4.0 * 30.0, 20.0), Sense::hover());
                for i in 0..4 {
                    let c = egui::pos2(r.left() + 15.0 + i as f32 * 30.0, r.center().y);
                    if i < pad.typed.len() { ui.painter().circle_filled(c, 8.0, pl().text); } else { ui.painter().circle_stroke(c, 8.0, Stroke::new(2.0, pl().weak)); }
                }
                ui.add_space(14.0);
                egui::Grid::new("pin_keys").spacing(vec2(10.0, 10.0)).show(ui, |ui| {
                    for (n, k) in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "Cancel", "0", "Delete"].iter().enumerate() {
                        let size = if k.len() > 1 { 13.0 } else { 20.0 }; // "Delete" in words: the bundled fonts have no backspace symbol
                        if ui.add_enabled(pad.busy.is_none(), egui::Button::new(RichText::new(*k).size(size)).min_size(vec2(80.0, 48.0)).corner_radius(12.0)).clicked() {
                            match *k { "Cancel" => cancel = true, "Delete" => press = Some('<'), d => press = d.chars().next() }
                        }
                        if n % 3 == 2 { ui.end_row() }
                    }
                });
            });
        });
        if modal.should_close() { cancel = true }
        if cancel { return } // the pad goes; nothing was changed
        if pad.busy.is_none() {
            match press {
                Some('<') => { pad.typed.pop(); }
                Some(d) if pad.typed.len() < 4 => { pad.typed.push(d); pad.err.clear(); }
                _ => {}
            }
            if pad.typed.len() == 4 {
                let typed = pad.typed.clone();
                match pad.step.clone() {
                    PinStep::Use(id) => pad.busy = Some(job(ctx, &self.st, "/api/profiles", &[], Some(json!({ "use": { "id": id, "pin": typed } })))),
                    PinStep::AgeUnlock(typ, id, remember) => pad.busy = Some(job(ctx, &self.st, "/api/age/unlock", &[], Some(json!({ "pin": typed, "type": typ, "id": id, "remember": remember })))),
                    PinStep::Check(id, _) => pad.busy = Some(job(ctx, &self.st, "/api/profiles", &[], Some(json!({ "check": { "id": id, "pin": typed } })))),
                    PinStep::New1(id, current) => { pad.title = "Type the PIN again".into(); pad.sub.clear(); pad.typed.clear(); pad.step = PinStep::New2(id, current, typed); }
                    PinStep::New2(id, current, first) => {
                        if typed == first { self.prof_post(ctx, json!({ "edit": { "id": id, "pin": first }, "current": current })); return }
                        pad.err = "That was a different PIN. Type it again".into(); pad.typed.clear();
                    }
                }
            }
        }
        if pad.busy.is_some() { ctx.request_repaint_after(Duration::from_millis(100)) }
        self.pin = Some(pad);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ReleaseInfo {
    tag: String,
    html_url: String,
    download_url: Option<String>,
    asset_name: String,
}

#[derive(Clone, Debug)]
enum UpdateDl {
    Working(String),
    ReadyToExit,
    Error(String),
}

fn parse_semver(s: &str) -> Vec<u32> {
    s.trim().trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse::<u32>().unwrap_or(0))
        .collect()
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    let mut a = parse_semver(latest);
    let mut b = parse_semver(current);
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

fn parse_release_info(v: &Value) -> Result<ReleaseInfo, String> {
    let tag = v["tag_name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| "No releases found".to_string())?.to_string();
    let html_url = v["html_url"].as_str().filter(|s| s.starts_with("https://")).unwrap_or("https://github.com/mewtcor/mewtflick/releases/latest").to_string();
    let assets = v["assets"].as_array();
    let pick = assets.and_then(|list| {
        list.iter().find(|a| {
            let n = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
            n.ends_with(".zip") && (n.contains("win") || n.contains("mewtflick"))
        }).or_else(|| list.iter().find(|a| a["name"].as_str().unwrap_or("").to_ascii_lowercase().ends_with(".exe")))
    });
    let (download_url, asset_name) = match pick {
        Some(a) => (
            a["browser_download_url"].as_str().filter(|u| u.starts_with("https://")).map(str::to_owned),
            a["name"].as_str().unwrap_or("update").to_string(),
        ),
        None => (None, String::new()),
    };
    Ok(ReleaseInfo { tag, html_url, download_url, asset_name })
}

#[cfg(windows)]
fn find_mewtflick_exe(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(hit) = find_mewtflick_exe(&p) { return Some(hit); }
        } else if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("mewtflick.exe")) {
            return Some(p);
        }
    }
    None
}

fn download_and_apply_update(url: String, asset_name: String, cell: Arc<Mutex<UpdateDl>>, ctx: egui::Context) {
    let set = |st: UpdateDl| {
        *cell.lock().unwrap() = st;
        ctx.request_repaint();
    };
    #[cfg(not(windows))]
    {
        let _ = (url, asset_name);
        set(UpdateDl::Error("Automatic update is currently supported on Windows. Use Release notes to download.".into()));
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let run = || -> Result<(), String> {
            let cur_exe = std::env::current_exe().map_err(|_| "Could not locate current executable".to_string())?;
            let tmp_dir = std::env::temp_dir().join(format!("mewtflick-update-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp_dir);
            std::fs::create_dir_all(&tmp_dir).map_err(|_| "Could not create temp update folder".to_string())?;
            let dl_path = tmp_dir.join(if asset_name.is_empty() { "update.zip" } else { &asset_name });
            let mut resp = ureq::get(&url)
                .header("User-Agent", "MewtFlick")
                .config().timeout_global(Some(Duration::from_secs(90))).build().call()
                .map_err(|_| "Download failed — check your internet connection".to_string())?;
            let mut body = resp.body_mut().as_reader();
            let mut f = std::fs::File::create(&dl_path).map_err(|_| "Could not write update file".to_string())?;
            std::io::copy(&mut body, &mut f).map_err(|_| "Download interrupted".to_string())?;
            drop(f);

            let exe_src = if asset_name.to_ascii_lowercase().ends_with(".zip") {
                set(UpdateDl::Working("Extracting update…".into()));
                let extract_dir = tmp_dir.join("extracted");
                let ps_cmd = format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    dl_path.display().to_string().replace('\'', "''"),
                    extract_dir.display().to_string().replace('\'', "''"),
                );
                let st = std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()
                    .map_err(|_| "Could not run PowerShell to extract update".to_string())?;
                if !st.success() { return Err("Failed to extract update archive".into()); }
                find_mewtflick_exe(&extract_dir).ok_or_else(|| "mewtflick.exe not found in release archive".to_string())?
            } else {
                dl_path.clone()
            };

            // Verify PE magic header ("MZ") and non-trivial binary size before staging
            let meta = std::fs::metadata(&exe_src).map_err(|_| "Could not inspect downloaded binary".to_string())?;
            if meta.len() < 512_000 { return Err("Downloaded update looks incomplete".into()); }
            let mut magic = [0u8; 2];
            {
                use std::io::Read;
                let mut f = std::fs::File::open(&exe_src).map_err(|_| "Could not read downloaded binary".to_string())?;
                f.read_exact(&mut magic).map_err(|_| "Downloaded binary is unreadable".to_string())?;
            }
            if &magic != b"MZ" { return Err("Downloaded file is not a valid Windows executable".into()); }

            set(UpdateDl::Working("Staging update…".into()));
            let staged = cur_exe.with_extension("exe.new");
            let backup = cur_exe.with_extension("exe.old");
            std::fs::copy(&exe_src, &staged).map_err(|_| "Could not write next to mewtflick.exe (check folder permissions)".to_string())?;

            let pid = std::process::id();
            let script_path = tmp_dir.join("apply.cmd");
            let script = format!(
                "@echo off\r\n\
                 set \"PID={pid}\"\r\n\
                 set \"CUR={cur}\"\r\n\
                 set \"NEW={new}\"\r\n\
                 set \"OLD={old}\"\r\n\
                 for /L %%i in (1,1,30) do (\r\n\
                   tasklist /FI \"PID eq %PID%\" 2>NUL | find \"%PID%\" >NUL || goto swap\r\n\
                   ping -n 2 127.0.0.1 >NUL\r\n\
                 )\r\n\
                 :swap\r\n\
                 del /f /q \"%OLD%\" >NUL 2>&1\r\n\
                 move /y \"%CUR%\" \"%OLD%\" >NUL 2>&1\r\n\
                 move /y \"%NEW%\" \"%CUR%\" >NUL 2>&1\r\n\
                 if exist \"%CUR%\" (\r\n\
                   del /f /q \"%OLD%\" >NUL 2>&1\r\n\
                   start \"\" \"%CUR%\"\r\n\
                 ) else (\r\n\
                   move /y \"%OLD%\" \"%CUR%\" >NUL 2>&1\r\n\
                 )\r\n\
                 rmdir /s /q \"{tmp}\" >NUL 2>&1\r\n",
                cur = cur_exe.display(),
                new = staged.display(),
                old = backup.display(),
                tmp = tmp_dir.display(),
            );
            std::fs::write(&script_path, script).map_err(|_| "Could not write updater script".to_string())?;
            std::process::Command::new("cmd.exe")
                .args(["/C", &script_path.display().to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|_| "Could not launch updater helper".to_string())?;
            Ok(())
        };
        match run() {
            Ok(()) => set(UpdateDl::ReadyToExit),
            Err(e) => set(UpdateDl::Error(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_art_is_only_asked_for_imdb_ids() {
        assert_eq!(imdb_art(&json!({ "id": "tt0903747:1:2" }), "logo"), "https://images.metahub.space/logo/medium/tt0903747/img");
        for id in ["", "tt", "kitsu:12", "tt12/../x", "tt12?a=b"] { assert!(imdb_art(&json!({ "id": id }), "logo").is_empty(), "{id}"); }
    }

    #[test]
    fn unaired_episodes_and_the_next_one() {
        let now = released("2027-01-05T02:00:00.000Z").unwrap();
        assert_eq!(now, (1_799_114_400, "5 Jan 2027".to_string()));
        assert_eq!(released("2027-13-05"), None);
        assert_eq!(released(""), None);
        let ep = |s: i64, e: i64, r: &str| json!({ "id": format!("tt1:{s}:{e}"), "season": s, "episode": e, "released": r });
        let vids = [ep(1, 3, "2027-01-12T02:00:00.000Z"), ep(1, 1, "2026-12-29"), ep(1, 2, "2027-01-05T02:00:00.000Z"), ep(1, 4, ""), ep(0, 1, "2028-01-01"), ep(0, 2, "")];
        let u = unaired(&vids, now.0);
        assert_eq!(u.len(), 3);
        assert_eq!(u["tt1:1:3"], "Airs 12 Jan 2027");
        assert_eq!(u["tt1:1:4"], "Not yet scheduled");
        assert_eq!(u["tt1:0:1"], "Airs 1 Jan 2028", "an unaired special does not hide the seasons");
        let m = json!({ "id": "tt1", "name": "Show", "videos": [ep(1, 1, "2020-01-01"), ep(1, 2, "2020-01-08"), ep(1, 3, "2999-01-01")] });
        assert_eq!(next_ep(&m, "series", "tt1:1:1", "1080p").unwrap().vid, "tt1:1:2");
        assert!(next_ep(&m, "series", "tt1:1:2", "1080p").is_none(), "never rolls into an unaired episode");
    }

    #[test]
    fn player_offers_follow_the_tv() {
        let sk = |l: &str, a: f64, b: f64| (l.to_string(), a, b);
        let skips = [sk("Skip Intro", 10.0, 70.0), sk("Skip Credits", 900.0, 1e9)];
        assert_eq!(offer(&skips, 20.0, 1000.0, true, false), Some(Offer::Skip("Skip Intro".into(), 70.0)));
        assert_eq!(offer(&skips, 500.0, 1000.0, true, false), None);
        assert_eq!(offer(&skips, 905.0, 1000.0, true, false), Some(Offer::UpNext));
        assert_eq!(offer(&skips, 905.0, 1000.0, true, true), None, "dismissed");
        assert_eq!(offer(&skips, 905.0, 1000.0, false, false), None, "nothing after the credits to skip to");
        assert_eq!(offer(&[sk("Skip Credits", 900.0, 950.0)], 905.0, 1000.0, false, false), Some(Offer::Skip("Skip Credits".into(), 950.0)));
        assert_eq!(offer(&[sk("Skip Credits", 100.0, 1e9)], 200.0, 1000.0, true, false), None, "credits in the first half are bad data");
        assert_eq!(offer(&[], 984.0, 1000.0, true, false), None);
        assert_eq!(offer(&[], 986.0, 1000.0, true, false), Some(Offer::UpNext));
        assert_eq!(offer(&[], 5.0, 0.0, true, false), None, "length not known yet");
    }

    #[test]
    fn scrobbles_once_per_change() {
        assert_eq!(scrobble_due("", false, 1.0, 100.0), Some("start"));
        assert_eq!(scrobble_due("", true, 1.0, 100.0), None);
        assert_eq!(scrobble_due("start", false, 5.0, 100.0), None);
        assert_eq!(scrobble_due("start", true, 5.0, 100.0), Some("pause"));
        assert_eq!(scrobble_due("pause", false, 5.0, 100.0), Some("start"));
        assert_eq!(scrobble_due("start", false, 91.0, 100.0), Some("stop"));
        assert_eq!(scrobble_due("stop", false, 5.0, 100.0), None);
    }

    fn mk_track(id: i64, lang: &str, title: &str, external: bool, ext_file: &str) -> Track {
        Track { id, kind: "sub".into(), lang: lang.into(), title: title.into(), selected: false, external, ext_file: ext_file.into(), codec: String::new(), ch: String::new(), default: false }
    }

    #[test]
    fn plan_sub_adds_selects_first_preferred_provider_track() {
        let subs = vec![
            json!({"lang": "eng", "url": "https://os.example/1.srt", "addonName": "OpenSubtitles", "label": "#1"}),
            json!({"lang": "spa", "url": "https://pop.example/es.vtt", "addonName": "🍿 Subtitles: Extended", "label": "#1"}),
            json!({"lang": "eng", "url": "https://pop.example/1.vtt", "addonName": "🍿 Subtitles: Extended", "label": "#1"}),
            json!({"lang": "eng", "url": "https://pop.example/2.vtt", "addonName": "🍿 Subtitles: Extended", "label": "#2"}),
            json!({"lang": "eng", "url": "https://pop.example/1.vtt", "addonName": "🍿 Subtitles: Extended", "label": "#1"}), // duplicate URL
        ];
        let plan = plan_sub_adds(&subs, "🍿 Subtitles: Extended", "eng", false);
        assert_eq!(plan, vec![
            ("https://pop.example/1.vtt".into(), "#1".into(), "select"),
            ("https://pop.example/2.vtt".into(), "#2".into(), "auto"),
            ("https://os.example/1.srt".into(), "#1".into(), "auto"),
        ]);
        // When Embedded is preferred, no external track uses "select"
        let emb_plan = plan_sub_adds(&subs, "Embedded", "eng", false);
        assert!(emb_plan.iter().all(|(_, _, flag)| *flag == "auto"));
        // ...unless the video has no track of its own in the language: then exactly the first one
        let flags: Vec<_> = plan_sub_adds(&subs, "Embedded", "eng", true).into_iter().map(|(_, _, f)| f).collect();
        assert_eq!(flags, ["select", "auto", "auto"]);
        // another language takes only its own rows, however the addon spells it
        assert_eq!(plan_sub_adds(&subs, "Embedded", "spa", true), vec![("https://pop.example/es.vtt".into(), "#1".into(), "select")]);
        assert_eq!(plan_sub_adds(&[json!({"lang": "fr", "url": "u", "label": "a"})], "", "fre", false), vec![("u".into(), "a".into(), "auto")]);
        assert!(plan_sub_adds(&subs, "Embedded", "ger", true).is_empty());
        // a video's own track is recognised in any spelling of the chosen language
        for l in ["fre", "fra", "fr", "FRE"] { assert_eq!(lang_name(l), lang_name("fre")) }
        for l in ["dut", "nld", "nl"] { assert_eq!(lang_name(l), "Dutch") }
    }

    #[test]
    fn preferred_sub_matches_by_url_over_duplicate_labels_and_picks_correctly() {
        let sources = vec![
            ("https://os.example/1.srt".into(), "#1".into(), "OpenSubtitles".into()),
            ("https://pop.example/1.vtt".into(), "#1".into(), "🍿 Subtitles: Extended".into()),
        ];
        let t_emb = mk_track(1, "English", "CR_English", false, "");
        let t_os = mk_track(2, "English", "#1", true, "https://os.example/1.srt");
        let t_pop = mk_track(3, "English", "#1", true, "https://pop.example/1.vtt");
        let list = [&t_emb, &t_os, &t_pop];

        assert!(!is_preferred_sub(&t_os, "🍿 Subtitles: Extended", &sources));
        assert!(is_preferred_sub(&t_pop, "🍿 Subtitles: Extended", &sources));
        assert_eq!(pick_preferred_sub(&list, "English", "🍿 Subtitles: Extended", &sources).map(|t| t.id), Some(3));
        assert_eq!(pick_preferred_sub(&list, "English", "Embedded", &sources).map(|t| t.id), Some(1));
        assert_eq!(pick_preferred_sub(&[&t_emb, &t_os], "English", "🍿 Subtitles: Extended", &sources).map(|t| t.id), Some(1));
    }

    #[test]
    fn sub_source_names_the_addon_and_its_list_position() {
        let sources = vec![
            ("https://os.example/1.srt".into(), "#1".into(), "OpenSubtitles".into()),
            ("https://pop.example/1.vtt".into(), "WEB-DL".into(), "🍿 Subtitles: Extended".into()),
            ("https://pop.example/2.vtt".into(), "FLUX".into(), "🍿 Subtitles: Extended".into()),
        ];
        assert_eq!(sub_source(&mk_track(5, "English", "#1", true, "https://pop.example/2.vtt"), &sources), Some((2, "🍿 Subtitles: Extended")));
        assert_eq!(sub_source(&mk_track(6, "English", "WEB-DL", true, ""), &sources), Some((1, "🍿 Subtitles: Extended"))); // no filename: falls back to the title
        assert_eq!(sub_source(&mk_track(7, "English", "Other", true, "https://x.example/9.srt"), &sources), None);
        assert_eq!(sub_source(&mk_track(1, "English", "CR_English", false, ""), &sources), None); // embedded
    }

    #[test]
    fn no_english_audio_enables_english_subs_when_off() {
        let a = |id, lang: &str| { let mut t = mk_track(id, lang, "", false, ""); t.kind = "audio".into(); t };
        assert!(needs_eng_subs_for_audio(&[a(1, "日本語")]), "Japanese-only audio triggers English subs");
        assert!(!needs_eng_subs_for_audio(&[a(1, "日本語"), a(2, "English")]), "dual audio with English does not");
        assert!(!needs_eng_subs_for_audio(&[a(1, "Unknown")]), "untagged audio leaves subs off");
        assert!(!needs_eng_subs_for_audio(&[]), "no audio tracks leaves subs off");
    }

    #[test]
    fn update_version_comparison_and_release_asset_parsing() {
        assert!(is_newer_version("v0.1.4", "0.1.3"));
        assert!(is_newer_version("v0.1.10", "0.1.9"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("v0.1.3", "0.1.3"));
        assert!(!is_newer_version("v0.1.2", "0.1.3"));

        let rel = parse_release_info(&json!({
            "tag_name": "v0.1.4",
            "html_url": "https://github.com/mewtcor/mewtflick/releases/tag/v0.1.4",
            "assets": [
                { "name": "checksums.txt", "browser_download_url": "https://example.com/checksums.txt" },
                { "name": "MewtFlick-windows-x64.zip", "browser_download_url": "https://example.com/MewtFlick-windows-x64.zip" }
            ]
        })).unwrap();
        assert_eq!(rel.tag, "v0.1.4");
        assert_eq!(rel.asset_name, "MewtFlick-windows-x64.zip");
        assert_eq!(rel.download_url.as_deref(), Some("https://example.com/MewtFlick-windows-x64.zip"));
    }

    #[test]
    fn audio_dsp_passport_and_cowatch_helpers() {
        assert_eq!(audio_dsp_spec(0), ("Cinema", ""));
        assert_eq!(audio_dsp_spec(1).0, "Night Mode");
        assert!(audio_dsp_spec(1).1.contains("acompressor"));
        assert_eq!(audio_dsp_spec(2).0, "Dialogue+");
        assert!(audio_dsp_spec(2).1.contains("equalizer"));

        assert_eq!(strictest_tier(&["adult", "teen"]), "teen");
        assert_eq!(strictest_tier(&["adult", "teen", "kids"]), "kids");
        assert_eq!(strictest_tier(&["adult"]), "adult");

        let lib = vec![
            json!({ "id": "tt1", "type": "movie", "progress": { "tt1": { "watched": true, "duration": 7200.0 } } }),
            json!({ "id": "tt2", "type": "series", "progress": { "tt2:1:1": { "watched": true, "duration": 1800.0 }, "tt2:1:2": { "watched": true, "duration": 1800.0 } } }),
            json!({ "id": "tt3", "type": "movie", "progress": { "tt3": { "watched": false, "time": 1800.0, "duration": 7200.0 } } }),
        ];
        let st = passport_stats(&lib);
        assert_eq!(st.movies_done, 1);
        assert_eq!(st.episodes_done, 2);
        assert_eq!(st.in_progress, 1);
        assert_eq!(st.watched_titles.len(), 2);
        assert!((st.est_hours - 3.5).abs() < 0.01);
    }
}


