// MewtFlick (Rust): lean Stremio-compatible player. Addon client + library + mpv launcher, no torrent engine.
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
#[cfg(test)]
use std::io::Read;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CONFIG: &str = "config.json";
const LIBRARY: &str = "library.json";
const PROFILES: &str = "profiles.json"; // viewer profiles (see "viewer profiles" below)
pub const MAIN_PROFILE: &str = "main";

struct Addon { base: String, manifest: Value, url: String, idx: usize } // idx = position in config.json; url never leaves State

pub struct State {
    config: Value,  // { mpv, addons: [url] }; a debrid addon URL contains the key, so it never leaves this struct
    tmdb_cache: HashMap<(String, String), Value>,
    shown: HashMap<String, HashMap<u32, Value>>, // collection query -> page -> response; keeps pages stable and free of repeats while browsing
    addons: Vec<Addon>,
    library: Value, // metaId -> { type, id, name, poster, updated, lastVideo, progress: { videoId: { time, duration, watched } } }
    profile: String, // the viewer profile in use: whose library (Continue Watching, ✓ marks, saved titles) and Trakt sign-in
    profiles: Vec<LocalProfile>,
    pin_tries: crate::pin::Tries,
}
pub type Shared = Arc<Mutex<State>>;
impl State {
    #[allow(dead_code)]
    pub fn addons_len(&self) -> usize { self.addons.len() }
    /// The library file of a profile: the main profile keeps library.json, as before profiles; another keeps library-<id>.json.
    fn lib_file_of(id: &str) -> String { if id == MAIN_PROFILE { LIBRARY.to_string() } else { format!("library-{id}.json") } }
    fn lib_file(&self) -> String { Self::lib_file_of(&self.profile) }
    /// Where a profile's Trakt sign-in lives in config.json: the main profile's at the top ("traktToken", "traktLast", as before
    /// profiles), another's under "profileTrakt": { <id>: { traktToken, traktLast } }. The Trakt app (client id, secret) is shared.
    fn tk_of(&mut self, id: &str) -> &mut Value { if id == MAIN_PROFILE { &mut self.config } else { &mut self.config["profileTrakt"][id] } }
    fn tk(&self) -> &Value { if self.profile == MAIN_PROFILE { &self.config } else { &self.config["profileTrakt"][&self.profile] } }
    /// My List of a profile (see my_list).
    fn mylist_file_of(id: &str) -> String { if id == MAIN_PROFILE { "mylist.json".into() } else { format!("mylist-{id}.json") } }
    fn is_main(&self) -> bool { self.profile == MAIN_PROFILE }
}

fn read_json(path: &str, fallback: Value) -> Value {
    fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(fallback)
}
fn write_json(path: &str, v: &Value) { let _ = fs::write(path, serde_json::to_string_pretty(v).unwrap()); }
pub fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64 }

fn edit_library(library: &mut Value, body: &Value) -> Result<bool, String> {
    if let Some(id) = body["remove"].as_str() {
        return Ok(library.as_object_mut().unwrap().remove(id).is_some());
    }
    let m = &body["add"];
    if m.is_null() { return Ok(false) }
    let mark = match &body["watched"] { // "Mark as watched" on an episode: the title is added like any other, then its episode gets the mark
        Value::Null => None,
        v => Some(v.as_str().filter(|v| !v.is_empty() && v.len() <= 200).ok_or("Invalid episode ID")?),
    };
    let id = m["id"].as_str().filter(|id| !id.is_empty()).ok_or("Missing library title ID")?;
    let typ = m["type"].as_str().filter(|t| matches!(*t, "movie" | "series")).ok_or("Invalid library title type")?;
    m["name"].as_str().filter(|name| !name.trim().is_empty()).ok_or("Missing library title name")?;
    let item = library.as_object_mut().unwrap().entry(id).or_insert_with(|| json!({"progress":{}}));
    for key in ["name", "poster", "sourceAddon"] {
        if !m[key].is_null() { item[key] = m[key].clone() }
    }
    item["id"] = json!(id); item["type"] = json!(typ); item["updated"] = json!(now_ms());
    if let Some(video) = mark {
        let p = &mut item["progress"][video];
        if !p.is_object() { *p = json!({ "time": 0, "duration": 0 }) }
        p["watched"] = json!(true);
    }
    Ok(true)
}

// ---- My List: the titles a profile saved, in mylist.json { list: [title], server }. The home server holds the list all apps share (its
// /api/list); this file is then the last answer, shown while the server is off, plus the titles only this PC can open (no IMDb id, such as
// Kitsu anime). `server` is the address this PC's own list was sent to: until that is the current server, the next call sends it, once.
fn list_card(m: &Value) -> Result<Value, String> {
    m["id"].as_str().filter(|id| !id.is_empty()).ok_or("Missing title ID")?;
    m["type"].as_str().filter(|t| matches!(*t, "movie" | "series")).ok_or("Only movies and series can be saved")?;
    m["name"].as_str().filter(|n| !n.trim().is_empty()).ok_or("Missing title name")?;
    let keep = ["type", "id", "name", "poster", "background", "description", "releaseInfo", "imdbRating", "genres", "sourceAddon"];
    Ok(Value::Object(keep.iter().filter(|k| !m[**k].is_null()).map(|k| (k.to_string(), m[*k].clone())).collect()))
}
#[allow(dead_code)]
fn list_shared(m: &Value) -> bool { m["id"].as_str().and_then(|i| i.strip_prefix("tt")).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) }

/// The list this PC starts with: library titles that were never played, which only the old "+ Add to library" button put there. A played
/// title may or may not have been saved, so it stays on the Library page only.
fn list_from_library(library: &Value) -> Vec<Value> {
    let mut v: Vec<&Value> = library.as_object().into_iter().flatten().map(|(_, i)| i)
        .filter(|i| i["lastVideo"].as_str().is_none_or(str::is_empty) && i["progress"].as_object().is_none_or(|p| p.is_empty())).collect();
    v.sort_by_key(|i| std::cmp::Reverse(i["updated"].as_u64().unwrap_or(0)));
    v.into_iter().filter_map(|i| list_card(i).ok()).collect()
}

fn list_change(list: &mut Vec<Value>, add: Vec<Value>, remove: Option<&str>) {
    list.retain(|x| x["id"].as_str() != remove && !add.iter().any(|m| m["id"] == x["id"]));
    list.splice(0..0, add);
}

/// /api/mylist: GET, or POST { add: title } | { remove: id }. Answers { list, stale }; stale: the server is off and this is the last copy.
fn my_list(st: &Shared, body: Option<&Value>) -> Result<Value, String> {
    let add = body.map(|b| &b["add"]).filter(|m| !m.is_null()).map(list_card).transpose()?;
    let remove = body.and_then(|b| b["remove"].as_str()).map(String::from);
    let (profile, file, saved) = {
        let s = st.lock().unwrap();
        let file = State::mylist_file_of(&s.profile);
        let mut saved = read_json(&file, Value::Null);
        if !saved["list"].is_array() { saved = json!({ "list": list_from_library(&s.library) }); write_json(&file, &saved) }
        (s.profile.clone(), file, saved)
    };
    let mut list: Vec<Value> = saved["list"].as_array().cloned().unwrap_or_default();
    list_change(&mut list, add.into_iter().collect(), remove.as_deref());
    let next = json!({ "list": list });
    if next != saved {
        let s = st.lock().unwrap();
        if s.profile != profile { return Err("The profile changed. Try again.".into()) }
        fs::write(&file, serde_json::to_string_pretty(&next).unwrap()).map_err(|_| "Could not save My List")?;
    }
    let filtered = desktop_filter_list(st, list, false);
    Ok(json!({ "list": filtered, "stale": false }))
}

/// The recent searches after searching for `q`: newest first, no repeats (any case), five at most.
fn add_recent(list: &Value, q: &str) -> Value {
    let old = list.as_array().into_iter().flatten().filter_map(|x| x.as_str()).filter(|x| x.to_lowercase() != q.to_lowercase());
    json!(std::iter::once(q).chain(old).take(5).collect::<Vec<_>>())
}

