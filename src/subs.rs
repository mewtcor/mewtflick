// Subtitles for the TV and the web player (/api/subs, /api/settings/sublang).
//
// /api/subs?type=&id=&filename= asks every subtitle addon installed on the server (core's /api/subtitles) and Stremio's public
// OpenSubtitles v3 addon (its rows are dropped when an installed addon is OpenSubtitles), so there are subtitles even with no subtitle
// addon installed. Each row's
// language is cleaned up to one code ("en", "eng", "English" all become "eng") with an English name, rows are de-duplicated by URL,
// and the list is grouped by language: the saved language first, then English, then the rest by name. Answers are kept 30 minutes.
//
// The saved language ("eng", or "off" for no subtitles) lives in sublang.json in the data folder, shared by every TV and browser.
// Files themselves are fetched by the client (the TV) or through /api/vtt (browsers).
use crate::core;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const OPENSUBS: &str = "https://opensubtitles-v3.strem.io";
const FILE: &str = "sublang.json";
const KEEP: Duration = Duration::from_secs(30 * 60);

/// (ISO 639-2/B code, ISO 639-1 code, English name). The first column is what /api/subs sends; the others are accepted on the way in.
const LANGS: &[(&str, &str, &str)] = &[
    ("eng", "en", "English"), ("spa", "es", "Spanish"), ("spl", "", "Spanish (Latin America)"), ("fre", "fr", "French"), ("ger", "de", "German"),
    ("ita", "it", "Italian"), ("por", "pt", "Portuguese"), ("pob", "", "Portuguese (Brazil)"), ("dut", "nl", "Dutch"), ("swe", "sv", "Swedish"),
    ("nor", "no", "Norwegian"), ("dan", "da", "Danish"), ("fin", "fi", "Finnish"), ("ice", "is", "Icelandic"), ("pol", "pl", "Polish"),
    ("cze", "cs", "Czech"), ("slo", "sk", "Slovak"), ("slv", "sl", "Slovenian"), ("hrv", "hr", "Croatian"), ("scc", "sr", "Serbian"),
    ("bos", "bs", "Bosnian"), ("mac", "mk", "Macedonian"), ("bul", "bg", "Bulgarian"), ("rum", "ro", "Romanian"), ("hun", "hu", "Hungarian"),
    ("gre", "el", "Greek"), ("tur", "tr", "Turkish"), ("rus", "ru", "Russian"), ("ukr", "uk", "Ukrainian"), ("bel", "be", "Belarusian"),
    ("est", "et", "Estonian"), ("lav", "lv", "Latvian"), ("lit", "lt", "Lithuanian"), ("alb", "sq", "Albanian"), ("geo", "ka", "Georgian"),
    ("arm", "hy", "Armenian"), ("ara", "ar", "Arabic"), ("heb", "he", "Hebrew"), ("per", "fa", "Persian"), ("kur", "ku", "Kurdish"),
    ("hin", "hi", "Hindi"), ("ben", "bn", "Bengali"), ("urd", "ur", "Urdu"), ("tam", "ta", "Tamil"), ("tel", "te", "Telugu"),
    ("mal", "ml", "Malayalam"), ("sin", "si", "Sinhala"), ("tha", "th", "Thai"), ("vie", "vi", "Vietnamese"), ("ind", "id", "Indonesian"),
    ("may", "ms", "Malay"), ("tgl", "tl", "Tagalog"), ("chi", "zh", "Chinese"), ("zht", "", "Chinese (Traditional)"), ("jpn", "ja", "Japanese"),
    ("kor", "ko", "Korean"), ("cat", "ca", "Catalan"), ("baq", "eu", "Basque"), ("glg", "gl", "Galician"), ("afr", "af", "Afrikaans"),
    ("swa", "sw", "Swahili"), ("epo", "eo", "Esperanto"),
];
/// Other spellings addons use: ISO 639-2/T codes and a few OpenSubtitles oddities.
const ALIASES: &[(&str, &str)] = &[("fra", "fre"), ("deu", "ger"), ("nld", "dut"), ("ces", "cze"), ("slk", "slo"), ("srp", "scc"), ("ron", "rum"),
    ("ell", "gre"), ("isl", "ice"), ("mkd", "mac"), ("sqi", "alb"), ("kat", "geo"), ("hye", "arm"), ("fas", "per"), ("msa", "may"), ("zho", "chi"),
    ("eus", "baq"), ("pt-br", "pob"), ("pt_br", "pob"), ("ptbr", "pob"), ("es-419", "spl"), ("ea", "spl"), ("zh-tw", "zht"), ("zh_tw", "zht"),
    ("zh-cn", "chi"), ("ze", "chi"), ("pb", "pob"), ("nob", "nor"), ("nno", "nor"), ("fil", "tgl")];