// ---- addon client ({base}/{resource}/{type}/{id}[/{extra}].json)
// MEWTFLICK_TRACE=1: one line per slow-start step in trace.log (addon names and durations only, never URLs)
pub fn trace(msg: &str) {
    if std::env::var_os("MEWTFLICK_TRACE").is_none() { return }
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open("trace.log") { let _ = writeln!(f, "{} {msg}", now_ms() % 100_000_000); }
}
fn base_of(url: &str) -> String {
    let no_query = url.split('?').next().unwrap();
    no_query.strip_suffix("/manifest.json").unwrap_or(no_query).to_string()
}
fn get_json(url: &str) -> Result<Value, String> {
    // never put the URL in errors: it may contain a debrid key
    let mut r = ureq::get(url).config().timeout_global(Some(Duration::from_secs(20))).build().call().map_err(|e| match e {
        ureq::Error::StatusCode(c) => format!("HTTP {c}"),
        _ => "request failed".to_string(),
    })?;
    let text = r.body_mut().read_to_string().map_err(|_| "bad response".to_string())?;
    serde_json::from_str(&text).map_err(|_| "not json".to_string())
}
// ---- transcode fallback: a Torrentio resolve link holds the Real-Debrid key, and its redirect target holds the file's unrestrict id
fn rd_key(url: &str) -> Option<&str> {
    url.split_once("/resolve/realdebrid/")?.1.split('/').next().filter(|k| !k.is_empty())
}
// the /d/ segment is the 13-character file id plus a server suffix that Real-Debrid's transcode API rejects (found on the TV app)
fn rd_id(location: &str) -> Option<&str> {
    location.split_once("/d/")?.1.split('/').next().and_then(|i| i.get(..13)).filter(|i| i.bytes().all(|b| b.is_ascii_alphanumeric()))
}
// every playable link, best first: 1080p ("high") then original quality, HLS ("apple") then progressive MP4. There is no "full" entry.
fn rd_pick(transcodes: &Value) -> Vec<String> {
    ["high", "original"].iter().flat_map(|q| ["apple", "liveMP4"].iter().filter_map(move |k| transcodes[*k][*q].as_str().map(String::from))).collect()
}
pub fn rd_transcode(url: &str) -> Result<String, String> {
    rd_transcodes(url)?.into_iter().next().ok_or_else(|| "Real-Debrid has no transcode for this file".to_string())
}
pub fn rd_transcodes(url: &str) -> Result<Vec<String>, String> {
    let (key, id) = rd_file(url)?;
    let links = rd_pick(&rd_get(&key, &format!("transcode/{id}"))?);
    if links.is_empty() { return Err("Real-Debrid has no transcode for this file".into()) }
    Ok(links)
}
/// The transcode links plus the file's audio codecs and languages from Real-Debrid's media info (e.g. ["eac3", "ac3"] and ["eng", "ita"];
/// empty when unknown; the order is not the file's). The web player uses the codecs to play the original file first when the browser
/// can decode its sound, and the languages to tell when a file has English sound next to another language.
#[allow(dead_code)]
pub fn rd_transcodes_audio(url: &str) -> Result<(Vec<String>, Vec<String>, Vec<String>), String> {
    let (key, id) = rd_file(url)?;
    let links = rd_pick(&rd_get(&key, &format!("transcode/{id}"))?);
    if links.is_empty() { return Err("Real-Debrid has no transcode for this file".into()) }
    let info = rd_get(&key, &format!("mediaInfos/{id}")).unwrap_or_default();
    Ok((links, rd_audio(&info), rd_audio_langs(&info)))
}
#[allow(dead_code)]
fn rd_audio(info: &Value) -> Vec<String> {
    info["details"]["audio"].as_object().into_iter().flat_map(|a| a.values()).filter_map(|t| t["codec"].as_str().map(str::to_lowercase)).collect()
}
// the tracks are keyed by language and number ("eng1", "rus2"); "und" when the file does not say
#[allow(dead_code)]
fn rd_audio_langs(info: &Value) -> Vec<String> {
    info["details"]["audio"].as_object().into_iter().flat_map(|a| a.keys()).map(|k| k.trim_end_matches(|c: char| c.is_ascii_digit()).to_lowercase()).collect()
}
// the Real-Debrid key and file id behind a Torrentio resolve link
fn rd_file(url: &str) -> Result<(String, String), String> {
    let key = rd_key(url).ok_or("Not a Real-Debrid stream")?;
    let hop = ureq::get(url).config().max_redirects(0).max_redirects_will_error(false).http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20))).build().call().map_err(|_| "request failed")?;
    let id = hop.headers().get("location").and_then(|l| l.to_str().ok()).and_then(rd_id).ok_or("Real-Debrid gave no download link")?;
    Ok((key.to_string(), id.to_string()))
}
// errors name only the status: the URL and key must not reach the screen or a log
fn rd_get(key: &str, path: &str) -> Result<Value, String> {
    let mut r = ureq::get(&format!("https://api.real-debrid.com/rest/1.0/streaming/{path}")).header("Authorization", format!("Bearer {key}"))
        .config().timeout_global(Some(Duration::from_secs(20))).build().call().map_err(|e| match e {
            ureq::Error::StatusCode(c) => format!("HTTP {c}"),
            _ => "request failed".to_string(),
        })?;
    let text = r.body_mut().read_to_string().map_err(|_| "bad response")?;
    serde_json::from_str(&text).map_err(|_| "not json".to_string())
}
// Stremio catalogue paging: later pages carry `skip=<items already loaded>` as an extra
fn catalog_url(base: &str, typ: &str, id: &str, skip: u32) -> String {
    let extra = if skip > 0 { format!("/skip={skip}") } else { String::new() };
    format!("{base}/catalog/{}/{}{extra}.json", enc(typ), enc(id))
}
fn tmdb_image(path: &Value, size: &str) -> Value {
    match path.as_str().filter(|p| p.starts_with('/') && !p.contains("..") && (p.ends_with(".jpg") || p.ends_with(".png")) && p[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))) {
        Some(p) => json!(format!("https://image.tmdb.org/t/p/{size}{p}")), None => Value::Null,
    }
}
fn tmdb_fields(v: &Value) -> Value {
    let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
    let cast: Vec<Value> = v["credits"]["cast"].as_array().into_iter().flatten().take(20).filter(|p| p["name"].as_str().is_some()).map(|p| json!({"name":p["name"],"portrait":tmdb_image(&p["profile_path"], "w185")})).collect();
    let directors: Vec<Value> = v["credits"]["crew"].as_array().into_iter().flatten().filter(|p| p["job"] == "Director").map(|p| p["name"].clone()).collect();
    let creators: Vec<Value> = list("created_by").iter().map(|p| p["name"].clone()).collect();
    let genres: Vec<Value> = list("genres").iter().filter_map(|g| g["name"].as_str().map(|name| json!(name))).collect();
    let languages: Vec<Value> = list("spoken_languages").iter().map(|p| p["english_name"].clone()).filter(Value::is_string).collect();
    let name = v.get("title").and_then(Value::as_str).filter(|name| !name.is_empty()).or_else(|| v["name"].as_str().filter(|name| !name.is_empty()));
    let trailers: Vec<Value> = v["videos"]["results"].as_array().into_iter().flatten().filter(|t| t["site"] == "YouTube" && t["type"] == "Trailer").filter_map(|t| t["key"].as_str()).filter(|id| id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))).map(|id| json!({"ytId":id})).collect();
    let rating = v["vote_average"].as_f64().filter(|r| (0.0..=10.0).contains(r) && v["vote_count"].as_u64().unwrap_or(0) > 0).map(|r| format!("{r:.1}"));
    let released = v.get("release_date").or(v.get("first_air_date")).cloned().unwrap_or(Value::Null);
    let release_info = released.as_str().and_then(|date| date.get(..4)).map(|year| json!(year));
    let runtime = v["runtime"].as_u64().map(|mins| format!("{mins} min")).or_else(|| list("episode_run_time").first().and_then(Value::as_u64).map(|mins| format!("{mins} min/episode")));
    json!({"name":name, "poster":tmdb_image(&v["poster_path"], "w500"), "background":tmdb_image(&v["backdrop_path"], "w1280"), "description":v["overview"], "tagline":v["tagline"], "genres":genres, "runtime":runtime, "releaseInfo":release_info, "cast":cast,"director":directors,"creator":creators,"language":languages,"released":released,"trailerStreams":trailers,"tmdbRating":rating})
}
pub fn valid_tmdb_id(typ: &str, id: &str) -> bool {
    matches!(typ, "movie" | "series") && id.starts_with("tt") && (7..=10).contains(&id[2..].len()) && id[2..].bytes().all(|b| b.is_ascii_digit())
}
fn tmdb_lookup(typ: &str, id: &str, mut fetch: impl FnMut(&str) -> Result<Value, String>) -> Result<Value, String> {
    if !valid_tmdb_id(typ, id) { return Ok(json!({})) }
    let found = fetch(&format!("find/{id}?external_source=imdb_id"))?;
    let results = if typ == "movie" { "movie_results" } else { "tv_results" };
    let Some(id) = found[results].as_array().and_then(|a| a.first()).and_then(|v| v["id"].as_u64()).filter(|id| *id > 0) else { return Ok(json!({})) };
    let resource = if typ == "movie" { "movie" } else { "tv" };
    fetch(&format!("{resource}/{id}?append_to_response=credits,videos")).map(|v| tmdb_fields(&v))
}
fn tmdb(st: &Shared, typ: &str, id: &str) -> Value {
    if !valid_tmdb_id(typ, id) { return json!({}) }
    let cache_key = (typ.to_owned(), id.to_owned());
    let key = { let s = st.lock().unwrap();
        if let Some(v) = s.tmdb_cache.get(&cache_key) { return v.clone() }
        s.config["tmdbApiKey"].as_str().unwrap_or("").to_owned()
    };
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) { return json!({}) }
    let Ok(fields) = tmdb_lookup(typ, id, |path| get_json(&format!("https://api.themoviedb.org/3/{path}&api_key={key}"))) else { return json!({}) };
    let mut s = st.lock().unwrap();
    if s.config["tmdbApiKey"].as_str() == Some(&key) {
        if s.tmdb_cache.len() >= 128 { s.tmdb_cache.clear() }
        s.tmdb_cache.insert(cache_key, fields.clone());
    }
    fields
}
// ---- "More like this" on a title page: TMDB's recommendations for the title, topped up from its "similar" list when there are few,
// as metas keyed by IMDb id (cards open the usual detail page). Titles without an IMDb id, and the title itself, are left out.
const SIMILAR_MAX: usize = 20;
// (metas, complete): complete is false when an IMDb lookup failed, so the answer is not cached and a later visit can fill the gaps.
fn similar_lookup(typ: &str, id: &str, fetch: impl Fn(&str) -> Result<Value, String> + Sync) -> Result<(Vec<Value>, bool), String> {
    if !valid_tmdb_id(typ, id) { return Ok((vec![], true)) }
    let found = fetch(&format!("find/{id}?external_source=imdb_id"))?;
    let (results, res) = if typ == "movie" { ("movie_results", "movie") } else { ("tv_results", "tv") };
    let Some(tid) = found[results].as_array().and_then(|a| a.first()).and_then(|v| v["id"].as_u64()).filter(|id| *id > 0) else { return Ok((vec![], true)) };
    let mut list: Vec<Value> = fetch(&format!("{res}/{tid}/recommendations?language=en-US&page=1"))?["results"].as_array().cloned().unwrap_or_default();
    if list.len() < 12 {
        if let Ok(more) = fetch(&format!("{res}/{tid}/similar?language=en-US&page=1")) { list.extend(more["results"].as_array().cloned().unwrap_or_default()) }
    }
    let mut seen = HashSet::from([tid]);
    let list: Vec<Value> = list.into_iter().filter(|r| r["id"].as_u64().is_some_and(|i| seen.insert(i)) && r["poster_path"].is_string()).take(SIMILAR_MAX + 4).collect();
    let looked = par(list.iter().filter_map(|r| r["id"].as_u64()).collect(), |t| {
        (t, fetch(&format!("{res}/{t}/external_ids?language=en-US")).ok().map(|v| v["imdb_id"].as_str().filter(|i| valid_tmdb_id(typ, i) && *i != id).map(String::from)))
    });
    let complete = looked.iter().all(|(_, i)| i.is_some());
    let ids: HashMap<u64, Option<String>> = looked.into_iter().map(|(t, i)| (t, i.flatten())).collect();
    let mut metas = trending_metas(typ, &Value::Array(list), |t| ids.get(&t).cloned().flatten());
    metas.truncate(SIMILAR_MAX);
    Ok((metas, complete))
}
fn similar(st: &Shared, typ: &str, id: &str) -> Result<Value, String> {
    let cache_key = ("similar".to_owned(), format!("{typ}:{id}"));
    let key = { let s = st.lock().unwrap();
        if let Some(v) = s.tmdb_cache.get(&cache_key) { return Ok(v.clone()) }
        s.config["tmdbApiKey"].as_str().unwrap_or("").trim().to_owned()
    };
    if key.is_empty() { return Ok(json!([])) } // no TMDB key: no row
    let (metas, complete) = similar_lookup(typ, id, |p| get_json(&format!("https://api.themoviedb.org/3/{p}&api_key={key}"))).map_err(|_| "TMDB request failed")?;
    let out = Value::Array(metas);
    let mut s = st.lock().unwrap();
    if complete && s.config["tmdbApiKey"].as_str().map(str::trim) == Some(key.as_str()) {
        if s.tmdb_cache.len() >= 128 { s.tmdb_cache.clear() }
        s.tmdb_cache.insert(cache_key, out.clone());
    }
    Ok(out)
}
// ---- trending / discover: TMDB lists mapped to Stremio-style metas keyed by IMDb id, so cards open the usual detail page
const TRENDING_PAGE: usize = 30; // items per page; TMDB's own pages hold 20
// TMDB pages that cover page `page` (1-based) of 30 items, and how many leading items of them to skip. TMDB stops at page 500, so page <= 333.
fn tmdb_pages(page: u32) -> (std::ops::RangeInclusive<u32>, usize) {
    let page = page.clamp(1, 333) as usize;
    let (start, end) = ((page - 1) * TRENDING_PAGE, page * TRENDING_PAGE - 1); // item indexes
    (((start / 20 + 1) as u32)..=((end / 20 + 1) as u32), start % 20)
}
fn page_count(total_results: u64) -> u64 { total_results.min(10_000).div_ceil(TRENDING_PAGE as u64).max(1) }
// yyyy-mm-dd (UTC) of a unix time, so "newest" can leave out titles that are not out yet.
pub(crate) fn ymd(unix_secs: u64) -> String {
    let z = unix_secs / 86_400 + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", yoe + era * 400 + u64::from(m <= 2), m, d)
}
// TMDB path (with a query, so the key can be appended with `&`). Genre and provider are numeric TMDB ids; anything else is rejected.
// `sort`: "" (trending when unfiltered, else popular), popular, trending (unfiltered only), newest, oldest, rating, boxoffice (movies only; series fall back to popular).
// The sort actually used for a request (None = not a known sort). "" is trending when unfiltered, else popular.
fn norm_sort(sort: &str, unfiltered: bool, res: &str) -> Option<&'static str> {
    Some(match (sort, unfiltered) {
        ("", true) | ("trending", true) => "trending",
        ("", false) | ("trending", false) | ("popular", _) => "popular",
        ("boxoffice", _) if res != "movie" => "popular",
        ("newest", _) => "newest", ("oldest", _) => "oldest", ("rating", _) => "rating", ("boxoffice", _) => "boxoffice",
        _ => return None,
    })
}
fn trending_path(typ: &str, genre: &str, provider: &str, region: &str, sort: &str, today: &str) -> Option<String> {
    let res = match typ { "movie" => "movie", "series" => "tv", _ => return None };
    let num = |s: &str| s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit());
    if !num(genre) || !num(provider) || (!provider.is_empty() && !(region.len() == 2 && region.bytes().all(|b| b.is_ascii_uppercase()))) { return None }
    let unfiltered = genre.is_empty() && provider.is_empty();
    let sort = norm_sort(sort, unfiltered, res)?;
    if sort == "trending" { return Some(format!("trending/{res}/week?language=en-US")) }
    let date = if res == "movie" { "primary_release_date" } else { "first_air_date" };
    let order = match sort { "newest" => format!("{date}.desc"), "oldest" => format!("{date}.asc"), "rating" => "vote_average.desc".into(), "boxoffice" => "revenue.desc".into(), _ => "popularity.desc".into() };
    let mut p = format!("discover/{res}?sort_by={order}&language=en-US");
    match sort { "newest" => p += &format!("&{date}.lte={today}"), "oldest" => p += "&vote_count.gte=50", "rating" => p += "&vote_count.gte=300", _ => {} }
    if !genre.is_empty() { p += &format!("&with_genres={genre}") }
    if !provider.is_empty() { p += &format!("&with_watch_providers={provider}&watch_region={region}") }
    Some(p)
}
// TMDB key and region from config.json (region defaults to US), and one TMDB call: for the server's Home rails (rails.rs)
#[allow(dead_code)] // server only
pub fn tmdb_conf(st: &Shared) -> (String, String) {
    let s = st.lock().unwrap();
    (s.config["tmdbApiKey"].as_str().unwrap_or("").trim().to_owned(), s.config["region"].as_str().unwrap_or("US").to_ascii_uppercase())
}
#[allow(dead_code)] // optional MDBList API key for Common Sense Media age ratings
pub fn mdblist_key(st: &Shared) -> String {
    st.lock().unwrap().config["mdblistApiKey"].as_str().unwrap_or("").trim().to_owned()
}
#[allow(dead_code)]
pub fn tmdb_get(key: &str, path: &str) -> Result<Value, String> { get_json(&format!("https://api.themoviedb.org/3/{path}&api_key={key}")) }
fn trending_metas(typ: &str, results: &Value, imdb: impl Fn(u64) -> Option<String>) -> Vec<Value> {
    results.as_array().into_iter().flatten().take(TRENDING_PAGE).filter_map(|r| {
        let id = imdb(r["id"].as_u64()?)?;
        let f = tmdb_fields(r);
        Some(json!({"id":id, "type":typ, "name":f["name"], "poster":f["poster"], "background":f["background"], "releaseInfo":f["releaseInfo"]}))
    }).collect()
}
fn provider_meta(id: &str) -> Option<(&'static str, &'static [&'static str], &'static [&'static str])> {
    Some(match id {
        "8" => ("Netflix", &["nfx", "netflix"], &["netflix"]),
        "9" => ("Prime Video", &["amp", "prv", "prime", "amazon"], &["prime video", "amazon prime", "prime"]),
        "350" => ("Apple TV+", &["atp", "atv", "apple"], &["apple tv", "apple"]),
        "337" => ("Disney+", &["dnp", "dsnp", "disney"], &["disney+", "disney plus", "disney"]),
        "15" => ("Hulu", &["hlu", "hulu"], &["hulu"]),
        "1899" => ("Max", &["hbm", "max", "hbo"], &["hbo max", "max"]),
        "531" => ("Paramount+", &["pmp", "paramount"], &["paramount+", "paramount plus", "paramount"]),
        "386" => ("Peacock", &["pcp", "pck", "peacock"], &["peacock"]),
        "283" => ("Crunchyroll", &["cru", "cr", "crunchyroll"], &["crunchyroll"]),
        "73" => ("Tubi", &["tub", "tubi"], &["tubi"]),
        "99" => ("Shudder", &["shd", "shudder"], &["shudder"]),
        "11" => ("Mubi", &["mbi", "mubi"], &["mubi"]),
        "430" => ("HIDIVE", &["hdv", "hidive"], &["hidive"]),
        _ => return None,
    })
}
fn genre_name_from_tmdb(id: &str) -> Option<&'static str> {
    Some(match id {
        "28" | "10759" => "Action",
        "12" => "Adventure",
        "16" => "Animation",
        "35" => "Comedy",
        "80" => "Crime",
        "99" => "Documentary",
        "18" => "Drama",
        "14" => "Fantasy",
        "10751" => "Family",
        "10762" => "Kids",
        "27" => "Horror",
        "9648" => "Mystery",
        "10749" => "Romance",
        "878" | "10765" => "Sci-Fi",
        "53" => "Thriller",
        _ => return None,
    })
}
pub fn catalog_matches_provider(c: &Value, provider: &str) -> bool {
    let Some((_, ids, names)) = provider_meta(provider) else { return false };
    let cid = c["id"].as_str().unwrap_or("").to_ascii_lowercase();
    if cid.split(['.', '_', '-', ':', '/']).any(|tok| ids.contains(&tok)) { return true }
    let cname = c["name"].as_str().unwrap_or("").to_ascii_lowercase();
    names.iter().any(|&pat| {
        if pat == "max" { cname == "max" || cname.split_whitespace().any(|w| w == "max") }
        else { cname.contains(pat) }
    })
}
fn catalog_genre_option(c: &Value, want: &str) -> Option<String> {
    let wl = want.to_ascii_lowercase();
    let opts = c["extra"].as_array().into_iter().flatten()
        .find(|e| e["name"] == "genre")
        .and_then(|e| e["options"].as_array())?;
    opts.iter().filter_map(Value::as_str).find(|o| {
        let ol = o.to_ascii_lowercase();
        ol == wl || (wl == "sci-fi" && (ol == "science fiction" || ol == "sci-fi & fantasy")) || (wl == "action" && ol == "action & adventure")
    }).map(String::from)
}
fn trending_from_addons(st: &Shared, typ: &str, genre: &str, provider: &str, sort: &str, page: u32) -> Result<Value, String> {
    let page = page.clamp(1, 333);
    let picked: Option<(String, usize, String, bool, Option<String>)> = {
        let s = st.lock().unwrap();
        let enabled: Vec<&Addon> = s.addons.iter().filter(|a| !is_off(&s.config, &a.url)).collect();
        let mut found = None;
        if !provider.is_empty() {
            for a in &enabled {
                if let Some(c) = a.manifest["catalogs"].as_array().into_iter().flatten()
                    .find(|c| c["type"] == typ && !needs_extra(c) && catalog_matches_provider(c, provider))
                {
                    let gopt = genre_name_from_tmdb(genre).and_then(|gn| catalog_genre_option(c, gn));
                    found = Some((a.base.clone(), a.idx, c["id"].as_str().unwrap_or("").to_string(), has_extra(c, "skip"), gopt));
                    break;
                }
            }
        } else {
            // Prefer Cinemeta's "top" catalogue, then any enabled catalogue for `typ`
            let mut candidates: Vec<(&Addon, &Value)> = Vec::new();
            for a in &enabled {
                for c in a.manifest["catalogs"].as_array().into_iter().flatten() {
                    if c["type"] == typ && !needs_extra(c) { candidates.push((a, c)); }
                }
            }
            candidates.sort_by_key(|(a, c)| {
                let is_cine = a.manifest["name"].as_str().unwrap_or("").to_ascii_lowercase().contains("cinemeta");
                let is_top = c["id"] == "top";
                (!(is_cine && is_top), !is_top)
            });
            if let Some((a, c)) = candidates.first() {
                let gopt = genre_name_from_tmdb(genre).and_then(|gn| catalog_genre_option(c, gn));
                found = Some((a.base.clone(), a.idx, c["id"].as_str().unwrap_or("").to_string(), has_extra(c, "skip"), gopt));
            }
        }
        found
    };
    let Some((base, idx, cid, can_skip, genre_opt)) = picked else {
        if !provider.is_empty() {
            let name = provider_meta(provider).map_or("this service", |p| p.0);
            let kind = if typ == "series" { "series" } else { "movie" };
            return Err(format!("No installed addon has a {name} {kind} catalogue. Enable it in Streaming Catalogs (Addons) or add a TMDB key in Settings."));
        }
        return Err("No catalogue addon found. Install Cinemeta / Streaming Catalogs in Addons or add a TMDB key in Settings.".into());
    };
    let mut extras = Vec::new();
    if let Some(ref gval) = genre_opt { extras.push(format!("genre={}", enc(gval))); }
    let skip = (page.saturating_sub(1) as usize) * TRENDING_PAGE;
    if can_skip && skip > 0 { extras.push(format!("skip={skip}")); }
    let extra_seg = if extras.is_empty() { String::new() } else { format!("/{}", extras.join("&")) };
    let url = format!("{base}/catalog/{}/{}{extra_seg}.json", enc(typ), enc(&cid));
    let res = get_json(&url)?;
    let mut items: Vec<Value> = res["metas"].as_array().cloned().unwrap_or_default().into_iter().map(|mut m| {
        m["sourceAddon"] = json!(idx);
        m
    }).collect();
    if !genre.is_empty() && genre_opt.is_none() {
        if let Some(gn) = genre_name_from_tmdb(genre) {
            let gl = gn.to_ascii_lowercase();
            items.retain(|m| m["genres"].as_array().is_some_and(|gs| gs.iter().filter_map(Value::as_str).any(|g| {
                let x = g.to_ascii_lowercase();
                x == gl || (gl == "sci-fi" && x.contains("sci")) || (gl == "action" && x.contains("action"))
            })));
        }
    }
    match sort {
        "newest" => items.sort_by(|a, b| b["releaseInfo"].as_str().unwrap_or("").cmp(a["releaseInfo"].as_str().unwrap_or(""))),
        "oldest" => items.sort_by(|a, b| a["releaseInfo"].as_str().unwrap_or("9999").cmp(b["releaseInfo"].as_str().unwrap_or("9999"))),
        "rating" => items.sort_by(|a, b| {
            let ra = a["imdbRating"].as_str().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
            let rb = b["imdbRating"].as_str().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
            rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal)
        }),
        _ => {}
    }
    let pages = if can_skip {
        if items.len() >= TRENDING_PAGE { page + 1 } else { page }
    } else {
        let total = items.len();
        let total_pages = (total.div_ceil(TRENDING_PAGE)).max(1) as u32;
        items = items.into_iter().skip(skip).take(TRENDING_PAGE).collect();
        total_pages
    };
    let used = if sort.is_empty() { "popular" } else { sort };
    Ok(json!({ "items": items, "page": page, "pages": pages, "sort": used, "source": "addon" }))
}
fn tier_trending_path(typ: &str, genre: &str, provider: &str, region: &str, sort: &str, today: &str, tier: &str) -> Option<String> {
    if tier != "kids" && tier != "teen" {
        return trending_path(typ, genre, provider, region, sort, today);
    }
    let discover_sort = if sort.is_empty() || sort == "trending" { "popular" } else { sort };
    let mut p = trending_path(typ, genre, provider, region, discover_sort, today)?;
    if tier == "kids" {
        if typ == "movie" {
            p += "&certification_country=US&certification.lte=PG&without_genres=27,53,80";
            if genre.is_empty() { p += "&with_genres=10751|16"; }
        } else {
            p += "&without_genres=80,10768";
            if genre.is_empty() { p += "&with_genres=10762|16|10751"; }
        }
    } else if tier == "teen" && typ == "movie" {
        p += "&certification_country=US&certification.lte=PG-13";
    }
    Some(p)
}
fn trending(st: &Shared, typ: &str, genre: &str, provider: &str, sort: &str, page: u32, remember: bool) -> Result<Value, String> {
    let tier = active_tier();
    let (key, region) = { let s = st.lock().unwrap();
        (s.config["tmdbApiKey"].as_str().unwrap_or("").to_owned(), s.config["region"].as_str().unwrap_or("US").to_ascii_uppercase())
    };
    if key.is_empty() {
        let g = if genre.is_empty() && provider.is_empty() && tier == "kids" { "16" } else { genre };
        return trending_from_addons(st, typ, g, provider, sort, page);
    }
    // Collection pages remember the last chosen sort in config ("collectionSort"); a stored sort that does not fit this list falls back to the default.
    let (unfiltered, kind) = (genre.is_empty() && provider.is_empty(), if typ == "movie" { "movie" } else { "tv" });
    let stored = st.lock().unwrap().config["collectionSort"].as_str().unwrap_or("").to_string();
    let want = if remember && sort.is_empty() && norm_sort(&stored, unfiltered, kind).is_some() { stored.clone() } else { sort.to_string() };
    let used = norm_sort(&want, unfiltered, kind).ok_or("Bad trending request")?;
    if remember && !sort.is_empty() && stored != sort { let mut s = st.lock().unwrap(); s.config["collectionSort"] = json!(sort); write_json(CONFIG, &s.config); }
    let path = tier_trending_path(typ, genre, provider, &region, &want, &ymd(now_ms() / 1000), &tier).ok_or("Bad trending request")?;
    let get = |p: &str| get_json(&format!("https://api.themoviedb.org/3/{p}&api_key={key}"));
    let page = page.clamp(1, 333);
    let shown_key = format!("{tier}|{typ}|{genre}|{provider}|{region}|{used}");
    if let Some(hit) = st.lock().unwrap().shown.get(&shown_key).and_then(|p| p.get(&page)) { return Ok(hit.clone()) }
    let (range, skip) = tmdb_pages(page);
    let mut lists = par(range.collect::<Vec<u32>>(), |n| (n, get(&format!("{path}&page={n}"))));
    lists.sort_by_key(|(n, _)| *n);
    let (mut results, mut total) = (Vec::new(), 0);
    for (_, list) in lists {
        let list = list.map_err(|_| "TMDB request failed")?;
        total = list["total_results"].as_u64().unwrap_or(0);
        results.extend(list["results"].as_array().cloned().unwrap_or_default());
    }
    // TMDB's ranking shifts between calls, so neighbouring pages can repeat a title; keep the first copy.
    let mut seen = std::collections::HashSet::new();
    let results: Vec<Value> = results.into_iter().filter(|r| seen.insert(r["id"].as_u64())).skip(skip).take(TRENDING_PAGE).collect();
    let res = if typ == "movie" { "movie" } else { "tv" };
    let cache_kind = format!("tmdbid-{typ}");
    let ids: Vec<u64> = results.iter().filter_map(|r| r["id"].as_u64()).collect();
    let known: HashMap<u64, Option<String>> = { let s = st.lock().unwrap();
        ids.iter().filter_map(|id| s.tmdb_cache.get(&(cache_kind.clone(), id.to_string())).map(|v| (*id, v["imdb"].as_str().map(String::from)))).collect()
    };
    let fetched = par(ids.iter().filter(|id| !known.contains_key(id)).copied().collect(), |id| {
        let imdb = get(&format!("{res}/{id}/external_ids?language=en-US")).ok().map(|v| v["imdb_id"].as_str().filter(|i| valid_tmdb_id(typ, i)).map(String::from)); // None = the request failed: not cached, so a retry can succeed
        (id, imdb)
    });
    { let mut s = st.lock().unwrap();
        if s.tmdb_cache.len() >= 128 { s.tmdb_cache.clear() }
        for (id, imdb) in &fetched { if let Some(imdb) = imdb { s.tmdb_cache.insert((cache_kind.clone(), id.to_string()), json!({"imdb": imdb})); } }
    }
    let failed = fetched.iter().any(|(_, imdb)| imdb.is_none()); // a page with a failed lookup is not remembered, so a retry can fill it
    let all: HashMap<u64, Option<String>> = known.into_iter().chain(fetched.into_iter().filter_map(|(id, i)| i.map(|i| (id, i)))).collect();
    let items = trending_metas(typ, &Value::Array(results), |id| all.get(&id).cloned().flatten());
    // Leave out titles already shown on another page of this collection (TMDB reorders between calls, so pages overlap).
    let mut s = st.lock().unwrap();
    if s.shown.len() >= 32 { s.shown.clear() }
    let pages = s.shown.entry(shown_key).or_default();
    let mut seen: std::collections::HashSet<String> = pages.iter().filter(|(p, _)| **p != page)
        .flat_map(|(_, v)| v["items"].as_array().into_iter().flatten()).filter_map(|i| i["id"].as_str().map(String::from)).collect();
    let items: Vec<Value> = items.into_iter().filter(|i| i["id"].as_str().map_or(true, |id| seen.insert(id.to_owned()))).collect();
    let out = json!({"items": items, "page": page, "pages": page_count(total), "sort": used});
    if !failed { pages.insert(page, out.clone()); }
    Ok(out)
}

fn is_off(config: &Value, url: &str) -> bool { config["off"].as_array().is_some_and(|o| o.iter().any(|u| u == url)) }
// A configured install keeps its settings in the URL (host/<config>/manifest.json), so it never equals the catalogue's plain host/manifest.json
fn is_same_addon(installed: &str, catalogue: &str) -> bool {
    let installed = installed.split('?').next().unwrap_or(installed);
    installed == catalogue || (installed.ends_with("/manifest.json") && catalogue.matches('/').count() == 3 && url_host(installed).is_some() && url_host(installed) == url_host(catalogue))
}
fn url_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = host_port.split(':').next()?;
    if host.is_empty() { None } else { Some(host) }
}
fn stream_provider_allowed(hosts: Option<&Value>, addon: &Addon) -> bool {
    let Some(hosts) = hosts else { return true };
    let Some(host) = url_host(&addon.base) else { return false };
    hosts.as_array().is_some_and(|hosts| hosts.iter().any(|allowed|
        allowed.as_str().is_some_and(|allowed| allowed.eq_ignore_ascii_case(host))))
}
// The one exemption to streamProviderHosts: Nuvio Live Sports serves plain HLS links (no Real-Debrid), and only for its own event ids.
fn nuvio_live(addon: &Addon, id: &str) -> bool { id.starts_with("nuvio_sport_") && url_host(&addon.base).is_some_and(|host| host.eq_ignore_ascii_case("nuviosports.xyz")) }
// Local Live TV addon exemption for its own game ids. Games never enter the library or resume lists.
fn livetv_game(id: &str) -> bool { id.starts_with("livetv:game:") }
fn livetv_local(addon: &Addon, id: &str) -> bool { livetv_game(id) && url_host(&addon.base).is_some_and(|host| host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")) }
fn torrentio_id(id: &str) -> bool { id.strip_prefix("tt").is_some_and(|digits| digits.len() >= 5 && digits.bytes().all(|b| b.is_ascii_digit())) }
fn addon_order(config: &Value) -> Vec<Value> {
    let installed = config["addons"].as_array().cloned().unwrap_or_default();
    let mut order = Vec::new();
    for url in config["addonOrder"].as_array().into_iter().flatten().chain(installed.iter()) {
        if installed.contains(url) && !order.contains(url) { order.push(url.clone()); }
    }
    order
}
fn sort_addons(st: &mut State) {
    let order = addon_order(&st.config);
    st.addons.sort_by_key(|a| order.iter().position(|u| u == &a.url).unwrap_or(usize::MAX));
}
fn move_addon(st: &mut State, movement: &Value) -> Result<(), String> {
    let idx = movement["idx"].as_u64().and_then(|i| usize::try_from(i).ok()).ok_or("bad addon move")?;
    let before = movement["before"].as_u64().and_then(|i| usize::try_from(i).ok()).ok_or("bad addon move")?;
    let after = match movement.get("after") { None => false, Some(value) => value.as_bool().ok_or("bad addon move")? };
    if !st.addons.iter().any(|a| a.idx == idx) || !st.addons.iter().any(|a| a.idx == before) { return Err("bad addon move".into()) }
    let mut order = addon_order(&st.config);
    if idx != before {
        let url = st.config["addons"][idx].clone();
        let target = st.config["addons"][before].clone();
        order.retain(|u| u != &url);
        let position = order.iter().position(|u| u == &target).ok_or("bad addon move")?;
        order.insert(position + usize::from(after), url);
    }
    st.config["addonOrder"] = json!(order);
    sort_addons(st);
    Ok(())
}
fn save_addon_move(st: &mut State, movement: &Value, path: &str) -> Result<(), String> {
    let previous = st.config.clone();
    move_addon(st, movement)?;
    if fs::write(path, serde_json::to_string_pretty(&st.config).unwrap()).is_err() {
        st.config = previous;
        sort_addons(st);
        return Err("could not save addon order".into())
    }
    Ok(())
}
pub fn load_addons(st: &mut State) {
    let urls: Vec<String> = st.config["addons"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect();
    let results = par(urls.into_iter().enumerate().collect(), |(idx, u)| match get_json(&u) {
        Ok(m) => Some(Addon { base: base_of(&u), manifest: m, url: u, idx }),
        Err(e) => { eprintln!("addon failed to load ({}): {e}", url_host(&u).unwrap_or("addon")); None }
    });
    st.addons = results.into_iter().flatten().collect();
    sort_addons(st);
}
fn is_loopback_addon(url: &str) -> bool {
    url_host(url).is_some_and(|h| h == "127.0.0.1" || h.eq_ignore_ascii_case("localhost"))
}
/// Configured, enabled, non-loopback addon URLs that failed to load (e.g. DNS/network wasn't ready at boot).
fn missing_addon_urls(st: &State) -> Vec<(usize, String)> {
    st.config["addons"].as_array().into_iter().flatten().enumerate()
        .filter_map(|(idx, u)| u.as_str().map(|s| (idx, s.to_string())))
        .filter(|(_, u)| !is_off(&st.config, u) && !is_loopback_addon(u) && !st.addons.iter().any(|a| a.url == *u))
        .collect()
}
pub fn has_missing_addons(st: &Shared) -> bool { !missing_addon_urls(&st.lock().unwrap()).is_empty() }
fn retry_missing_addons_with(st: &Shared, fetch: impl Fn(&str) -> Result<Value, String> + Sync) -> usize {
    static RETRY_LOCK: Mutex<()> = Mutex::new(());
    let _guard = RETRY_LOCK.lock().unwrap();
    let missing = missing_addon_urls(&st.lock().unwrap());
    if missing.is_empty() { return 0 }
    let loaded: Vec<Addon> = par(missing, |(idx, u)| match fetch(&u) {
        Ok(m) => {
            let base = base_of(&u);
            println!("addon loaded on retry: {} ({})", m["name"].as_str().unwrap_or("addon"), url_host(&u).unwrap_or("addon"));
            Some(Addon { base, manifest: m, url: u, idx })
        }
        Err(e) => { eprintln!("addon retry failed ({}): {e}", url_host(&u).unwrap_or("addon")); None }
    }).into_iter().flatten().collect();
    if loaded.is_empty() { return 0 }
    let mut s = st.lock().unwrap();
    let mut added = 0;
    for mut a in loaded {
        let pos = s.config["addons"].as_array().and_then(|arr| arr.iter().position(|u| u.as_str() == Some(&a.url)));
        if let Some(idx) = pos {
            if !s.addons.iter().any(|x| x.url == a.url) {
                a.idx = idx;
                s.addons.push(a);
                added += 1;
            }
        }
    }
    if added > 0 { sort_addons(&mut s) }
    added
}
/// Retries any configured remote addons that failed to load at startup, without holding the state lock during network I/O.
pub fn retry_missing_addons(st: &Shared) -> usize { retry_missing_addons_with(st, get_json) }
// Start the local Live TV addon (optional) from config "liveTvDir" and wait for its port. Port 3000 is assumed, matching the addon URL in config.json.
fn start_livetv(st: &Shared) {
    let up = || std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], 3000).into(), Duration::from_millis(300)).is_ok();
    let dir = st.lock().unwrap().config["liveTvDir"].as_str().map(String::from);
    let Some(dir) = dir else { eprintln!("Live TV: set liveTvDir in config.json"); return };
    if up() { return }
    let mut cmd = Command::new("node");
    cmd.arg("src/server.js").current_dir(&dir);
    #[cfg(windows)] { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); } // CREATE_NO_WINDOW
    let spawned = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    if let Err(e) = spawned { eprintln!("Live TV: cannot start server in {dir}: {e}"); return }
    for _ in 0..20 { if up() { return } thread::sleep(Duration::from_millis(500)) }
}
// ---- Real-Debrid quick setup helper for Torrentio
fn with_rd_key(url: &str, key: &str) -> String {
    let cfg = url.strip_suffix("/manifest.json").and_then(|u| u.split_once("strem.fun/")).map_or("", |x| x.1);
    let mut parts: Vec<String> = cfg.split('|').filter(|s| !s.is_empty() && !s.starts_with("realdebrid=")).map(String::from).collect();
    if !key.is_empty() { parts.push(format!("realdebrid={key}")) }
    if parts.is_empty() { "https://torrentio.strem.fun/manifest.json".into() } else { format!("https://torrentio.strem.fun/{}/manifest.json", parts.join("|")) }
}
fn is_torrentio(url: &str) -> bool { url_host(url).is_some_and(|h| h.eq_ignore_ascii_case("torrentio.strem.fun")) }
// Settings: the Real-Debrid key lives in the Torrentio addon URL. Rewrite every Torrentio URL with the new key, keeping its place and on/off state.
// Returns false when no Torrentio addon is installed.
fn set_rd_key(config: &mut Value, key: &str) -> bool {
    let old: Vec<String> = config["addons"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).filter(|u| is_torrentio(u)).map(String::from).collect();
    for field in ["addons", "addonOrder", "off"] {
        for u in config[field].as_array_mut().into_iter().flatten() {
            if let Some(url) = u.as_str().filter(|x| old.iter().any(|o| o == x)) { *u = json!(with_rd_key(url, key)) }
        }
    }
    !old.is_empty()
}
fn rd_configured(config: &Value) -> bool {
    config["addons"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).any(|u| is_torrentio(u) && u.contains("realdebrid=") && !u.contains("realdebrid=/") && !u.contains("realdebrid=|"))
}

// ---- Local profile & parental controls state (standalone desktop)
static ACTIVE_PROF: Mutex<(String, String)> = Mutex::new((String::new(), String::new())); // (profile_id, age_tier)
static COWATCH_TIER: Mutex<Option<String>> = Mutex::new(None); // optional stricter tier when co-watching with family profiles
static LOCAL_AGES: std::sync::OnceLock<crate::age_tier::Ages> = std::sync::OnceLock::new();
fn local_ages() -> &'static crate::age_tier::Ages { LOCAL_AGES.get_or_init(crate::age_tier::Ages::load) }
fn active_prof_id() -> String {
    let p = ACTIVE_PROF.lock().unwrap();
    if p.0.is_empty() { MAIN_PROFILE.into() } else { p.0.clone() }
}
pub fn set_cowatch_tier(tier: Option<&str>) {
    let mut cw = COWATCH_TIER.lock().unwrap();
    *cw = tier.and_then(|t| match t.trim() {
        "kids" => Some("kids".into()),
        "teen" | "preteen" => Some("teen".into()),
        _ => None,
    });
}
fn active_tier() -> String {
    let base = {
        let p = ACTIVE_PROF.lock().unwrap();
        if p.0.is_empty() || p.0 == MAIN_PROFILE || p.1.is_empty() { "adult".to_string() } else { p.1.clone() }
    };
    let cw = COWATCH_TIER.lock().unwrap().clone();
    let r_base = crate::age_tier::rank(&base).unwrap_or(crate::age_tier::ADULT);
    let r_cw = cw.as_deref().and_then(crate::age_tier::rank).unwrap_or(crate::age_tier::ADULT);
    match r_base.min(r_cw) {
        crate::age_tier::KIDS => "kids".into(),
        crate::age_tier::TEEN => "teen".into(),
        _ => "adult".into(),
    }
}
pub fn cowatch_watched_ids(st: &Shared, ids: &[String]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let cur = st.lock().unwrap().profile.clone();
    for pid in std::iter::once(&cur).chain(ids.iter()) {
        let lib = read_json(&State::lib_file_of(pid), json!({}));
        for item in lib.as_object().into_iter().flat_map(|o| o.values()) {
            let id = item["id"].as_str().unwrap_or("");
            if id.is_empty() { continue; }
            let last = item["lastVideo"].as_str().unwrap_or(id);
            let done = item["progress"][last]["watched"] == true
                || (item["type"].as_str() == Some("movie") && item["progress"].as_object().is_some_and(|p| p.values().any(|v| v["watched"] == true)));
            if done { out.insert(id.to_string()); }
        }
    }
    out
}
fn is_desktop_restricted() -> bool { active_tier() != "adult" }
fn set_active_prof(id: &str, tier: &str) {
    let mut p = ACTIVE_PROF.lock().unwrap();
    let norm = if tier == "preteen" { "teen" } else if tier.is_empty() { "adult" } else { tier };
    p.0 = id.to_string();
    p.1 = norm.to_string();
}

/// Keyless genre safety fallback used only when no TMDB API key is configured and a title has no cached rating.
fn keyless_tier_genre_ok(m: &Value, tier: u8) -> bool {
    let gs: Vec<String> = m["genres"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).map(|g| g.trim().to_ascii_lowercase()).collect();
    if gs.is_empty() { return false; }
    let bad = |list: &[&str]| gs.iter().any(|g| list.iter().any(|b| g.contains(b)));
    if tier == crate::age_tier::KIDS {
        let safe = gs.iter().any(|g| g.contains("animation") || g.contains("family") || g.contains("kids"));
        safe && !bad(&["horror", "thriller", "crime", "war", "mystery", "film-noir", "adult", "erotic"])
    } else if tier == crate::age_tier::TEEN {
        !bad(&["horror", "adult", "erotic", "film-noir"])
    } else {
        true
    }
}

/// Filters a desktop list through local age_tier.rs.
fn desktop_filter_list(st: &Shared, items: Vec<Value>, search_mode: bool) -> Vec<Value> {
    if !is_desktop_restricted() || items.is_empty() { return items }
    let pid = active_prof_id();
    let tier = crate::age_tier::rank(&active_tier()).unwrap_or(crate::age_tier::ADULT);
    let has_tmdb = !st.lock().unwrap().config["tmdbApiKey"].as_str().unwrap_or("").is_empty();
    let ages = local_ages();
    let mut out = Vec::new();
    for mut m in items {
        let typ = m["type"].as_str().unwrap_or("movie").to_string();
        let id = m["id"].as_str().unwrap_or("").to_string();
        if !torrentio_id(id.split(':').next().unwrap_or("")) {
            if search_mode || tier != crate::age_tier::KIDS { out.push(m); }
            continue;
        }
        let v = ages.verdict(st, &pid, tier, &typ, &id);
        // Without a TMDB key, unrated addon titles have no rating lookup: use safe genre filtering.
        if !has_tmdb && !v.hide_in_search && v.source == "unrated" {
            if keyless_tier_genre_ok(&m, tier) {
                out.push(m);
            }
            continue;
        }
        let hide = if search_mode { v.hide_in_search } else { !v.allowed };
        if hide { continue }
        if !v.allowed {
            m["_locked"] = json!(true);
            m["_ageReason"] = json!(v.reason);
            m["_ageCert"] = json!(v.cert);
        }
        out.push(m);
    }
    out
}
// run f over items in parallel threads, keep order
pub(crate) fn par<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    thread::scope(|s| {
        let hs: Vec<_> = items.into_iter().map(|i| { let f = &f; s.spawn(move || f(i)) }).collect();
        hs.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}
fn strs(v: &Value) -> Option<Vec<&str>> { v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()) }

// Does this addon serve `name` (meta/stream/subtitles) for this type and id? Resource-level types/idPrefixes override the manifest's.
fn supports(a: &Addon, name: &str, typ: &str, id: &str) -> bool {
    let m = &a.manifest;
    m["resources"].as_array().is_some_and(|rs| rs.iter().any(|r| {
        if r.as_str().or_else(|| r["name"].as_str()) != Some(name) { return false; }
        let types = strs(&r["types"]).or_else(|| strs(&m["types"]));
        let prefixes = strs(&r["idPrefixes"]).or_else(|| strs(&m["idPrefixes"]));
        types.is_none_or(|t| t.contains(&typ)) && prefixes.is_none_or(|p| p.iter().any(|x| id.starts_with(x)))
    }))
}
fn enc(s: &str) -> String { // percent-encode, but keep ':' (Stremio ids look like tt123:1:2)
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}
#[allow(dead_code)]
fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16) { out.push(x); i += 3; continue }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
#[allow(dead_code)]
fn query(url: &str) -> HashMap<String, String> {
    url.split_once('?').map_or("", |x| x.1).split('&').filter(|p| !p.is_empty())
        .map(|p| { let (k, v) = p.split_once('=').unwrap_or((p, "")); (dec(k), dec(v)) }).collect()
}
fn resource_url(a: &Addon, name: &str, typ: &str, id: &str, extra: &str) -> String {
    let e = if extra.is_empty() { String::new() } else { format!("/{extra}") };
    format!("{}/{name}/{}/{}{e}.json", a.base, enc(typ), enc(id))
}
fn catalogs_of(a: &Addon, idx: usize) -> Vec<Value> {
    a.manifest["catalogs"].as_array().into_iter().flatten().cloned().map(|mut c| { c["addon"] = json!(idx); c["addonName"] = a.manifest["name"].clone(); c }).collect()
}
fn needs_extra(c: &Value) -> bool {
    c["extra"].as_array().is_some_and(|e| e.iter().any(|x| x["isRequired"] == true)) || c["extraRequired"].as_array().is_some_and(|e| !e.is_empty())
}
// Does the catalogue accept this extra (search, skip, ...)? Manifests declare it in `extra` or in the older `extraSupported`.
fn has_extra(c: &Value, name: &str) -> bool {
    c["extra"].as_array().is_some_and(|e| e.iter().any(|x| x["name"] == name)) || strs(&c["extraSupported"]).is_some_and(|e| e.contains(&name))
}
fn can_search(c: &Value) -> bool { has_extra(c, "search") }

fn is_http_url(v: &Value) -> bool {
    v.as_str().is_some_and(|u| u.starts_with("https://") || u.starts_with("http://"))
}