/// Any spelling of a language ("en", "ENG", "English", "pt-BR") as (code, name). Unknown ones keep their text, lower-cased, as the
/// code and upper-cased as the name; an empty or "und" one is ("und", "Unknown").
pub fn norm(raw: &str) -> (String, String) {
    let l = raw.trim().to_lowercase();
    if l.is_empty() || l == "und" || l == "unknown" { return ("und".into(), "Unknown".into()) }
    let l = ALIASES.iter().find(|(a, _)| *a == l).map_or(l.as_str(), |(_, c)| c).to_string();
    match LANGS.iter().find(|(b, one, name)| *b == l || (!one.is_empty() && *one == l) || name.to_lowercase() == l) {
        Some((b, _, name)) => (b.to_string(), name.to_string()),
        None => (l.clone(), raw.trim().to_uppercase()),
    }
}

/// Every spelling of a language code for mpv's slang option: "fre" -> "fre,fr,fra".
pub fn spellings(code: &str) -> String {
    let one = LANGS.iter().find(|(c, _, _)| *c == code).map(|(_, one, _)| *one).filter(|o| !o.is_empty());
    std::iter::once(code).chain(one).chain(ALIASES.iter().filter(|(_, c)| *c == code).map(|(a, _)| *a)).collect::<Vec<_>>().join(",")
}

/// The choices for a language setting: [{"code", "name"}].
pub fn languages() -> Value { LANGS.iter().map(|(c, _, n)| json!({ "code": c, "name": n })).collect() }

/// The saved language: "eng" by default, "off" for none.
pub fn pref() -> String {
    std::fs::read_to_string(FILE).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["lang"].as_str().map(String::from)).unwrap_or_else(|| "eng".into())
}

/// GET answers the saved language; POST {"lang": any spelling or "off"} saves it.
pub fn setting(body: Option<&Value>) -> Result<Value, String> {
    if let Some(b) = body {
        let raw = b["lang"].as_str().unwrap_or("");
        let code = if raw.eq_ignore_ascii_case("off") { "off".to_string() } else { norm(raw).0 };
        if code == "und" { return Err("unknown language".into()) }
        std::fs::write(FILE, json!({ "lang": code }).to_string()).map_err(|_| "could not save the subtitle language")?;
    }
    let lang = pref();
    let name = if lang == "off" { "Off".to_string() } else { norm(&lang).1 };
    Ok(json!({ "lang": lang, "name": name, "languages": languages() }))
}

#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, (Instant, Vec<Value>)>>);

fn get_json(url: &str) -> Option<Value> {
    let mut r = ureq::get(url).config().timeout_global(Some(Duration::from_secs(10))).build().call().ok()?;
    serde_json::from_slice(&r.body_mut().with_config().limit(4 << 20).read_to_vec().ok()?).ok()
}

/// Percent-encode a path segment, keeping ':' (Stremio ids look like tt123:1:2).
fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~:".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Rows from the installed addons and OpenSubtitles, cleaned up, before sorting.
fn fetch(st: &core::Shared, q: &HashMap<String, String>) -> Vec<Value> {
    let g = |k: &str| q.get(k).map_or("", |s| s.as_str()).to_string();
    let (typ, id, file) = (g("type"), g("id"), g("filename"));
    let installed = || core::api(st, "/api/subtitles", q, None).ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let opensubs = || {
        if typ.is_empty() || id.is_empty() { return vec![] }
        let extra = if file.is_empty() { String::new() } else { format!("/filename={}", enc(&file)) };
        get_json(&format!("{OPENSUBS}/subtitles/{}/{}{extra}.json", enc(&typ), enc(&id)))
            .and_then(|v| v["subtitles"].as_array().cloned()).unwrap_or_default().into_iter()
            .map(|mut s| { s["addonName"] = json!("OpenSubtitles"); s }).collect()
    };
    let (a, mut b) = std::thread::scope(|sc| { let h = sc.spawn(opensubs); (installed(), h.join().unwrap_or_default()) });
    // an installed OpenSubtitles addon (maybe set up with an account) wins over the public one
    if a.iter().any(|s| s["addonName"].as_str().is_some_and(|n| n.to_lowercase().contains("opensub"))) { b.clear() }
    let mut seen = std::collections::HashSet::new();
    a.into_iter().chain(b).filter_map(|s| {
        let url = s["url"].as_str().filter(|u| u.starts_with("http"))?.to_string();
        if !seen.insert(url.clone()) { return None }
        let (code, name) = norm(s["lang"].as_str().unwrap_or(""));
        let src = s["addonName"].as_str().unwrap_or("Addon").to_string();
        Some(json!({ "lang": code, "name": name, "url": url, "src": src, "label": s["label"].as_str().unwrap_or("") }))
    }).collect()
}