/// Collects stream/subtitle rows from parallel addon replies. For streams, if no addon succeeded (either none were loaded
/// while configured addons are still missing, or every queried addon errored), returns Err so clients show a real error
/// with Retry instead of "No playable sources".
fn collect_resource_results(name: &str, key: &str, results: Vec<(Result<Value, String>, Value)>, missing_addons: usize, typ: &str, id: &str) -> Result<Vec<Value>, String> {
    if name == "stream" && results.is_empty() && missing_addons > 0 {
        return Err("Stream addon failed to load (retrying) — try again in a moment".into());
    }
    let mut out = Vec::new();
    let mut ok_count = 0usize;
    let mut errs = Vec::new();
    for (r, addon_name) in results {
        match r {
            Ok(val) => {
                ok_count += 1;
                for mut s in val[key].as_array().cloned().unwrap_or_default() {
                    if key == "streams" {
                        let has_url = s["url"].as_str().is_some_and(|u| !u.is_empty());
                        let has_ext = is_http_url(&s["externalUrl"]);
                        let has_hash = s["infoHash"].as_str().is_some_and(|h| !h.is_empty());
                        if !has_url && !has_ext && !has_hash { continue }
                    }
                    s["addonName"] = addon_name.clone();
                    out.push(s);
                }
            }
            Err(e) => {
                let label = addon_name.as_str().unwrap_or("addon");
                if name == "stream" { eprintln!("streams error: {label} failed for {typ} {id}: {e}"); }
                errs.push(format!("{label} ({e})"));
            }
        }
    }
    if name == "stream" && ok_count == 0 && !errs.is_empty() {
        return Err(format!("Stream lookup failed: {}", errs.join("; ")));
    }
    Ok(out)
}

pub fn api(st: &Shared, path: &str, q: &HashMap<String, String>, body: Option<Value>) -> Result<Option<Value>, String> {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    if path == "/api/catalogs" && g("refresh") == "1" { // the Live tab's Retry: an addon that was down at startup gets another chance
        if g("start") == "1" { start_livetv(st) }
        load_addons(&mut st.lock().unwrap())
    }
    if path == "/api/streams" && has_missing_addons(st) {
        retry_missing_addons(st);
    }
    // copy addons out of the lock so slow network calls never hold it
    // switched-off addons (config "off" holds their URLs) are skipped everywhere except the Addons page
    let (view, stream_provider_hosts, missing_addons): (Vec<Addon>, Option<Value>, usize) = { let s = st.lock().unwrap();
        (s.addons.iter().filter(|a| !is_off(&s.config, &a.url)).map(|a| Addon { base: a.base.clone(), manifest: a.manifest.clone(), url: String::new(), idx: a.idx }).collect(),
         s.config.get("streamProviderHosts").cloned(),
         missing_addon_urls(&s).len())
    };
    Ok(Some(match path {
        "/api/tmdb" => tmdb(st, &g("type"), &g("id")),
        "/api/similar" => {
            let v = similar(st, &g("type"), &g("id"))?;
            match v { Value::Array(a) => Value::Array(desktop_filter_list(st, a, false)), other => other }
        }
        "/api/trending" => {
            let mut v = trending(st, &g("type"), &g("genre"), &g("provider"), &g("sort"), g("page").parse().unwrap_or(1), g("remember") == "1")?;
            if let Value::Array(items) = v["items"].take() { v["items"] = Value::Array(desktop_filter_list(st, items, false)); }
            v
        }
        "/api/settings/tmdb" => {
            let mut s = st.lock().unwrap();
            if let Some(body) = body {
                let key = body["key"].as_str().ok_or("Invalid TMDB API key")?.trim();
                if !key.is_empty() && (key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit())) { return Err("Enter a TMDB v3 API key".into()) }
                let mut config = s.config.clone();
                config["tmdbApiKey"] = json!(key);
                fs::write(CONFIG, serde_json::to_string_pretty(&config).unwrap()).map_err(|_| "Could not save TMDB settings")?;
                s.config = config;
                s.tmdb_cache.clear();
            }
            json!({"configured":s.config["tmdbApiKey"].as_str().is_some_and(|k| !k.is_empty())})
        }
        "/api/settings/mdblist" => {
            let mut s = st.lock().unwrap();
            if let Some(body) = body {
                let key = body["key"].as_str().ok_or("Invalid MDBList API key")?.trim();
                if !key.is_empty() && (key.len() < 10 || key.len() > 64 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
                    return Err("Enter a valid MDBList API key".into());
                }
                let mut config = s.config.clone();
                config["mdblistApiKey"] = json!(key);
                fs::write(CONFIG, serde_json::to_string_pretty(&config).unwrap()).map_err(|_| "Could not save MDBList settings")?;
                s.config = config;
            }
            json!({"configured":s.config["mdblistApiKey"].as_str().is_some_and(|k| !k.is_empty())})
        }
        "/api/settings/realdebrid" => {
            if let Some(body) = body {
                let key = body["key"].as_str().ok_or("Invalid Real-Debrid API key")?.trim();
                if !key.is_empty() && (key.len() < 20 || !key.bytes().all(|b| b.is_ascii_alphanumeric())) { return Err("Enter your Real-Debrid API key".into()) }
                let has_torrentio = st.lock().unwrap().config["addons"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).any(is_torrentio);
                let fresh = with_rd_key("https://torrentio.strem.fun/manifest.json", key);
                if !has_torrentio && !key.is_empty() { get_json(&fresh).map_err(|_| "Could not reach Torrentio")?; } // no Torrentio yet: install one with this key
                let mut s = st.lock().unwrap();
                if has_torrentio { set_rd_key(&mut s.config, key); } else if !key.is_empty() { s.config["addons"].as_array_mut().ok_or("Could not save Real-Debrid settings")?.push(json!(fresh)) }
                write_json(CONFIG, &s.config);
                load_addons(&mut s);
            }
            json!({"configured": rd_configured(&st.lock().unwrap().config)})
        }
        "/api/settings/autonext" => { // the player's Up next card plays the next episode by itself (on unless switched off here)
            let mut s = st.lock().unwrap();
            if let Some(on) = body.as_ref().and_then(|b| b["on"].as_bool()) { s.config["autoNext"] = json!(on); write_json(CONFIG, &s.config) }
            json!({ "on": auto_next_on(&s.config) })
        }
        "/api/settings/p2p" => { // native librqbit P2P BitTorrent streaming (opt-in; off by default)
            let mut s = st.lock().unwrap();
            if let Some(on) = body.as_ref().and_then(|b| b["on"].as_bool()) {
                s.config["p2pEnabled"] = json!(on);
                write_json(CONFIG, &s.config);
                if !on { crate::torrent::stop_active_async(); }
            }
            json!({ "on": p2p_on(&s.config) })
        }
        "/api/recent" => { // recent searches, per viewer profile: {"add": text} or {"clear": true}
            let mut s = st.lock().unwrap();
            let profile = s.profile.clone();
            if let Some(b) = &body {
                let list = match b["add"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
                    Some(q) => add_recent(&s.config["recentSearches"][&profile], q),
                    None if b["clear"] == true => json!([]),
                    None => return Err("Nothing to change".into()),
                };
                s.config["recentSearches"][&profile] = list;
                write_json(CONFIG, &s.config);
            }
            s.config["recentSearches"][&profile].as_array().cloned().map_or(json!([]), Value::Array)
        }
        "/api/settings/subtitles" => { // this PC's player: the source listed first ("Embedded" or an addon's name) and the language that starts on ("off" for none)
            let mut options = vec![json!("Embedded")];
            for a in view.iter().filter(|a| a.manifest["resources"].as_array().is_some_and(|rs| rs.iter().any(|r| r.as_str().or_else(|| r["name"].as_str()) == Some("subtitles")))) {
                if !options.contains(&a.manifest["name"]) { options.push(a.manifest["name"].clone()) }
            }
            let mut s = st.lock().unwrap();
            if let Some(p) = body.as_ref().and_then(|b| b["provider"].as_str()) {
                let mut config = s.config.clone();
                config["subtitleProvider"] = json!(p);
                fs::write(CONFIG, serde_json::to_string_pretty(&config).unwrap()).map_err(|_| "Could not save subtitle settings")?;
                s.config = config;
            }
            if let Some(l) = body.as_ref().and_then(|b| b["lang"].as_str()) {
                let code = if l == "off" { "off".to_string() } else { crate::subs::norm(l).0 };
                if code == "und" { return Err("Unknown language".into()) }
                let mut config = s.config.clone();
                config["subtitleLanguage"] = json!(code);
                fs::write(CONFIG, serde_json::to_string_pretty(&config).unwrap()).map_err(|_| "Could not save subtitle settings")?;
                s.config = config;
            }
            // unset: Popcorn's "Subtitles: Extended" leads when installed
            let default = view.iter().find(|a| a.manifest["id"] == "community.popcorn-notes").map_or(json!("Embedded"), |a| a.manifest["name"].clone());
            json!({"provider": s.config.get("subtitleProvider").filter(|p| options.contains(p)).unwrap_or(&default), "options": options, "lang": sub_lang(&s.config), "languages": crate::subs::languages()})
        }
        "/api/profiles" => profiles_api(st, body.as_ref())?,
        "/api/settings/trakt" => {
            let mut sign_in = None;
            if let Some(b) = &body {
                let mut s = st.lock().unwrap();
                if let Some(id) = b["clientId"].as_str() {
                    s.config["traktClientId"] = json!(id.trim());
                    s.config["traktClientSecret"] = json!(b["clientSecret"].as_str().unwrap_or("").trim());
                }
                if b["signOut"] == true { let p = s.profile.clone(); if let Some(o) = s.tk_of(&p).as_object_mut() { o.remove("traktToken"); } }
                write_json(CONFIG, &s.config);
                drop(s);
                if b["signIn"] == true { sign_in = Some(trakt_sign_in(st)?) }
            }
            let s = st.lock().unwrap();
            let set = |k: &str| s.config[k].as_str().is_some_and(|v| !v.is_empty());
            let mut out = json!({ "configured": set("traktClientId"), "signedIn": s.tk()["traktToken"]["access"].is_string(), "clientId": s.config["traktClientId"].as_str().unwrap_or("") });
            out["last"] = s.tk()["traktLast"].clone();
            if let Some(c) = sign_in { out["code"] = c["code"].clone(); out["url"] = c["url"].clone() }
            out
        }
        "/api/catalogs" => Value::Array(view.iter().flat_map(|a| catalogs_of(a, a.idx).into_iter().filter(|c| !needs_extra(c)).map(|c| {
            json!({ "type": c["type"], "displayType": c["type"], "id": c["id"], "name": c["name"], "addon": c["addon"], "addonName": c["addonName"], "skip": has_extra(&c, "skip") })
        }).collect::<Vec<_>>()).collect()),
        "/api/catalog" => {
            let a = view.iter().find(|a| Some(a.idx) == g("addon").parse::<usize>().ok()).ok_or("bad addon")?;
            let catalog = a.manifest["catalogs"].as_array().and_then(|catalogs| catalogs.iter().find(|c| c["id"] == g("id") && c["type"] == g("type"))).ok_or("bad catalog")?;
            let result = get_json(&catalog_url(&a.base, catalog["type"].as_str().unwrap_or(""), &g("id"), g("skip").parse().unwrap_or(0)))?;
            let items = result["metas"].as_array().cloned().unwrap_or_default().into_iter().map(|mut item| {
                item["sourceAddon"] = json!(a.idx);
                item
            }).collect();
            Value::Array(desktop_filter_list(st, items, false))
        }
        "/api/search" => {
            let jobs: Vec<(String, usize)> = view.iter().flat_map(|a| catalogs_of(a, a.idx).into_iter().filter(can_search).map(|c| {
                (format!("{}/catalog/{}/{}/search={}.json", a.base, enc(c["type"].as_str().unwrap_or("")), enc(c["id"].as_str().unwrap_or("")), enc(&g("q"))), a.idx)
            }).collect::<Vec<_>>()).collect();
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for (r, source) in par(jobs, |(u, source)| (get_json(&u).ok(), source)) {
                for mut m in r.and_then(|r| r["metas"].as_array().cloned()).unwrap_or_default() {
                    m["sourceAddon"] = json!(source);
                    if seen.insert(format!("{}{}", m["type"], m["id"])) { out.push(m) }
                }
            }
            Value::Array(desktop_filter_list(st, out, true))
        }
        "/api/age/overrides" => {
            let ages = local_ages();
            if let Some(b) = body {
                if !st.lock().unwrap().is_main() { return Err("Only the admin profile can manage content rules".into()) }
                let pid = b["profile"].as_str().unwrap_or("").trim();
                let key = b["key"].as_str().unwrap_or("").trim();
                let rule = b["rule"].as_str().map(str::trim).filter(|s| !s.is_empty());
                if pid.is_empty() || key.is_empty() { return Err("profile and key are required".into()) }
                ages.set_profile_rule(pid, key, rule, b["title"].as_str())?;
            }
            ages.overrides_json()
        }
        "/api/age/unlock" => {
            let b = body.unwrap_or(Value::Null);
            let pin = b["pin"].as_str().unwrap_or("");
            let typ = b["type"].as_str().unwrap_or("");
            let id = b["id"].as_str().unwrap_or("");
            if typ.is_empty() || id.is_empty() { return Err("type and id are required".into()) }
            let pid = {
                let mut s = st.lock().unwrap();
                let main_hash = s.profiles.iter().find(|p| p.id == MAIN_PROFILE).and_then(|p| p.pin.clone());
                if let Some(h) = main_hash {
                    s.pin_tries.check(MAIN_PROFILE, || crate::pin::matches(&h, pin))?;
                }
                s.profile.clone()
            };
            let ages = local_ages();
            ages.grant(&pid, typ, id);
            let remember = b["remember"] == true && pid != MAIN_PROFILE;
            if remember {
                let key = crate::age_tier::canon_key(typ, id);
                ages.set_profile_rule(&pid, &key, Some("allow"), b["title"].as_str())?;
            }
            json!({ "ok": true, "remembered": remember })
        }
        "/api/meta" => {
            // TMDB first (any movie/series/show with an IMDb id once a key is saved); the addon (Cinemeta etc.) answers only when TMDB has no match or fails
            let (typ, id) = (g("type"), g("id"));
            let has_tmdb = st.lock().unwrap().config["tmdbApiKey"].as_str().is_some_and(|key| !key.is_empty());
            let mut deferred_keyless_tier: Option<(String, u8)> = None;
            if is_desktop_restricted() && torrentio_id(id.split(':').next().unwrap_or("")) {
                let pid = active_prof_id();
                let tier = crate::age_tier::rank(&active_tier()).unwrap_or(crate::age_tier::ADULT);
                let v = local_ages().verdict(st, &pid, tier, &typ, &id);
                if !v.allowed {
                    if !has_tmdb && !v.hide_in_search && v.source == "unrated" {
                        deferred_keyless_tier = Some((pid, tier));
                    } else {
                        return Ok(Some(json!({ "ageLocked": true, "type": typ, "id": id, "reason": v.reason, "cert": v.cert })));
                    }
                }
            }
            let source = g("sourceAddon").parse::<usize>().ok();
            let from_tmdb = if has_tmdb { tmdb(st, &typ, &id) } else { json!({}) };
            let on_tmdb = from_tmdb["name"].as_str().is_some_and(|name| !name.is_empty());
            if on_tmdb && typ == "movie" {
                let mut meta = from_tmdb;
                meta["id"] = json!(id);
                meta["type"] = json!("movie");
                if let Some(source) = source { meta["sourceAddon"] = json!(source) }
                return Ok(Some(meta))
            }
            let addon_meta = || -> Option<Value> {
                let mut ordered: Vec<&Addon> = view.iter().collect();
                ordered.sort_by_key(|a| Some(a.idx) != source);
                for a in ordered {
                    if !supports(a, "meta", &typ, &id) { continue }
                    if let Ok(r) = get_json(&resource_url(a, "meta", &typ, &id, "")) {
                        let mut meta = r["meta"].clone();
                        if meta["id"] != id.as_str() || meta["type"] != typ.as_str() { continue }
                        meta["sourceAddon"] = json!(a.idx);
                        return Some(meta)
                    }
                }
                None
            };
            let addon = addon_meta();
            if let Some((pid, tier)) = deferred_keyless_tier {
                if let Some(ref m) = addon {
                    if keyless_tier_genre_ok(m, tier) {
                        local_ages().grant(&pid, &typ, &id);
                    } else {
                        return Ok(Some(json!({ "ageLocked": true, "type": typ, "id": id, "reason": "Unrated (blocked for Kids)", "cert": "Unrated" })));
                    }
                } else {
                    return Ok(Some(json!({ "ageLocked": true, "type": typ, "id": id, "reason": "Unrated (blocked for Kids)", "cert": "Unrated" })));
                }
            }
            if !on_tmdb { return addon.map(Some).ok_or_else(|| format!("no addon has meta for {id}")) }
            // a series: TMDB supplies the details, the addon keeps its episode list (Stremio episode ids) and identity
            let mut meta = addon.unwrap_or_else(|| json!({"id":id,"type":typ,"videos":[]}));
            for (k, v) in from_tmdb.as_object().into_iter().flatten() {
                if !(v.is_null() || v.as_array().is_some_and(Vec::is_empty) || v.as_str() == Some("")) { meta[k] = v.clone() }
            }
            meta
        }
        "/api/streams" | "/api/subtitles" => {
            let (name, key) = if path == "/api/streams" { ("stream", "streams") } else { ("subtitles", "subtitles") };
            if name == "stream" && is_desktop_restricted() && torrentio_id(g("id").split(':').next().unwrap_or("")) {
                let pid = active_prof_id();
                let tier = crate::age_tier::rank(&active_tier()).unwrap_or(crate::age_tier::ADULT);
                let v = local_ages().verdict(st, &pid, tier, &g("type"), &g("id"));
                if !v.allowed { return Err(if v.reason.is_empty() { "Restricted content".into() } else { v.reason }) }
            }
            let extra = if name == "subtitles" && !g("filename").is_empty() { format!("filename={}", enc(&g("filename"))) } else { String::new() };
            let jobs: Vec<(String, Value)> = view.iter().filter(|a| supports(a, name, &g("type"), &g("id"))
                && (name != "stream" || stream_provider_allowed(stream_provider_hosts.as_ref(), a) || nuvio_live(a, &g("id")) || livetv_local(a, &g("id"))))
                .map(|a| (resource_url(a, name, &g("type"), &g("id"), &extra), a.manifest["name"].clone())).collect();
            let t0 = std::time::Instant::now();
            let results = par(jobs, |(u, n)| {
                let t = std::time::Instant::now();
                let r = get_json(&u);
                trace(&format!("{name} list: {} answered in {} ms ({})", n.as_str().unwrap_or("?"), t.elapsed().as_millis(), if r.is_ok() { "ok" } else { "failed" }));
                (r, n)
            });
            let out = collect_resource_results(name, key, results, missing_addons, &g("type"), &g("id"))?;
            trace(&format!("{name} list: all addons done in {} ms, {} rows", t0.elapsed().as_millis(), out.len()));
            Value::Array(out)
        }
        "/api/community" => { // Stremio's own catalogues behind Addons > Community / Official, with what is already installed flagged
            let src = if g("src") == "official" { "https://raw.githubusercontent.com/Stremio/stremio-official-addons/master/index.json" } else { "https://api.strem.io/addonscollection.json" };
            let list = get_json(src)?;
            let s = st.lock().unwrap();
            let have: Vec<&str> = s.config["addons"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).collect();
            Value::Array(list.as_array().into_iter().flatten().filter_map(|e| {
                let url = e["transportUrl"].as_str().filter(|u| u.ends_with("manifest.json") && !u.contains("127.0.0.1"))?; // Stremio's local-files addon needs its own server
                let m = &e["manifest"];
                Some(json!({ "name": m["name"], "version": m["version"], "description": m["description"], "logo": m["logo"], "types": m["types"], "url": url, "installed": have.iter().any(|h| is_same_addon(h, url)), "configure": m["behaviorHints"]["configurable"] == true || m["behaviorHints"]["configurationRequired"] == true, "required": m["behaviorHints"]["configurationRequired"] == true }))
            }).collect())
        }
        "/api/open-configure" => { // Community/Official card gear: the addon's public /configure page; https only
            let url = body.as_ref().and_then(|b| b["url"].as_str()).ok_or("no url")?.replacen("stremio://", "https://", 1);
            let base = base_of(&url);
            if !base.starts_with("https://") { return Err("not an https addon".into()) }
            // several catalogue addons are flagged configurable but have no page (HTTP 404): say so instead of opening an error page. A timeout or sleeping host still opens the browser.
            if let Err(ureq::Error::StatusCode(code)) = ureq::get(&format!("{base}/configure")).config().timeout_global(Some(Duration::from_secs(8))).build().call() { return Err(format!("This addon has no settings page (HTTP {code}). Use Install.")) }
            Command::new("rundll32").args(["url.dll,FileProtocolHandler", &format!("{base}/configure")]).spawn().map_err(|e| format!("cannot open browser: {e}"))?;
            json!({})
        }
        "/api/addons-view" => { // remembers the Addons tab and type filter between launches
            if let Some(b) = &body { let mut s = st.lock().unwrap(); s.config["addonsTab"] = b["tab"].clone(); s.config["addonsKind"] = b["kind"].clone(); write_json(CONFIG, &s.config); }
            json!({})
        }
        "/api/addons" => { // names only: the URL may contain a key
            if let Some(b) = &body {
                if let Some(movement) = b.get("move") {
                    let mut s = st.lock().unwrap();
                    save_addon_move(&mut s, movement, CONFIG)?;
                }
                if let Some(url) = b["url"].as_str() {
                    let url = url.replacen("stremio://", "https://", 1);
                    get_json(&url)?; // validate it really is an addon before saving
                    let mut s = st.lock().unwrap();
                    let list = s.config["addons"].as_array_mut().unwrap();
                    if !list.iter().any(|u| u == &json!(url)) { list.push(json!(url)); write_json(CONFIG, &s.config); load_addons(&mut s) }
                }
                if let Some(i) = b["remove"].as_u64().or_else(|| b["remove"].as_str().and_then(|x| x.parse().ok())) {
                    let mut s = st.lock().unwrap();
                    let list = s.config["addons"].as_array_mut().unwrap();
                    if (i as usize) < list.len() { list.remove(i as usize); write_json(CONFIG, &s.config); load_addons(&mut s); }
                }
                if let (Some(i), Some(url)) = (b["replace"].as_u64(), b["newUrl"].as_str()) { // configured addon: swap the old URL for the new one, keeping its place and on/off state
                    let url = url.replacen("stremio://", "https://", 1);
                    get_json(&url)?;
                    let mut s = st.lock().unwrap();
                    let old = s.config["addons"].get(i as usize).cloned().ok_or("no such addon")?;
                    s.config["addons"][i as usize] = json!(url);
                    if let Some(o) = s.config["off"].as_array_mut().and_then(|o| o.iter_mut().find(|u| **u == old)) { *o = json!(url) }
                    write_json(CONFIG, &s.config);
                    load_addons(&mut s);
                }
                if let Some(i) = b["configure"].as_u64() { // like Stremio: the addon's own /configure page, opened in the browser; the URL (key included) never reaches the UI
                    let s = st.lock().unwrap();
                    let a = s.addons.iter().find(|a| a.idx == i as usize).ok_or("no such addon")?;
                    if a.manifest["behaviorHints"]["configurable"] != true { return Err("this addon has no settings page".into()) }
                    Command::new("rundll32").args(["url.dll,FileProtocolHandler", &format!("{}/configure", a.base)]).spawn().map_err(|e| format!("cannot open browser: {e}"))?;
                }
                if b["refresh"] == true { let mut s = st.lock().unwrap(); load_addons(&mut s) } // re-read every manifest: this is the update
                if let Some(i) = b["toggle"].as_u64() {
                    let mut s = st.lock().unwrap();
                    if let Some(url) = s.config["addons"].get(i as usize).cloned() {
                        if s.config["off"].as_array().is_none() { s.config["off"] = json!([]) }
                        let off = s.config["off"].as_array_mut().unwrap();
                        if let Some(p) = off.iter().position(|u| u == &url) { off.remove(p); } else { off.push(url) }
                        write_json(CONFIG, &s.config);
                    }
                }
            }
            let s = st.lock().unwrap();
            Value::Array(s.addons.iter().map(|a| {
                let m = &a.manifest;
                let res: Vec<Value> = m["resources"].as_array().into_iter().flatten().map(|r| if r.is_string() { r.clone() } else { r["name"].clone() }).collect();
                let host = a.base.split("//").nth(1).and_then(|x| x.split('/').next()).unwrap_or("");
                json!({ "name": m["name"], "version": m["version"], "description": m["description"], "resources": res, "host": host, "logo": m["logo"], "types": m["types"], "configurable": m["behaviorHints"]["configurable"] == true, "idx": a.idx, "off": is_off(&s.config, &a.url) })
            }).collect())
        }
        "/api/updates" => { // live manifest version vs the one loaded at startup: [{idx, version}] for addons that changed; URLs never leave State
            let list: Vec<(usize, String, String)> = st.lock().unwrap().addons.iter().map(|a| (a.idx, a.url.clone(), a.manifest["version"].as_str().unwrap_or("").to_string())).collect();
            Value::Array(par(list, |(idx, u, v)| get_json(&u).ok().and_then(|m| m["version"].as_str().filter(|n| *n != v).map(|n| json!({ "idx": idx, "version": n })))).into_iter().flatten().collect())
        }
        "/api/library" => {
            let mut s = st.lock().unwrap();
            if let Some(body) = &body {
                let mut library = s.library.clone();
                if edit_library(&mut library, body)? {
                    fs::write(s.lib_file(), serde_json::to_string_pretty(&library).unwrap()).map_err(|_| "Could not save library")?;
                    s.library = library;
                }
            }
            let mut items: Vec<Value> = s.library.as_object().unwrap().values().cloned().collect();
            items.sort_by_key(|i| std::cmp::Reverse(i["updated"].as_u64().unwrap_or(0)));
            Value::Array(items)
        }
        "/api/mylist" => my_list(st, body.as_ref())?,
        "/api/play" => play(st, body.ok_or("no body")?)?,
        _ => return Ok(None),
    }))
}