// Release words a subtitle's label and the playing copy's name can share; spellings of one source become one word.
fn release_words(s: &str) -> (Option<&'static str>, Option<&'static str>, Option<String>) {
    let l = s.to_lowercase();
    let w: Vec<&str> = l.split(|c: char| !c.is_ascii_alphanumeric() && c != '+').filter(|w| !w.is_empty()).collect();
    let has = |xs: &[&str]| w.iter().any(|t| xs.contains(t));
    let source = if l.contains("web-dl") || l.contains("web dl") || has(&["webdl", "webrip", "web"]) { Some("web") }
        else if l.contains("blu-ray") || has(&["bluray", "bdrip", "brrip", "bdremux", "bd"]) { Some("bluray") }
        else if has(&["hdtv", "tvrip"]) { Some("hdtv") } else if has(&["dvdrip", "dvd"]) { Some("dvd") } else { None };
    let service = if has(&["dsnp", "disney+", "disney"]) { Some("dsnp") } else if has(&["amzn", "amazon"]) { Some("amzn") }
        else if has(&["nf", "netflix"]) { Some("nf") } else if has(&["hmax", "max", "hbo"]) { Some("hmax") } else if has(&["atvp", "appletv"]) { Some("atvp") }
        else if has(&["hulu"]) { Some("hulu") } else { None };
    // a scene group ends a release name: "...x264-GROUP"
    let base = l.rsplit_once('.').filter(|(_, ext)| ext.len() <= 4).map_or(l.as_str(), |(b, _)| b);
    let group = base.rsplit_once('-').map(|(_, g)| g.trim().to_string()).filter(|g| g.len() >= 2 && g.chars().all(|c| c.is_ascii_alphanumeric()));
    (source, service, group)
}
/// How well a subtitle's label fits the playing copy, from their names alone (no download): the same group, service and source
/// count for it, a different source against it. Subtitles made for another cut of a video drift scene by scene.
fn fit(label: &str, release: &str) -> i32 {
    if release.is_empty() || label.is_empty() { return 0 }
    let ((ls, lv, lg), (rs, rv, rg)) = (release_words(label), release_words(release));
    let mut n = 0;
    if lg.is_some() && lg == rg { n += 3 }
    if lv.is_some() && rv.is_some() { n += if lv == rv { 2 } else { -1 } }
    if ls.is_some() && rs.is_some() { n += if ls == rs { 2 } else { -2 } }
    n
}

/// Groups by language, `want` first, then English, then the rest by name; within a language the chosen subtitle
/// provider's rows lead (the same setting the desktop app uses), and inside that the ones whose label fits the playing copy's
/// name (`release`), otherwise each row keeps its addon's order.
fn arrange(mut rows: Vec<Value>, want: &str, provider: &str, release: &str) -> Value {
    rows.sort_by_key(|r| (r["src"].as_str() != Some(provider), -fit(r["label"].as_str().unwrap_or(""), release))); // stable: keeps order inside each group
    let mut langs: Vec<(String, String, Vec<Value>)> = Vec::new();
    for r in rows {
        let code = r["lang"].as_str().unwrap_or("und").to_string();
        match langs.iter_mut().find(|(c, _, _)| *c == code) {
            Some((_, _, l)) => l.push(r),
            None => langs.push((code, r["name"].as_str().unwrap_or("").to_string(), vec![r])),
        }
    }
    let rank = |c: &str| if c == want { 0 } else if c == "eng" { 1 } else if c == "und" { 3 } else { 2 };
    langs.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.1.cmp(&b.1)));
    let summary: Vec<Value> = langs.iter().map(|(c, n, l)| json!({ "code": c, "name": n, "count": l.len() })).collect();
    let subs: Vec<Value> = langs.into_iter().flat_map(|(_, _, l)| l).collect();
    json!({ "pref": want, "langs": summary, "subs": subs })
}