// ---- player: mpv with its JSON IPC pipe (a Windows named pipe opens like a file), which also reports the position for the library
fn play(st: &Shared, b: Value) -> Result<Value, String> {
    let s = &b["stream"];
    let url = if let Some(u) = s["url"].as_str().filter(|u| !u.is_empty()) {
        u.to_string()
    } else if let Some(hash) = s["infoHash"].as_str().filter(|h| !h.is_empty()) {
        if !p2p_enabled(st) {
            return Err("P2P torrent streaming is off. Enable it in Settings → Playback or use a debrid addon.".into());
        }
        let file_idx = s["fileIdx"].as_u64().map(|n| n as usize);
        let sources: Vec<String> = s["sources"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
        crate::torrent::stream_url(hash, file_idx, &sources)?
    } else {
        return Err("This stream has no direct video link. Use a debrid or direct-stream addon.".into());
    };
    let id = b["id"].as_str().ok_or("no id")?.to_string();
    let video = b["videoId"].as_str().unwrap_or(&id).to_string();
    let name = b["name"].as_str().unwrap_or("").to_string();
    let (mpv_path, lang, prev) = { let l = st.lock().unwrap(); (l.config["mpv"].as_str().unwrap_or("mpv").to_string(), sub_lang(&l.config), l.library[&id]["progress"][&video].clone()) };
    let pipe = format!(r"\\.\pipe\mewtflick-{}-{}", std::process::id(), now_ms());
    let resume = prev["time"].as_f64().unwrap_or(0.0);
    let start = if prev["watched"] != true && resume > 30.0 { Some(resume as u64) } else { None };
    let subs: Vec<&str> = b["subtitles"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).collect();
    let headers: Vec<String> = s["behaviorHints"]["proxyHeaders"]["request"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or(""))).collect();
    let record = || {
        if livetv_game(&id) { return } // a live game is not a title: no library entry, no resume
        let mut l = st.lock().unwrap();
        let item = l.library.as_object_mut().unwrap().entry(id.clone())
            .or_insert_with(|| json!({ "type": b["type"], "id": id, "name": name, "poster": b["poster"], "progress": {} }));
        // "title" is the show name for the library card; "name" (e.g. "Show S1E2") only titles the player
        item["name"] = json!(b["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(&name));
        if b["sourceAddon"].is_u64() { item["sourceAddon"] = b["sourceAddon"].clone() }
        item["updated"] = json!(now_ms()); item["lastVideo"] = json!(video);
        if prev.is_null() { item["progress"][&video] = json!({ "time": 0, "duration": 0, "watched": false }) }
    };
    if b["embedded"] == true { // the in-app player (libmpv) plays it and reports progress through /api/progress
        record();
        return Ok(json!({ "url": url, "start": start, "subs": subs, "headers": headers, "title": name, "id": id, "video": video }));
    }
    let mut args = vec!["--force-window=yes".to_string(), format!("--input-ipc-server={pipe}"), format!("--force-media-title={name}"), if lang == "off" { "--sid=no".into() } else { format!("--slang={}", crate::subs::spellings(&lang)) }];
    if let Some(t) = start { args.push(format!("--start={t}")) }
    for u in &subs { args.push(format!("--sub-file={u}")) }
    for h in &headers { args.push(format!("--http-header-fields-append={h}")) }
    args.extend(["--".to_string(), url]);
    let mut child = Command::new(&mpv_path).args(&args).spawn().map_err(|e| format!("cannot start mpv: {e}"))?;
    record();
    let st = st.clone();
    thread::spawn(move || {
        let save = |time: f64, dur: f64| save_progress(&st, &id, &video, time, dur);
        let (mut time, mut dur) = (0.0f64, 0.0f64);
        let mut file = None;
        for _ in 0..50 { // the pipe appears a moment after launch
            if let Ok(f) = OpenOptions::new().read(true).write(true).open(&pipe) { file = Some(f); break }
            thread::sleep(Duration::from_millis(100));
        }
        if let Some(mut f) = file {
            for (i, p) in ["time-pos", "duration"].iter().enumerate() { let _ = writeln!(f, "{}", json!({ "command": ["observe_property", i + 1, p] })); }
            let mut last = Instant::now();
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
                if m["event"] != "property-change" { continue }
                let Some(n) = m["data"].as_f64() else { continue };
                if m["name"] == "time-pos" { time = n } else { dur = n }
                if last.elapsed() > Duration::from_secs(10) { last = Instant::now(); save(time, dur) }
            }
        }
        let _ = child.wait();
        save(time, dur);
    });
    Ok(json!({ "ok": true }))
}

// progress from the in-app player: same record the IPC thread above writes for external mpv
pub fn save_progress(st: &Shared, id: &str, video: &str, time: f64, dur: f64) {
    let mut l = st.lock().unwrap();
    if !l.library[id].is_object() { return }
    let watched = dur > 0.0 && time / dur > 0.9;
    let mut entry = json!({ "time": time, "duration": dur, "watched": watched });
    let body = trakt_history(l.library[id]["type"].as_str().unwrap_or(""), video);
    let sent = l.library[id]["progress"][video]["trakt"] == true;
    // "trakt": true marks a title already sent; it is set before the request so saves every 10s don't resend, and cleared again if the request fails
    let send = watched && !sent && body.is_some() && l.tk()["traktToken"]["access"].is_string();
    if sent || send { entry["trakt"] = json!(true) }
    l.library[id]["progress"][video] = entry;
    l.library[id]["updated"] = json!(now_ms());
    write_json(&l.lib_file(), &l.library);
    if let (true, Some(body)) = (send, body) { trakt_watched(st, id, video, body, l.library[id]["name"].as_str().unwrap_or(video).to_string()) }
}

/// The subtitle language this PC's player starts with: a code from subs.rs, "eng" unless changed in Settings, "off" for none.
fn sub_lang(config: &Value) -> String { config["subtitleLanguage"].as_str().unwrap_or("eng").to_string() }
fn auto_next_on(config: &Value) -> bool { config["autoNext"] != false }
pub fn auto_next(st: &Shared) -> bool { auto_next_on(&st.lock().unwrap().config) }
fn p2p_on(config: &Value) -> bool { config["p2pEnabled"] == true }
pub fn p2p_enabled(st: &Shared) -> bool { p2p_on(&st.lock().unwrap().config) }

pub fn scrobble(_st: &Shared, _typ: &str, _video: &str, _act: &'static str, _time: f64, _dur: f64) {}

// ---- Trakt: device-code sign-in (the user's own Trakt app id and secret live in config.json), then each title that reaches "watched" goes into the Trakt history
pub fn trakt_call(client_id: &str, path: &str, token: Option<&str>, body: &Value) -> Result<(u16, Value), String> {
    let mut req = ureq::post(&format!("https://api.trakt.tv{path}")).config().http_status_as_error(false).timeout_global(Some(Duration::from_secs(20))).build()
        .header("content-type", "application/json").header("trakt-api-version", "2").header("trakt-api-key", client_id);
    if let Some(t) = token { req = req.header("authorization", format!("Bearer {t}")) }
    let mut r = req.send(body.to_string().as_str()).map_err(|_| "could not reach Trakt".to_string())?;
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}
/// Trakt's /oauth/token answer as kept in config.json: { access, refresh, expires (seconds since 1970) }.
fn trakt_token(v: &Value) -> Value {
    let expires = v["created_at"].as_u64().unwrap_or(now_ms() / 1000) + v["expires_in"].as_u64().unwrap_or(0);
    json!({ "access": v["access_token"], "refresh": v["refresh_token"], "expires": expires })
}
fn trakt_save_token(st: &Shared, profile: &str, token: Value) {
    let mut s = st.lock().unwrap();
    s.tk_of(profile)["traktToken"] = token;
    write_json(CONFIG, &s.config);
}
// newer Trakt apps are issued no client secret (PKCE); send it only when one was entered
fn with_secret(mut body: Value, secret: &str) -> Value { if !secret.is_empty() { body["client_secret"] = json!(secret) } body }
// (client id, access token), refreshed when it is about to expire; None when not signed in
pub fn trakt_access(st: &Shared) -> Option<(String, String)> {
    let (tok, profile) = { let s = st.lock().unwrap(); (s.tk()["traktToken"].clone(), s.profile.clone()) };
    let (id, access, fresh) = trakt_access_with(st, &tok)?;
    if let Some(t) = fresh { trakt_save_token(st, &profile, t) }
    Some((id, access))
}
/// Whether config.json holds a Trakt sign-in (the server's main profile).
#[allow(dead_code)] // optional helper
pub fn trakt_signed_in(st: &Shared) -> bool { st.lock().unwrap().tk()["traktToken"]["access"].is_string() }
/// The Trakt app (client id, secret) set in config.json, shared by every viewer profile on the server.
pub fn trakt_app(st: &Shared) -> Option<(String, String)> {
    let s = st.lock().unwrap();
    Some((s.config["traktClientId"].as_str().filter(|v| !v.is_empty())?.to_string(), s.config["traktClientSecret"].as_str().unwrap_or("").to_string()))
}
/// (client id, access token, a refreshed token to save when the old one was about to expire) for a token kept anywhere.
pub fn trakt_access_with(st: &Shared, tok: &Value) -> Option<(String, String, Option<Value>)> {
    let (id, secret) = trakt_app(st)?;
    let access = tok["access"].as_str()?.to_string();
    if now_ms() / 1000 + 60 < tok["expires"].as_u64().unwrap_or(0) { return Some((id, access, None)) }
    let body = with_secret(json!({ "refresh_token": tok["refresh"], "client_id": id, "redirect_uri": "http://localhost", "grant_type": "refresh_token" }), &secret);
    let (status, v) = trakt_call(&id, "/oauth/token", None, &body).ok()?;
    if status != 200 { return None }
    let access = v["access_token"].as_str()?.to_string();
    Some((id, access, Some(trakt_token(&v))))
}
/// Takes over a Trakt sign-in made elsewhere (the TV app signed in on its own before the server did): its app id and secret plus
/// its tokens, so nobody has to sign in again. `expires` is in seconds since 1970. Does nothing when this side is signed in already.
#[allow(dead_code)] // optional helper
pub fn trakt_import(st: &Shared, id: &str, secret: &str, access: &str, refresh: &str, expires: u64) -> bool {
    let mut s = st.lock().unwrap();
    if s.config["traktToken"]["access"].is_string() || id.trim().is_empty() || access.is_empty() || refresh.is_empty() { return false }
    s.config["traktClientId"] = json!(id.trim());
    s.config["traktClientSecret"] = json!(secret.trim());
    s.config["traktToken"] = json!({ "access": access, "refresh": refresh, "expires": expires });
    write_json(CONFIG, &s.config);
    true
}
// Trakt's /sync/history body for a finished movie ("tt123") or episode ("tt123:1:2"); None for ids Trakt cannot match by IMDb
fn trakt_history(typ: &str, video: &str) -> Option<Value> {
    let mut p = video.split(':');
    let imdb = p.next().filter(|i| torrentio_id(i))?;
    if typ == "movie" { return Some(json!({ "movies": [{ "ids": { "imdb": imdb } }] })) }
    let (season, episode) = (p.next()?.parse::<u32>().ok()?, p.next()?.parse::<u32>().ok()?);
    Some(json!({ "shows": [{ "ids": { "imdb": imdb }, "seasons": [{ "number": season, "episodes": [{ "number": episode }] }] }] }))
}
// ---- skip times: community-timed intro/recap/credits spans, offered as a skip button in the player. TheIntroDB (api.theintrodb.org,
// also used by the TV and the web player) leads; IntroDB (api.introdb.app) fills in the kinds it lacks. Both are public and need no key.
pub type Skip = (String, f64, f64); // (button label, start sec, end sec)
fn imdb_query(typ: &str, video: &str) -> Option<String> {
    let mut p = video.split(':');
    let imdb = p.next().filter(|i| torrentio_id(i))?;
    if typ == "movie" { return Some(format!("imdb_id={imdb}")) }
    let (season, episode) = (p.next()?.parse::<u32>().ok()?, p.next()?.parse::<u32>().ok()?);
    Some(format!("imdb_id={imdb}&season={season}&episode={episode}"))
}
fn introdb_url(typ: &str, video: &str) -> Option<String> {
    Some(format!("https://api.introdb.app/segments?{}{}", imdb_query(typ, video)?, if typ == "movie" { "&is_movie=true" } else { "" }))
}
fn theintrodb_skips(v: &Value) -> Vec<Skip> {
    [("recap", "Skip Recap"), ("intro", "Skip Intro"), ("credits", "Skip Credits")].iter().flat_map(|(k, label)| {
        v[*k].as_array().into_iter().flatten().filter_map(move |g| {
            let start = g["start_ms"].as_f64().unwrap_or(0.0) / 1000.0;
            let end = match g["end_ms"].as_f64() { Some(e) => e / 1000.0, None if *k == "credits" => 1e9, None => return None }; // credits may run to the end of the file
            (end > start).then(|| (label.to_string(), start, end))
        })
    }).collect()
}
pub fn theintrodb(typ: &str, video: &str) -> Vec<Skip> {
    imdb_query(typ, video).and_then(|q| get_json(&format!("https://api.theintrodb.org/v4/media?{q}")).ok()).map(|v| theintrodb_skips(&v)).unwrap_or_default()
}
fn introdb_skips(v: &Value) -> Vec<Skip> {
    [("intro", "Skip Intro"), ("recap", "Skip Recap"), ("outro", "Skip Credits")].iter().filter_map(|(k, label)| {
        let (start, end) = (v[*k]["start_sec"].as_f64()?, v[*k]["end_sec"].as_f64()?);
        (end > start).then(|| (label.to_string(), start, end))
    }).collect()
}
/// `have` plus IntroDB's spans of the kinds missing from it; just `have` when IntroDB has nothing, is unreachable, or the id is not an IMDb one.
pub fn with_introdb(typ: &str, video: &str, mut have: Vec<Skip>) -> Vec<Skip> {
    let more = introdb_url(typ, video).and_then(|u| get_json(&u).ok()).map(|v| introdb_skips(&v)).unwrap_or_default();
    let more: Vec<Skip> = more.into_iter().filter(|m| !have.iter().any(|h| h.0 == m.0)).collect();
    have.extend(more);
    have
}
fn trakt_watched(st: &Shared, id: &str, video: &str, body: Value, label: String) {
    let (st, id, video) = (st.clone(), id.to_string(), video.to_string());
    let profile = st.lock().unwrap().profile.clone(); // the answer goes to this profile even if another one is chosen meanwhile
    thread::spawn(move || {
        let sent = trakt_access(&st).ok_or("not signed in".to_string()).and_then(|(cid, token)| trakt_call(&cid, "/sync/history", Some(&token), &body));
        let (note, retry) = match &sent {
            Ok((s, v)) if s / 100 != 2 => (format!("{label}: Trakt answered HTTP {s}{}", v["message"].as_str().map(|m| format!(" ({m})")).unwrap_or_default()), true),
            Ok((_, v)) if ["movies", "shows", "seasons", "episodes"].iter().any(|k| v["not_found"][k].as_array().is_some_and(|a| !a.is_empty())) => (format!("{label}: Trakt could not match it"), false),
            Ok(_) => (format!("{label}: added to your Trakt history"), false),
            Err(e) => (format!("{label}: {e}"), true),
        };
        let mut s = st.lock().unwrap();
        if retry && s.profile == profile { s.library[&id]["progress"][&video]["trakt"] = json!(false); write_json(&s.lib_file(), &s.library) }
        s.tk_of(&profile)["traktLast"] = json!(note);
        write_json(CONFIG, &s.config);
    });
}
fn trakt_sign_in(st: &Shared) -> Result<Value, String> {
    let (st2, profile) = (st.clone(), st.lock().unwrap().profile.clone());
    trakt_device(st, Box::new(move |t| trakt_save_token(&st2, &profile, t)))
}
/// Trakt's device-code sign-in: answers { code, url } to show, then waits in the background for the approval and hands the new token
/// ({ access, refresh, expires }) to `save`.
pub fn trakt_device(st: &Shared, save: Box<dyn FnOnce(Value) + Send>) -> Result<Value, String> {
    let (id, secret) = trakt_app(st).ok_or("Enter your Trakt client id first")?;
    let (status, d) = trakt_call(&id, "/oauth/device/code", None, &json!({ "client_id": id }))?;
    if status != 200 { return Err(format!("Trakt refused the client id (HTTP {status})")) }
    let (device, interval, expires) = (d["device_code"].clone(), d["interval"].as_u64().unwrap_or(5).max(1), d["expires_in"].as_u64().unwrap_or(600));
    thread::spawn(move || { // wait for the user to approve the code on trakt.tv/activate
        let end = Instant::now() + Duration::from_secs(expires);
        while Instant::now() < end {
            thread::sleep(Duration::from_secs(interval));
            let Ok((status, v)) = trakt_call(&id, "/oauth/device/token", None, &with_secret(json!({ "code": device, "client_id": id }), &secret)) else { continue };
            match status { 200 => { save(trakt_token(&v)); return } 400 => {} 429 => thread::sleep(Duration::from_secs(interval)), _ => return }
        }
    });
    Ok(json!({ "code": d["user_code"], "url": d["verification_url"] }))
}

// ---- viewer profiles on this PC: each has its own library (Continue Watching, ✓ marks, saved titles), age tier, and Trakt sign-in;
// addons, TMDB and the rest stay shared. profiles.json: [{ id, name, color, pin?, ageTier }], the main profile ("main") always first.
#[derive(Clone)]
struct LocalProfile { id: String, name: String, color: String, pin: Option<String>, must_change: bool, age_tier: String }
const PROFILE_COLORS: &[&str] = &["#6c8cff", "#ff7a59", "#5fd38d", "#c77dff", "#ffc145", "#ff5d8f", "#3ecbd8", "#a3a3a3"];
const MAX_PROFILES: usize = 8;
const DEFAULT_PIN: &str = "1234";

fn norm_age_tier(v: &Value) -> String {
    match v.as_str().unwrap_or("adult").trim() {
        "kids" => "kids".into(),
        "teen" | "preteen" => "teen".into(),
        _ => "adult".into(),
    }
}

impl LocalProfile {
    fn list(v: &Value) -> Vec<LocalProfile> {
        let mut out: Vec<LocalProfile> = vec![];
        for p in v.as_array().into_iter().flatten() {
            let Some(id) = p["id"].as_str().filter(|i| !i.is_empty() && i.len() <= 16 && i.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())) else { continue };
            if out.iter().any(|o| o.id == id) { continue }
            let name = profile_name(p["name"].as_str().unwrap_or("")).unwrap_or_else(|_| if id == MAIN_PROFILE { "Admin".into() } else { id.to_string() });
            let color = p["color"].as_str().filter(|c| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())).map(String::from)
                .unwrap_or_else(|| PROFILE_COLORS[out.len() % PROFILE_COLORS.len()].into());
            let age_tier = norm_age_tier(&p["ageTier"]);
            let stored = p["pin"].as_str().filter(|s| crate::pin::valid_record(s)).map(String::from);
            let (pin, must_change) = match stored {
                Some(h) => (Some(h), p["mustChangePin"] == true),
                None if p["noPin"] == true => (None, false),
                None => (Some(crate::pin::hash(DEFAULT_PIN)), true),
            };
            out.push(LocalProfile { id: id.into(), name, color, pin, must_change, age_tier });
        }
        match out.iter().position(|o| o.id == MAIN_PROFILE) {
            Some(0) => {}
            Some(i) => { let m = out.remove(i); out.insert(0, m) }
            None => out.insert(0, LocalProfile { id: MAIN_PROFILE.into(), name: "Admin".into(), color: PROFILE_COLORS[0].into(), pin: Some(crate::pin::hash(DEFAULT_PIN)), must_change: true, age_tier: "adult".into() }),
        }
        out.truncate(MAX_PROFILES);
        out
    }
}

fn save_profiles(list: &[LocalProfile]) -> Result<(), String> {
    let v: Vec<Value> = list.iter().map(|p| {
        let mut o = json!({ "id": p.id, "name": p.name, "color": p.color, "ageTier": p.age_tier });
        match &p.pin {
            Some(h) => { o["pin"] = json!(h); if p.must_change { o["mustChangePin"] = json!(true) } }
            None => o["noPin"] = json!(true),
        }
        o
    }).collect();
    let tmp = format!("{PROFILES}.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap()).and_then(|_| fs::rename(&tmp, PROFILES)).map_err(|e| format!("Could not save profiles: {e}"))
}

fn profile_name(n: &str) -> Result<String, String> {
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty() { return Err("Type a name".into()) }
    if n.chars().count() > 24 { return Err("Names can be up to 24 letters".into()) }
    Ok(n)
}

fn profiles_json(s: &State) -> Value {
    let list: Vec<Value> = s.profiles.iter().map(|p| json!({ "id": p.id, "name": p.name, "color": p.color, "main": p.id == MAIN_PROFILE, "locked": p.pin.is_some(), "mustChangePin": p.must_change, "ageTier": p.age_tier })).collect();
    let cur_locked = s.profiles.iter().any(|p| p.id == s.profile && p.pin.is_some());
    json!({ "profiles": list, "current": s.profile, "ask": s.profiles.len() > 1 || cur_locked })
}

fn profiles_api(st: &Shared, body: Option<&Value>) -> Result<Value, String> {
    let mut s = st.lock().unwrap();
    let Some(b) = body else { return Ok(profiles_json(&s)) };
    let find = |s: &State, id: &str| s.profiles.iter().position(|p| p.id == id).ok_or_else(|| "No such profile".to_string());
    let check = |s: &mut State, i: usize, typed: &str| -> Result<(), String> {
        let Some(stored) = s.profiles[i].pin.clone() else { return Ok(()) };
        let id = s.profiles[i].id.clone();
        s.pin_tries.check(&id, || crate::pin::matches(&stored, typed.trim()))
    };
    let current = b["current"].as_str().unwrap_or("").to_string();
    let mut added = Value::Null;
    if let Some(u) = b.get("use").filter(|u| u.is_object()) {
        let i = find(&s, u["id"].as_str().unwrap_or(""))?;
        check(&mut s, i, u["pin"].as_str().unwrap_or(""))?;
        let id = s.profiles[i].id.clone();
        let tier = s.profiles[i].age_tier.clone();
        set_active_prof(&id, &tier);
        if id != s.profile {
            s.library = read_json(&State::lib_file_of(&id), Value::Object(Map::new()));
            s.profile = id;
        }
        return Ok(profiles_json(&s))
    } else if let Some(c) = b.get("check").filter(|c| c.is_object()) {
        let i = find(&s, c["id"].as_str().unwrap_or(""))?;
        check(&mut s, i, c["pin"].as_str().unwrap_or(""))?;
        return Ok(profiles_json(&s))
    } else if let Some(a) = b.get("add").filter(|a| a.is_object()) {
        if s.profiles.len() >= MAX_PROFILES { return Err(format!("Up to {MAX_PROFILES} profiles")) }
        let name = profile_name(a["name"].as_str().unwrap_or(""))?;
        if s.profiles.iter().any(|p| p.name.to_lowercase() == name.to_lowercase()) { return Err(format!("There is already a profile called {name}")) }
        let color = PROFILE_COLORS.iter().find(|c| !s.profiles.iter().any(|p| p.color == **c)).unwrap_or(&PROFILE_COLORS[0]).to_string();
        let id = (0..20).map(|_| format!("{:08x}", rand_u32()))
            .find(|i| i != MAIN_PROFILE && !s.profiles.iter().any(|p| p.id == *i)).ok_or("could not make a profile id")?;
        for f in [State::lib_file_of(&id), State::mylist_file_of(&id)] { let _ = fs::remove_file(f); }
        s.config["profileTrakt"].as_object_mut().map(|o| o.remove(&id));
        let (pin, must_change) = match crate::pin::new_pin(a["pin"].as_str())? { Some(h) => (Some(h), false), None => (Some(crate::pin::hash(DEFAULT_PIN)), true) };
        let age_tier = if s.is_main() { norm_age_tier(&a["ageTier"]) } else { "adult".into() };
        s.profiles.push(LocalProfile { id: id.clone(), name, color, pin, must_change, age_tier });
        added = json!(id);
    } else if let Some(e) = b.get("edit").filter(|e| e.is_object()) {
        let i = find(&s, e["id"].as_str().unwrap_or(""))?;
        let pin = match e.get("pin") { Some(v) => Some(crate::pin::new_pin(v.as_str())?), None => None };
        let tier_only = e.get("ageTier").is_some() && e.get("name").is_none() && e.get("pin").is_none();
        if !(tier_only && s.is_main()) { check(&mut s, i, &current)?; }
        if let Some(n) = e["name"].as_str() {
            let n = profile_name(n)?;
            if s.profiles.iter().enumerate().any(|(j, p)| j != i && p.name.to_lowercase() == n.to_lowercase()) { return Err(format!("There is already a profile called {n}")) }
            s.profiles[i].name = n;
        }
        if let Some(p) = pin { s.profiles[i].pin = p; s.profiles[i].must_change = false; let id = s.profiles[i].id.clone(); s.pin_tries.forget(&id); }
        if let Some(t) = e.get("ageTier") {
            if !s.is_main() { return Err("Only the admin profile can change age tiers".into()) }
            if s.profiles[i].id != MAIN_PROFILE {
                s.profiles[i].age_tier = norm_age_tier(t);
                if s.profiles[i].id == s.profile { set_active_prof(&s.profiles[i].id, &s.profiles[i].age_tier); }
            }
        }
    } else if let Some(id) = b["remove"].as_str() {
        if id == MAIN_PROFILE { return Err("The main profile cannot be removed".into()) }
        let i = find(&s, id)?;
        check(&mut s, i, &current)?;
        s.profiles.remove(i);
        for f in [State::lib_file_of(id), State::mylist_file_of(id)] {
            if std::path::Path::new(&f).exists() { let _ = fs::rename(&f, format!("{f}.removed")); }
        }
        if s.config["profileTrakt"].as_object_mut().and_then(|o| o.remove(id)).is_some() { write_json(CONFIG, &s.config) }
        if s.profile == id { s.library = read_json(LIBRARY, Value::Object(Map::new())); s.profile = MAIN_PROFILE.into(); set_active_prof(MAIN_PROFILE, "adult"); }
    } else {
        return Err("nothing to change".into())
    }
    save_profiles(&s.profiles)?;
    let mut out = profiles_json(&s);
    if !added.is_null() { out["added"] = added }
    Ok(out)
}

fn rand_u32() -> u32 { let mut b = [0u8; 4]; let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b); u32::from_le_bytes(b) }

const DEFAULT_ADDONS: [&str; 2] = [
    "https://v3-cinemeta.strem.io/manifest.json",
    "https://7a82163c306e-stremio-netflix-catalog-addon.baby-beamup.club/manifest.json",
];