/// `/api/subs`: see the top of this file.
pub fn list(st: &core::Shared, cache: &Cache, q: &HashMap<String, String>) -> Value {
    let key = format!("{}|{}|{}", q.get("type").map_or("", |s| s), q.get("id").map_or("", |s| s), q.get("filename").map_or("", |s| s));
    let hit = { let mut c = cache.0.lock().unwrap(); c.retain(|_, (t, _)| t.elapsed() < KEEP); c.get(&key).map(|(_, v)| v.clone()) };
    let rows = match hit {
        Some(v) => v,
        None => {
            let v = fetch(st, q);
            if !v.is_empty() { cache.0.lock().unwrap().insert(key, (Instant::now(), v.clone())); } // an empty answer may be an addon timing out: ask again next time
            v
        }
    };
    let provider = core::api(st, "/api/settings/subtitles", &HashMap::new(), None).ok().flatten()
        .and_then(|v| v["provider"].as_str().map(str::to_string)).unwrap_or_default();
    arrange(rows, &pref(), &provider, q.get("release").map_or("", |s| s.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_become_one_code() {
        for s in ["en", "eng", "English", " ENG "] { assert_eq!(norm(s), ("eng".into(), "English".into())) }
        assert_eq!(norm("fra").0, "fre");
        assert_eq!(norm("pt-BR"), ("pob".into(), "Portuguese (Brazil)".into()));
        assert_eq!(norm(""), ("und".into(), "Unknown".into()));
        assert_eq!(norm("xx"), ("xx".into(), "XX".into()));
    }

    #[test]
    fn saved_language_leads_then_english_then_by_name() {
        let r = |l: &str, u: &str| { let (c, n) = norm(l); json!({ "lang": c, "name": n, "url": u }) };
        let v = arrange(vec![r("ger", "1"), r("eng", "2"), r("spa", "3"), r("", "4"), r("fre", "5"), r("spa", "6")], "spa", "", "");
        let codes: Vec<&str> = v["langs"].as_array().unwrap().iter().map(|l| l["code"].as_str().unwrap()).collect();
        assert_eq!(codes, ["spa", "eng", "fre", "ger", "und"]);
        let urls: Vec<&str> = v["subs"].as_array().unwrap().iter().map(|s| s["url"].as_str().unwrap()).collect();
        assert_eq!(urls, ["3", "6", "2", "5", "1", "4"]);
        assert_eq!(v["langs"][0]["count"], 2);
    }

    #[test]
    fn chosen_provider_leads_within_its_language() {
        let r = |l: &str, u: &str, src: &str| { let (c, n) = norm(l); json!({ "lang": c, "name": n, "url": u, "src": src }) };
        let pop = "🍿 Subtitles: Extended";
        let v = arrange(vec![r("eng", "os1", "OpenSubtitles"), r("spa", "os2", "OpenSubtitles"), r("eng", "p1", pop), r("eng", "p2", pop)], "eng", pop, "");
        let urls: Vec<&str> = v["subs"].as_array().unwrap().iter().map(|s| s["url"].as_str().unwrap()).collect();
        assert_eq!(urls, ["p1", "p2", "os1", "os2"]);
    }

    #[test]
    fn labels_that_fit_the_copy_lead_inside_the_provider() {
        let pop = "🍿 Subtitles: Extended";
        let r = |u: &str, label: &str| json!({ "lang": "eng", "name": "English", "url": u, "src": pop, "label": label });
        let rel = "Phineas and Ferb S01E14 1080p DSNP WEB-DL DDP5.1 H.264-NTb";
        let v = arrange(vec![r("a", "#1"), r("b", "BluRay 1080p"), r("c", "Disney+ WEB-DL · 1080p · AndreMor"), r("d", "#3")], "eng", pop, rel);
        let order: Vec<&str> = v["subs"].as_array().unwrap().iter().map(|x| x["url"].as_str().unwrap()).collect();
        assert_eq!(order, ["c", "a", "d", "b"]);
        assert_eq!(fit("Show.S01E14.1080p.WEB.H264-NTb.srt", rel), 5);
        assert_eq!(fit("#1", rel), 0);
        assert_eq!(fit("anything", ""), 0);
    }
}