pub fn init() -> Shared {
    let config = read_json(CONFIG, json!({ "mpv": "C:/Program Files/MPV Player/mpv.exe", "addons": DEFAULT_ADDONS }));
    if !std::path::Path::new(CONFIG).exists() { write_json(CONFIG, &config) }
    let library = read_json(LIBRARY, Value::Object(Map::new()));
    let profiles = LocalProfile::list(&read_json(PROFILES, Value::Null));
    let st: Shared = Arc::new(Mutex::new(State { config, tmdb_cache: HashMap::new(), shown: HashMap::new(), addons: vec![], library, profile: MAIN_PROFILE.into(), profiles, pin_tries: Default::default() }));
    { let mut s = st.lock().unwrap(); load_addons(&mut s); }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    // `std::env::set_current_dir` is process-wide, not per-thread - any two tests using it at once (cargo test runs tests on several
    // threads by default) would race each other's relative-path file I/O. Every test below that needs the current folder takes this
    // lock first and holds it until it has cleaned its scratch dir back up, so at most one of them is ever touching the cwd at a time.
    static CWD_TEST: Mutex<()> = Mutex::new(());

    /// Desktop profiles: separate libraries and Trakt sign-ins, PINs needed to pick, edit or remove a locked profile.
    #[test]
    fn desktop_profiles_keep_their_own_history_and_pins() {
        let _guard = CWD_TEST.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("mewtflick-profiles-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        std::env::set_current_dir(&dir).unwrap();
        fs::write(LIBRARY, r#"{"tt1":{"id":"tt1","name":"Main's show"}}"#).unwrap();
        let st: Shared = Arc::new(Mutex::new(State { config: json!({ "traktToken": { "access": "main-token" } }), tmdb_cache: HashMap::new(), shown: HashMap::new(), addons: vec![],
            library: read_json(LIBRARY, json!({})), profile: MAIN_PROFILE.into(), profiles: LocalProfile::list(&Value::Null), pin_tries: Default::default() }));
        let call = |b: Value| profiles_api(&st, Some(&b));
        assert_eq!(profiles_api(&st, None).unwrap()["ask"], true, "the lone profile still sits on the shared default PIN, unconfigured");
        assert_eq!(profiles_api(&st, None).unwrap()["profiles"][0]["mustChangePin"], true);
        call(json!({ "edit": { "id": "main", "pin": "9999" }, "current": "1234" })).unwrap();
        assert_eq!(profiles_api(&st, None).unwrap()["profiles"][0]["mustChangePin"], false, "changing it clears the flag");
        assert_eq!(profiles_api(&st, None).unwrap()["ask"], true, "but main is now genuinely locked, so still asks");
        let kid = call(json!({ "add": { "name": "Kids" } })).unwrap()["added"].as_str().unwrap().to_string();
        assert!(call(json!({ "add": { "name": "kids" } })).is_err(), "names are unique");
        assert_eq!(profiles_api(&st, None).unwrap()["ask"], true);
        assert!(call(json!({ "edit": { "id": kid, "pin": "12" } })).is_err());
        call(json!({ "edit": { "id": kid, "pin": "4321" }, "current": "1234" })).unwrap();
        let saved = fs::read_to_string(PROFILES).unwrap();
        assert!(saved.contains("pbkdf2-sha256$") && !saved.contains("4321"), "only the hash is saved");
        assert!(call(json!({ "use": { "id": kid } })).is_err(), "locked");
        assert!(call(json!({ "use": { "id": kid, "pin": "1111" } })).unwrap_err().starts_with("Wrong PIN"));
        assert_eq!(call(json!({ "use": { "id": kid, "pin": "4321" } })).unwrap()["current"], kid.as_str());
        { // the kid's own, empty library and Trakt sign-in
            let mut s = st.lock().unwrap();
            assert_eq!(s.library, json!({}));
            assert!(s.tk()["traktToken"].is_null());
            s.tk_of(&kid.clone())["traktToken"] = json!({ "access": "kid-token" });
            s.library = json!({ "tt2": { "id": "tt2", "name": "Cartoon" } });
            write_json(&s.lib_file(), &s.library);
        }
        assert!(dir.join(format!("library-{kid}.json")).exists());
        assert_eq!(read_json(LIBRARY, json!({}))["tt1"]["name"], "Main's show", "main's library untouched");
        assert!(call(json!({ "edit": { "id": kid, "name": "Little ones" } })).is_err(), "renaming a locked profile needs its PIN");
        call(json!({ "edit": { "id": kid, "name": "Little ones" }, "current": "4321" })).unwrap();
        assert!(call(json!({ "check": { "id": kid, "pin": "0000" } })).is_err());
        call(json!({ "use": { "id": "main", "pin": "9999" } })).unwrap();
        { let s = st.lock().unwrap(); assert_eq!(s.library["tt1"]["name"], "Main's show"); assert_eq!(s.tk()["traktToken"]["access"], "main-token"); }
        assert!(call(json!({ "remove": "main" })).is_err());
        assert!(call(json!({ "remove": kid })).is_err(), "removing needs the PIN");
        call(json!({ "remove": kid, "current": "4321" })).unwrap();
        assert!(dir.join(format!("library-{kid}.json.removed")).exists());
        assert!(st.lock().unwrap().config["profileTrakt"][&kid].is_null(), "its Trakt sign-in goes");
        assert_eq!(LocalProfile::list(&serde_json::from_str(&fs::read_to_string(PROFILES).unwrap()).unwrap()).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_profiles_validates_names_limits_tiers_and_admin_age_edits() {
        let _guard = CWD_TEST.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("mewtflick-add-profiles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let st: Shared = Arc::new(Mutex::new(State {
            config: json!({}), tmdb_cache: HashMap::new(), shown: HashMap::new(), addons: vec![],
            library: json!({}), profile: MAIN_PROFILE.into(), profiles: LocalProfile::list(&Value::Null), pin_tries: Default::default(),
        }));
        let call = |b: Value| profiles_api(&st, Some(&b));

        // Invalid names rejected
        assert!(call(json!({ "add": { "name": "" } })).is_err(), "empty name rejected");
        assert!(call(json!({ "add": { "name": "   " } })).is_err(), "whitespace name rejected");
        assert!(call(json!({ "add": { "name": "a".repeat(25) } })).is_err(), "over 24 chars rejected");

        // Adding with default PIN + explicit Kids tier + trimmed name
        let r1 = call(json!({ "add": { "name": "  Nash  ", "ageTier": "kids" } })).unwrap();
        let nash_id = r1["added"].as_str().unwrap().to_string();
        let nash = r1["profiles"].as_array().unwrap().iter().find(|p| p["id"] == nash_id).unwrap();
        assert_eq!(nash["name"], "Nash");
        assert_eq!(nash["ageTier"], "kids");
        assert_eq!(nash["locked"], true);
        assert_eq!(nash["mustChangePin"], true);

        // Duplicate name rejected (case-insensitive)
        assert!(call(json!({ "add": { "name": "nash" } })).is_err(), "duplicate name rejected");

        // Adding with custom 4-digit PIN clears mustChangePin
        let r2 = call(json!({ "add": { "name": "Alex", "pin": "2468" } })).unwrap();
        let alex_id = r2["added"].as_str().unwrap().to_string();
        let alex = r2["profiles"].as_array().unwrap().iter().find(|p| p["id"] == alex_id).unwrap();
        assert_eq!(alex["ageTier"], "adult");
        assert_eq!(alex["locked"], true);
        assert_eq!(alex["mustChangePin"], false);
        assert_ne!(alex["color"], nash["color"], "distinct colors assigned");

        // Admin (main) can change ageTier of a newly added locked profile without needing that profile's PIN
        let r3 = call(json!({ "edit": { "id": alex_id, "ageTier": "teen" } })).unwrap();
        let alex_after = r3["profiles"].as_array().unwrap().iter().find(|p| p["id"] == alex_id).unwrap();
        assert_eq!(alex_after["ageTier"], "teen");

        // Invalid PIN on add rejected
        assert!(call(json!({ "add": { "name": "BadPin", "pin": "12" } })).is_err());

        // Non-main profile cannot set a restricted ageTier when adding or editing
        call(json!({ "use": { "id": alex_id, "pin": "2468" } })).unwrap();
        assert!(call(json!({ "edit": { "id": nash_id, "ageTier": "adult" } })).is_err(), "non-admin cannot change ageTier");
        call(json!({ "use": { "id": "main", "pin": "1234" } })).unwrap();

        // Max profiles cap enforced (1 main + 2 added = 3; add up to MAX_PROFILES)
        for i in 3..MAX_PROFILES {
            call(json!({ "add": { "name": format!("User{i}") } })).unwrap();
        }
        assert!(call(json!({ "add": { "name": "Overflow" } })).is_err(), "max profiles limit enforced");

        // Persisted to profiles.json cleanly
        let disk = LocalProfile::list(&serde_json::from_str(&fs::read_to_string(PROFILES).unwrap()).unwrap());
        assert_eq!(disk.len(), MAX_PROFILES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_install_matches_catalogue_entry() {
        let plain = "https://clock.example.club/manifest.json";
        assert!(is_same_addon(plain, plain));
        assert!(is_same_addon("https://clock.example.club/eyJhIjoxfQ==/manifest.json", plain));
        assert!(!is_same_addon("https://other.example.club/eyJhIjoxfQ==/manifest.json", plain));
    }

    #[test]
    fn library_save_preserves_watch_progress_and_removes_titles() {
        let mut library = serde_json::json!({});
        let add = serde_json::json!({"add":{"id":"tt1234567","type":"movie","name":"A movie","poster":"poster"}});
        assert!(super::edit_library(&mut library, &add).unwrap());
        assert!(library["tt1234567"]["lastVideo"].is_null());
        library["tt1234567"]["lastVideo"] = serde_json::json!("tt1234567");
        let progress = serde_json::json!({"tt1234567":{"time":240,"duration":600,"watched":false}});
        library["tt1234567"]["progress"] = progress.clone();
        assert!(super::edit_library(&mut library, &add).unwrap());
        assert_eq!(library["tt1234567"]["progress"], progress);
        assert_eq!(library["tt1234567"]["lastVideo"], "tt1234567");
        assert!(super::edit_library(&mut library, &serde_json::json!({"add":{"id":"other","type":"movie","name":" "}})).is_err());
        assert!(super::edit_library(&mut library, &serde_json::json!({"remove":"tt1234567"})).unwrap());
        assert_eq!(library, serde_json::json!({}));
    }

    #[test]
    fn sort_is_normalised_per_list() {
        assert_eq!((norm_sort("", true, "movie"), norm_sort("", false, "movie"), norm_sort("boxoffice", false, "tv"), norm_sort("nope", true, "tv")), (Some("trending"), Some("popular"), Some("popular"), None));
        assert_eq!(norm_sort("trending", false, "movie"), Some("popular"));
    }

    #[test]
    fn trending_paths_and_metas() {
        let path = |typ, genre, provider, region, sort| trending_path(typ, genre, provider, region, sort, "2026-11-15");
        assert_eq!(path("movie", "", "", "US", "").unwrap(), "trending/movie/week?language=en-US");
        assert_eq!(path("series", "28", "8", "US", "").unwrap(), "discover/tv?sort_by=popularity.desc&language=en-US&with_genres=28&with_watch_providers=8&watch_region=US");
        assert!(path("tv", "", "", "US", "").is_none() && path("movie", "28&x=1", "", "US", "").is_none() && path("movie", "", "8", "nz", "").is_none() && path("movie", "", "", "nz", "").is_some());
        let res = json!([{"id":1,"title":"A","poster_path":"/a.jpg","release_date":"2025-01-02"}, {"id":2,"title":"B"}]);
        let metas = trending_metas("movie", &res, |id| (id == 1).then(|| "tt1234567".to_string()));
        assert_eq!(metas.len(), 1);
        assert_eq!((&metas[0]["id"], &metas[0]["name"], &metas[0]["releaseInfo"]), (&json!("tt1234567"), &json!("A"), &json!("2025")));
        assert_eq!(metas[0]["poster"], "https://image.tmdb.org/t/p/w500/a.jpg");
    }

    #[test]
    fn trending_sorts_pages_and_dates() {
        let path = |typ, genre, sort| trending_path(typ, genre, "", "US", sort, "2026-11-15");
        assert_eq!(path("movie", "28", "newest").unwrap(), "discover/movie?sort_by=primary_release_date.desc&language=en-US&primary_release_date.lte=2026-11-15&with_genres=28");
        assert_eq!(path("series", "18", "oldest").unwrap(), "discover/tv?sort_by=first_air_date.asc&language=en-US&vote_count.gte=50&with_genres=18");
        assert_eq!(path("movie", "28", "rating").unwrap(), "discover/movie?sort_by=vote_average.desc&language=en-US&vote_count.gte=300&with_genres=28");
        assert_eq!(path("movie", "28", "boxoffice").unwrap(), "discover/movie?sort_by=revenue.desc&language=en-US&with_genres=28");
        assert_eq!(path("series", "18", "boxoffice"), path("series", "18", "popular")); // no box office for series
        assert_eq!(path("movie", "28", "trending"), path("movie", "28", "popular")); // trending is unfiltered only
        assert_eq!(path("movie", "", "popular").unwrap(), "discover/movie?sort_by=popularity.desc&language=en-US");
        assert!(path("movie", "", "bogus&x=1").is_none());
        // 30 per page over TMDB's 20 per page
        assert_eq!(tmdb_pages(1), (1..=2, 0));
        assert_eq!(tmdb_pages(2), (2..=3, 10));
        assert_eq!(tmdb_pages(3), (4..=5, 0));
        assert_eq!(tmdb_pages(0), tmdb_pages(1));
        assert_eq!(*tmdb_pages(9999).0.end(), 500);
        assert_eq!((page_count(0), page_count(1), page_count(30), page_count(31), page_count(1_000_000)), (1, 1, 1, 2, 334));
        assert_eq!((ymd(0), ymd(951_782_400), ymd(1_794_700_800)), ("1970-01-01".to_string(), "2000-02-29".to_string(), "2026-11-15".to_string()));
    }

    #[test]
    fn real_debrid_key_rewrites_torrentio_urls_and_keeps_order_and_off_state() {
        let old = "https://torrentio.strem.fun/qualityfilter=480p|realdebrid=OLDKEY/manifest.json";
        let new = "https://torrentio.strem.fun/qualityfilter=480p|realdebrid=NEWKEYNEWKEYNEWKEYNEWKEY/manifest.json";
        let mut config = json!({"addons": ["https://v3-cinemeta.strem.io/manifest.json", old], "addonOrder": [old], "off": [old]});
        assert!(rd_configured(&config));
        assert!(set_rd_key(&mut config, "NEWKEYNEWKEYNEWKEYNEWKEY"));
        assert_eq!(config["addons"], json!(["https://v3-cinemeta.strem.io/manifest.json", new]));
        assert_eq!((&config["addonOrder"], &config["off"]), (&json!([new]), &json!([new])));
        assert!(set_rd_key(&mut config, ""));
        assert_eq!(config["addons"][1], "https://torrentio.strem.fun/qualityfilter=480p/manifest.json");
        assert!(!rd_configured(&config));
        assert!(!set_rd_key(&mut json!({"addons": ["https://v3-cinemeta.strem.io/manifest.json"]}), "KEY"));
        assert_eq!(with_rd_key("https://torrentio.strem.fun/manifest.json", "K"), "https://torrentio.strem.fun/realdebrid=K/manifest.json");
    }

    #[test]
    fn trakt_history_body_for_movies_and_episodes() {
        assert_eq!(trakt_history("movie", "tt1234567"), Some(json!({"movies":[{"ids":{"imdb":"tt1234567"}}]})));
        assert_eq!(trakt_history("series", "tt7654321:2:5"), Some(json!({"shows":[{"ids":{"imdb":"tt7654321"},"seasons":[{"number":2,"episodes":[{"number":5}]}]}]})));
        assert_eq!(trakt_history("series", "kitsu:1234:1"), None);
        assert_eq!(trakt_history("series", "tt7654321"), None);
    }

    #[test]
    fn theintrodb_spans() {
        let v = json!({ "intro": [{ "start_ms": 5006, "end_ms": 106014 }], "recap": [{ "start_ms": 0, "end_ms": null }], "credits": [{ "start_ms": 3250962, "end_ms": null }] });
        assert_eq!(theintrodb_skips(&v), vec![("Skip Intro".to_string(), 5.006, 106.014), ("Skip Credits".to_string(), 3250.962, 1e9)], "only credits may be open-ended");
        assert!(theintrodb_skips(&json!({ "error": "not found" })).is_empty());
        assert_eq!(imdb_query("movie", "tt1234567").as_deref(), Some("imdb_id=tt1234567"));
        assert_eq!(imdb_query("series", "kitsu:1:1"), None);
    }

    #[test]
    fn recent_searches_keep_five_without_repeats() {
        let mut l = Value::Null;
        for q in ["a", "b", "c", "d", "e", "f", "D"] { l = add_recent(&l, q) }
        assert_eq!(l, json!(["D", "f", "e", "c", "b"]));
    }

    #[test]
    fn mark_as_watched_keeps_the_rest_of_the_title() {
        let mut lib = json!({});
        let m = json!({ "id": "tt7654321", "type": "series", "name": "Show" });
        assert!(edit_library(&mut lib, &json!({ "add": m, "watched": "tt7654321:1:1" })).unwrap());
        assert_eq!(lib["tt7654321"]["progress"]["tt7654321:1:1"], json!({ "time": 0, "duration": 0, "watched": true }));
        lib["tt7654321"]["lastVideo"] = json!("tt7654321:1:2");
        lib["tt7654321"]["progress"]["tt7654321:1:2"] = json!({ "time": 500.0, "duration": 1000.0, "watched": false });
        edit_library(&mut lib, &json!({ "add": m, "watched": "tt7654321:1:2" })).unwrap();
        assert_eq!(lib["tt7654321"]["progress"]["tt7654321:1:2"], json!({ "time": 500.0, "duration": 1000.0, "watched": true }));
        assert!(edit_library(&mut lib, &json!({ "add": m, "watched": "" })).is_err());
        assert!(edit_library(&mut lib, &json!({ "add": m, "watched": 5 })).is_err());
    }

    #[test]
    fn introdb_urls_and_skips() {
        assert_eq!(introdb_url("movie", "tt1234567").as_deref(), Some("https://api.introdb.app/segments?imdb_id=tt1234567&is_movie=true"));
        assert_eq!(introdb_url("series", "tt7654321:2:5").as_deref(), Some("https://api.introdb.app/segments?imdb_id=tt7654321&season=2&episode=5"));
        assert_eq!(introdb_url("series", "kitsu:1234:1"), None);
        assert_eq!(introdb_url("series", "tt7654321"), None);
        let v = json!({ "intro": { "start_sec": 2.5, "end_sec": 58 }, "recap": null, "outro": { "start_sec": 2400, "end_sec": null }, "no_recap": true });
        assert_eq!(introdb_skips(&v), vec![("Skip Intro".to_string(), 2.5, 58.0)]);
        assert!(introdb_skips(&json!({ "intro": { "start_sec": 90, "end_sec": 10 } })).is_empty());
    }

    #[test]
    fn addon_order_preserves_identity_disabled_positions_and_private_config() {
        let urls = ["https://one.invalid/private-one/manifest.json", "https://two.invalid/private-two/manifest.json", "https://three.invalid/private-three/manifest.json"];
        let addons = urls.iter().enumerate().map(|(idx, url)| Addon {
            idx, url: (*url).into(), base: base_of(url),
            manifest: json!({"name": format!("Addon {idx}"), "catalogs": [{"type":"movie", "id":format!("catalog-{idx}")}]}),
        }).collect();
        let mut state = State { tmdb_cache: HashMap::new(), shown: HashMap::new(), config: json!({"addons": urls, "off":[urls[1]]}), addons, library: json!({}), profile: MAIN_PROFILE.into(), profiles: vec![], pin_tries: Default::default() };
        move_addon(&mut state, &json!({"idx":2,"before":0})).unwrap();
        assert_eq!(state.addons.iter().map(|a| a.idx).collect::<Vec<_>>(), vec![2,0,1]);
        assert_eq!(state.config["addons"], json!(urls));
        assert_eq!(state.config["off"], json!([urls[1]]));
        move_addon(&mut state, &json!({"idx":2,"before":1,"after":true})).unwrap();
        assert_eq!(state.addons.iter().map(|a| a.idx).collect::<Vec<_>>(), vec![0,1,2]);
        move_addon(&mut state, &json!({"idx":2,"before":0})).unwrap();
        let temp = std::env::temp_dir().join(format!("mewtflick-addon-order-test-{}.json", std::process::id()));
        save_addon_move(&mut state, &json!({"idx":2,"before":0}), temp.to_str().unwrap()).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&temp).unwrap()).unwrap();
        fs::remove_file(&temp).unwrap();
        assert!(save_addon_move(&mut state, &json!({"idx":0,"before":2}), temp.join("missing/config.json").to_str().unwrap()).is_err());
        assert_eq!(state.addons[0].idx, 2);
        assert_eq!(saved["addonOrder"], json!([urls[2],urls[0],urls[1]]));
        state.addons.reverse();
        state.config = saved;
        sort_addons(&mut state);
        let st = Arc::new(Mutex::new(state));
        let list = api(&st, "/api/addons", &HashMap::new(), None).unwrap().unwrap();
        assert_eq!(list[0]["idx"], 2);
        assert_eq!(list[2]["off"], true);
        assert!(!list.to_string().contains("private-"));
        let catalogs = api(&st, "/api/catalogs", &HashMap::new(), None).unwrap().unwrap();
        assert_eq!(catalogs[0]["addon"], 2);
        assert_eq!(catalogs[1]["addon"], 0);
        assert_eq!(catalogs.as_array().unwrap().len(), 2);
        for invalid in [json!({}), json!({"idx":"2","before":0}), json!({"idx":2,"before":99}), json!({"idx":-1,"before":0}), json!({"idx":2,"before":0,"after":"yes"})] {
            assert!(api(&st,"/api/addons",&HashMap::new(),Some(json!({"move":invalid}))).is_err());
        }
        let state = st.lock().unwrap();
        assert_eq!(state.addons[0].idx, 2);
        assert_eq!(state.config["addons"][state.addons[0].idx], urls[2]);
    }

    #[test]
    fn reordered_catalog_and_metadata_keep_source_identity() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut connection, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let size = connection.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..size]);
                let body = if request.starts_with("GET /catalog/") { json!({"metas":[{"id":"tt12345","type":"movie"}]}) }
                    else { assert!(request.starts_with("GET /meta/")); json!({"meta":{"id":"tt12345","type":"movie"}}) }.to_string();
                write!(connection,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            }
        });
        let addons = (0..3).map(|idx| Addon { idx, url: format!("addon-{idx}"), base: base.clone(), manifest: json!({"name":format!("Addon {idx}"), "resources":["meta"], "catalogs":[{"id":"movies","type":"movie"}]}) }).collect();
        let mut state = State { tmdb_cache: HashMap::new(), shown: HashMap::new(), config: json!({"addons":["addon-0","addon-1","addon-2"],"off":["addon-1"]}), addons, library: json!({}), profile: MAIN_PROFILE.into(), profiles: vec![], pin_tries: Default::default() };
        move_addon(&mut state,&json!({"idx":2,"before":0})).unwrap();
        let st = Arc::new(Mutex::new(state));
        let q = HashMap::from([("addon".into(),"2".into()),("type".into(),"movie".into()),("id".into(),"movies".into())]);
        let items = api(&st,"/api/catalog",&q,None).unwrap().unwrap();
        assert_eq!(items[0]["sourceAddon"],2);
        let q = HashMap::from([("sourceAddon".into(),"2".into()),("type".into(),"movie".into()),("id".into(),"tt12345".into())]);
        let meta = api(&st,"/api/meta",&q,None).unwrap().unwrap();
        assert_eq!(meta["sourceAddon"],2);
        server.join().unwrap();
    }

    fn stream_addon(base: &str) -> Addon {
        Addon {
            base: base.into(), url: String::new(), idx: 0,
            manifest: json!({ "resources": ["stream"], "types": ["movie"], "idPrefixes": ["tt"] }),
        }
    }

    #[test]
    fn stream_provider_hosts_match_the_exact_manifest_hostname() {
        let allowed = json!(["torrentio.strem.fun"]);
        assert!(stream_provider_allowed(Some(&allowed), &stream_addon("https://torrentio.strem.fun/config/secret")));
        assert!(!stream_provider_allowed(Some(&allowed), &stream_addon("https://torrentio.strem.fun.evil.example/config")));
        assert!(!stream_provider_allowed(Some(&allowed), &stream_addon("https://other.example/torrentio.strem.fun")));
        assert!(stream_provider_allowed(None, &stream_addon("https://other.example/config")));
        assert!(!stream_provider_allowed(Some(&json!(null)), &stream_addon("https://torrentio.strem.fun/config")));
    }

    #[test]
    fn nuvio_is_exempt_only_for_its_own_events() {
        let nuvio = stream_addon("https://nuviosports.xyz/abc/config");
        assert!(nuvio_live(&nuvio, "nuvio_sport_dlv_event_1"));
        assert!(!nuvio_live(&nuvio, "tt1234567")); // a movie never goes to Nuvio
        assert!(!nuvio_live(&stream_addon("https://other.example/config"), "nuvio_sport_x")); // nor does another host get the pass
        assert!(!nuvio_live(&stream_addon("https://nuviosports.xyz.evil.example/c"), "nuvio_sport_x"));
        assert!(!stream_provider_allowed(Some(&json!(["torrentio.strem.fun"])), &nuvio)); // the allowlist itself is unchanged
    }

    #[test]
    fn livetv_is_exempt_only_for_local_games() {
        let local = stream_addon("http://127.0.0.1:3000");
        assert!(livetv_local(&local, "livetv:game:abc"));
        assert!(!livetv_local(&local, "tt1234567"));
        assert!(!livetv_local(&stream_addon("http://127.0.0.1.evil.example"), "livetv:game:abc"));
        assert!(!livetv_local(&stream_addon("https://other.example/config"), "livetv:game:abc"));
    }

    #[test]
    fn stream_selection_excludes_disallowed_provider() {
        let allowed = json!(["torrentio.strem.fun"]);
        let addons = [
            stream_addon("https://other.example/config"),
            stream_addon("https://torrentio.strem.fun/config"),
        ];
        let selected: Vec<_> = addons.iter().filter(|a|
            supports(a, "stream", "movie", "tt123") && stream_provider_allowed(Some(&allowed), a))
            .map(|a| url_host(&a.base).unwrap()).collect();
        assert_eq!(selected, ["torrentio.strem.fun"]);
    }
}

#[cfg(test)]
mod tmdb_tests {
    use super::*;
    #[test]
    fn saved_key_uses_tmdb_movie_meta_without_an_addon() {
        let key = "0123456789abcdef0123456789abcdef";
        let st = Arc::new(Mutex::new(State {
            config: json!({"tmdbApiKey":key}),
            tmdb_cache: HashMap::from([(("movie".into(), "tt1234567".into()), json!({"name":"TMDB title","tmdbRating":"8.2"}))]),
            shown: HashMap::new(), addons: vec![], library: json!({}), profile: MAIN_PROFILE.into(), profiles: vec![], pin_tries: Default::default(),
        }));
        let q = HashMap::from([("type".into(), "movie".into()), ("id".into(), "tt1234567".into())]);
        let meta = api(&st, "/api/meta", &q, None).unwrap().unwrap();
        assert_eq!(meta["name"], "TMDB title");
        assert_eq!(meta["id"], "tt1234567");
        assert_eq!(meta["type"], "movie");
        assert_eq!(meta["tmdbRating"], "8.2");
        // not on TMDB: fall back to the addons (none here), so the error names the id instead of showing a stub
        st.lock().unwrap().tmdb_cache.insert(("movie".into(), "tt1234567".into()), json!({}));
        assert!(api(&st, "/api/meta", &q, None).is_err());
        // a series found on TMDB with no addon still opens, with its TMDB details and an empty episode list
        st.lock().unwrap().tmdb_cache.insert(("series".into(), "tt7654321".into()), json!({"name":"TMDB show","tmdbRating":"7.5","genres":[],"description":null}));
        let q = HashMap::from([("type".into(), "series".into()), ("id".into(), "tt7654321".into())]);
        let show = api(&st, "/api/meta", &q, None).unwrap().unwrap();
        assert_eq!((show["name"].as_str(), show["type"].as_str(), show["videos"].as_array().map(Vec::len)), (Some("TMDB show"), Some("series"), Some(0)));
        assert!(show.get("genres").is_none() && show.get("description").is_none());
    }
    #[test]
    fn catalog_urls_page_with_skip() {
        assert_eq!(catalog_url("https://a.example", "movie", "top", 0), "https://a.example/catalog/movie/top.json");
        assert_eq!(catalog_url("https://a.example", "movie", "top", 100), "https://a.example/catalog/movie/top/skip=100.json");
    }

    #[test]
    fn real_debrid_transcode_helpers_pick_the_key_id_and_stream() {
        assert_eq!(rd_key("https://torrentio.strem.fun/resolve/realdebrid/KEY123/abc/null/0/file.mkv"), Some("KEY123"));
        assert_eq!(rd_key("https://other.example/video.mkv"), None);
        assert_eq!(rd_key("https://torrentio.strem.fun/resolve/realdebrid//abc"), None);
        assert_eq!(rd_id("https://12-4.download.real-debrid.com/d/ABCDEFGHJ2345SRV9/file.mkv"), Some("ABCDEFGHJ2345")); // 13-char id, server suffix dropped
        assert_eq!(rd_id("https://12-4.download.real-debrid.com/d/ABC123XYZ/file.mkv"), None); // too short to be an id
        assert_eq!(rd_id("https://example.com/video.mkv"), None);
        let all = json!({"apple":{"original":"https://a/o.m3u8","high":"https://a/h.m3u8"},"liveMP4":{"original":"https://a/o.mp4","high":"https://a/h.mp4"},"dash":{"high":"https://a/h.mpd"}});
        assert_eq!(rd_pick(&all), vec!["https://a/h.m3u8", "https://a/h.mp4", "https://a/o.m3u8", "https://a/o.mp4"]);
        assert_eq!(rd_pick(&json!({"liveMP4":{"original":"https://a/o.mp4"}})), vec!["https://a/o.mp4"]);
        assert!(rd_pick(&json!({"apple":{"full":"https://a/hls.m3u8"}})).is_empty());
        // media info as Real-Debrid returns it: audio tracks keyed by name
        let info = json!({"details":{"audio":{"eng1":{"codec":"EAC3","channels":7.1},"ita1":{"codec":"ac3"}},"video":{"und1":{"codec":"hevc"}}}});
        assert_eq!(rd_audio(&info), vec!["eac3", "ac3"]);
        assert_eq!(rd_audio_langs(&info), vec!["eng", "ita"]);
        assert!(rd_audio(&json!({"details":{}})).is_empty());
    }

    #[test]
    fn extracts_display_details_for_movies_and_series() {
        let movie = tmdb_fields(&json!({"title":"TMDB title","tagline":"A movie tagline","genres":[{"name":"Drama"}],"runtime":123,"release_date":"2025-04-11"}));
        assert_eq!(movie["name"], "TMDB title");
        assert_eq!(movie["tagline"], "A movie tagline");
        assert_eq!(movie["genres"], json!(["Drama"]));
        assert_eq!(movie["runtime"], "123 min");
        assert_eq!(movie["releaseInfo"], "2025");
        let series = tmdb_fields(&json!({"episode_run_time":[45],"first_air_date":"2020-10-02"}));
        assert_eq!(series["runtime"], "45 min/episode");
        assert_eq!(series["releaseInfo"], "2020");
    }

    #[test]
    fn resolves_movies_and_series_and_sanitizes_external_fields() {
        for (typ, result, resource) in [("movie", "movie_results", "movie"), ("series", "tv_results", "tv")] {
            let mut calls = Vec::new();
            let fields = tmdb_lookup(typ, "tt1234567", |path| {
                calls.push(path.to_owned());
                if path.starts_with("find/") { Ok(json!({result:[{"id":42}]})) }
                else { Ok(json!({"poster_path":"/poster.jpg","backdrop_path":"/../bad?key=1", "vote_average":8.25,"vote_count":10,"spoken_languages":[{"english_name":"English"}],"credits":{"cast":[{"name":"Actor","profile_path":"/actor.jpg"}],"crew":[{"name":"Director","job":"Director"}]},"videos":{"results":[{"site":"YouTube","type":"Trailer","key":"Abc_123-xyz"},{"site":"YouTube","type":"Trailer","key":"evil?key=1"}]}})) }
            }).unwrap();
            assert_eq!(calls, ["find/tt1234567?external_source=imdb_id".to_owned(), format!("{resource}/42?append_to_response=credits,videos")]);
            assert_eq!(fields["cast"][0]["portrait"], "https://image.tmdb.org/t/p/w185/actor.jpg");
            assert!(fields["background"].is_null());
            assert_eq!(fields["tmdbRating"], "8.2");
            assert_eq!(fields["trailerStreams"].as_array().unwrap().len(), 1);
            for key in ["id","type","sourceAddon","videos","imdbRating"] { assert!(fields.get(key).is_none()) }
        }
    }
    #[test]
    fn invalid_ids_no_matches_and_failures_do_not_create_metadata() {
        for id in ["", "tt1234567:1:2", "tt1234567?secret=1", "nm1234567", "tt???????"] {
            assert_eq!(tmdb_lookup("movie", id, |_| panic!("invalid ID must not fetch")).unwrap(), json!({}));
        }
        assert_eq!(tmdb_lookup("series", "tt1234567", |_| Ok(json!({"movie_results":[{"id":1}],"tv_results":[]}))).unwrap(), json!({}));
        assert!(tmdb_lookup("movie", "tt1234567", |_| Err("request failed".into())).is_err());
        let st = Arc::new(Mutex::new(State { config:json!({}),addons:vec![],library:json!({}),tmdb_cache:HashMap::new(),shown:HashMap::new(),profile:MAIN_PROFILE.into(),profiles:vec![],pin_tries:Default::default() }));
        assert_eq!(tmdb(&st,"movie","tt1234567"),json!({}));
        assert_eq!(api(&st,"/api/settings/tmdb",&HashMap::new(),None).unwrap(),Some(json!({"configured":false})));
    }

    #[test]
    fn similar_titles_mix_recommendations_and_similar_keyed_by_imdb() {
        let fetch = |p: &str| -> Result<Value, String> {
            if p.starts_with("find/tt0099785") { return Ok(json!({"movie_results":[{"id":771}],"tv_results":[]})) }
            if p.starts_with("movie/771/recommendations") { return Ok(json!({"results":[
                {"id":772,"title":"Home Alone 2","poster_path":"/h2.jpg","release_date":"1992-11-19"},
                {"id":771,"title":"Itself","poster_path":"/x.jpg"},
                {"id":9,"title":"No poster"},
                {"id":10,"title":"No IMDb","poster_path":"/n.jpg"}]})) }
            if p.starts_with("movie/771/similar") { return Ok(json!({"results":[{"id":772,"title":"Dup","poster_path":"/d.jpg"},{"id":11,"title":"Jingle","poster_path":"/j.jpg","release_date":"1996-11-22"}]})) }
            if let Some(rest) = p.strip_suffix("/external_ids?language=en-US") {
                return Ok(match rest { "movie/772" => json!({"imdb_id":"tt0104431"}), "movie/11" => json!({"imdb_id":"tt0116705"}), _ => json!({"imdb_id":null}) })
            }
            Err(format!("unexpected {p}"))
        };
        let (metas, complete) = similar_lookup("movie", "tt0099785", fetch).unwrap();
        assert!(complete);
        assert_eq!(metas.iter().map(|m| (m["id"].as_str().unwrap(), m["name"].as_str().unwrap())).collect::<Vec<_>>(), vec![("tt0104431", "Home Alone 2"), ("tt0116705", "Jingle")]);
        assert_eq!((metas[0]["type"].as_str(), metas[0]["releaseInfo"].as_str(), metas[0]["poster"].as_str()), (Some("movie"), Some("1992"), Some("https://image.tmdb.org/t/p/w500/h2.jpg")));
        let (_, complete) = similar_lookup("movie", "tt0099785", |p: &str| if p.contains("external_ids") { Err("down".into()) } else { fetch(p) }).unwrap();
        assert!(!complete, "a failed IMDb lookup is not cached");
        assert_eq!(similar_lookup("series", "bad", |_| panic!("invalid ID must not fetch")).unwrap().0.len(), 0);
        let st = Arc::new(Mutex::new(State { config:json!({}),addons:vec![],library:json!({}),tmdb_cache:HashMap::new(),shown:HashMap::new(),profile:MAIN_PROFILE.into(),profiles:vec![],pin_tries:Default::default() }));
        assert_eq!(api(&st,"/api/similar",&HashMap::from([("type".into(),"movie".into()),("id".into(),"tt0099785".into())]),None).unwrap(), Some(json!([])), "no TMDB key: empty row");
    }

    #[test]
    fn retry_missing_addons_reloads_failed_remote_addons_and_skips_off_and_loopback() {
        let cinemeta = "https://v3-cinemeta.strem.io/manifest.json";
        let torrentio = "https://torrentio.strem.fun/realdebrid=TESTKEY/manifest.json";
        let off_addon = "https://disabled.example/manifest.json";
        let local_addon = "http://127.0.0.1:3000/manifest.json";
        let st = Arc::new(Mutex::new(State {
            config: json!({ "addons": [cinemeta, torrentio, off_addon, local_addon], "off": [off_addon] }),
            addons: vec![Addon { base: base_of(cinemeta), manifest: json!({"name": "Cinemeta"}), url: cinemeta.into(), idx: 0 }],
            library: json!({}), tmdb_cache: HashMap::new(), shown: HashMap::new(),
            profile: MAIN_PROFILE.into(), profiles: vec![], pin_tries: Default::default(),
        }));
        assert!(has_missing_addons(&st));
        let added = retry_missing_addons_with(&st, |u| {
            assert_eq!(u, torrentio, "must only retry the missing enabled remote addon");
            Ok(json!({"name": "Torrentio RD", "resources": ["stream"], "types": ["movie"]}))
        });
        assert_eq!(added, 1);
        assert!(!has_missing_addons(&st));
        let s = st.lock().unwrap();
        assert_eq!(s.addons.len(), 2);
        assert_eq!(s.addons[1].manifest["name"], "Torrentio RD");
        assert_eq!(s.addons[1].idx, 1);
    }

    #[test]
    fn stream_errors_surface_when_no_addon_succeeds() {
        // Missing startup addon with no loaded stream addons -> error instead of empty list
        let err = collect_resource_results("stream", "streams", vec![], 1, "movie", "tt0099785").unwrap_err();
        assert!(err.contains("failed to load"), "{err}");
        // All queried stream addons fail -> error naming addon and failure
        let err = collect_resource_results("stream", "streams", vec![(Err("HTTP 429".into()), json!("Torrentio RD"))], 0, "movie", "tt0099785").unwrap_err();
        assert_eq!(err, "Stream lookup failed: Torrentio RD (HTTP 429)");
        // One fails, one succeeds -> succeeds with the working addon's streams
        let ok = collect_resource_results("stream", "streams", vec![
            (Err("HTTP 502".into()), json!("Broken")),
            (Ok(json!({"streams": [{"url": "https://x/1", "title": "Home Alone"}]})), json!("Torrentio RD")),
        ], 0, "movie", "tt0099785").unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0]["addonName"], "Torrentio RD");
        // One succeeds with 0 streams -> legitimately empty, not an error
        let empty = collect_resource_results("stream", "streams", vec![(Ok(json!({"streams": []})), json!("Torrentio RD"))], 0, "movie", "tt0099785").unwrap();
        assert!(empty.is_empty());
        // Subtitles errors still stay non-fatal
        let subs = collect_resource_results("subtitles", "subtitles", vec![(Err("HTTP 500".into()), json!("Subs"))], 0, "movie", "tt0099785").unwrap();
        assert!(subs.is_empty());
        // Direct URLs, safe http/https externalUrls (e.g. WatchHub), and infoHash entries are kept; unsafe/empty entries are dropped
        let mixed = collect_resource_results("stream", "streams", vec![(Ok(json!({"streams": [
            {"url": "https://cdn.example/video.mp4", "title": "Direct"},
            {"externalUrl": "https://www.netflix.com/title/123", "name": "Netflix"},
            {"externalUrl": "javascript:alert(1)", "name": "Bad"},
            {"infoHash": "0123456789abcdef0123456789abcdef01234567", "title": "P2P"},
            {"title": "Empty"}
        ]})), json!("Mixed"))], 0, "movie", "tt0099785").unwrap();
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[0]["title"], "Direct");
        assert_eq!(mixed[1]["name"], "Netflix");
        assert_eq!(mixed[2]["title"], "P2P");
    }

    #[test]
    fn provider_catalog_matching_supports_streaming_catalogs_without_tmdb() {
        assert!(catalog_matches_provider(&json!({"id": "nfx", "name": "Netflix"}), "8"));
        assert!(catalog_matches_provider(&json!({"id": "streaming.nfx", "name": "Top"}), "8"));
        assert!(catalog_matches_provider(&json!({"id": "amp", "name": "Prime Video"}), "9"));
        assert!(catalog_matches_provider(&json!({"id": "dnp", "name": "Disney+"}), "337"));
        assert!(catalog_matches_provider(&json!({"id": "hbm", "name": "Max"}), "1899"));
        assert!(!catalog_matches_provider(&json!({"id": "top", "name": "IMAX Specials"}), "1899"));
        assert!(!catalog_matches_provider(&json!({"id": "top", "name": "Popular"}), "8"));
        let cine = json!({"extra": [{"name": "genre", "options": ["Action", "Science Fiction", "Comedy"]}]});
        assert_eq!(catalog_genre_option(&cine, "Sci-Fi").as_deref(), Some("Science Fiction"));
        assert_eq!(catalog_genre_option(&cine, "Action").as_deref(), Some("Action"));
    }

    #[test]
    fn tier_trending_path_pre_filters_kids_and_teen_discover() {
        let km = tier_trending_path("movie", "", "", "NZ", "", "2026-12-27", "kids").unwrap();
        assert!(km.starts_with("discover/movie?sort_by=popularity.desc"));
        assert!(km.contains("certification.lte=PG"));
        assert!(km.contains("with_genres=10751|16"));
        assert!(km.contains("without_genres=27,53,80"));
        let ks = tier_trending_path("series", "", "", "NZ", "", "2026-12-27", "kids").unwrap();
        assert!(ks.starts_with("discover/tv?sort_by=popularity.desc"));
        assert!(ks.contains("with_genres=10762|16|10751"));
        let tm = tier_trending_path("movie", "", "", "NZ", "", "2026-12-27", "teen").unwrap();
        assert!(tm.contains("certification.lte=PG-13"));
        let am = tier_trending_path("movie", "", "", "NZ", "", "2026-12-27", "adult").unwrap();
        assert!(am.starts_with("trending/movie/week"));
    }

    #[test]
    fn keyless_tier_genre_ok_filters_kids_and_teen() {
        let anim_fam = json!({ "genres": ["Animation", "Family", "Adventure"] });
        let dark_anim = json!({ "genres": ["Animation", "Horror", "Thriller"] });
        let action = json!({ "genres": ["Action", "Sci-Fi"] });
        let horror = json!({ "genres": ["Horror"] });
        let none = json!({ "genres": [] });
        assert!(keyless_tier_genre_ok(&anim_fam, crate::age_tier::KIDS));
        assert!(!keyless_tier_genre_ok(&dark_anim, crate::age_tier::KIDS));
        assert!(!keyless_tier_genre_ok(&action, crate::age_tier::KIDS));
        assert!(!keyless_tier_genre_ok(&none, crate::age_tier::KIDS));
        assert!(keyless_tier_genre_ok(&action, crate::age_tier::TEEN));
        assert!(!keyless_tier_genre_ok(&horror, crate::age_tier::TEEN));
    }
}
