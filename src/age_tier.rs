#![allow(dead_code)] // standalone desktop binary uses a subset of Ages
// Age tiers & content classification: what a profile may browse and watch.
//
// Three household tiers (legacy "preteen" normalizes to "teen"):
//   kids  (0) — G, PG, TV-Y, TV-Y7, TV-G, TV-PG (NZ G/PG; CSM <= 10). Horror blocked; unrated blocked.
//   teen  (1) — up to PG-13, TV-14 (NZ M/RP13/R13; AU M; GB 12/12A; CSM 11..14). Unrated allowed unless Adult/NC-17.
//   adult (2) — unrestricted (mewt).
//
// Explicit adult titles (TMDB adult=true, NC-17, X, XXX, X18+, R18 BBFC) are hard-hidden from Search as well as
// Browse on kids/teen profiles. Normal mature titles (R, TV-MA, R16, R18, Horror/unrated for kids) are hidden in
// Home/Browse/Rails/Similar, shown in Search with a lock badge, and can be opened/played via Parent PIN (one-time
// 4-hour grant or permanent per-profile allowlist).
//
// Sources:
//   1. Per-profile overrides (`age-overrides.json` -> `_profiles[profile_id][key] = "allow" | "block"`)
//   2. Global title overrides (`age-overrides.json` -> `"movie:tt...": "kids" | "teen" | "adult"`)
//   3. TMDB (`find/<imdb>` for adult + Horror genre 27 + title, then `release_dates`/`content_ratings` with NZ->AU->US->GB fallback)
//   4. Optional MDBList API key (`config.json` -> `mdblistApiKey`) for Common Sense Media `age_rating` (cached permanently)
//
// age-cache.json persists lookups across server restarts (schema v=2).

use crate::core;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const FILE: &str = "age-overrides.json";
pub const CACHE_FILE: &str = "age-cache.json";
pub const TIERS: [&str; 3] = ["kids", "teen", "adult"];
pub const KIDS: u8 = 0;
pub const TEEN: u8 = 1;
pub const ADULT: u8 = 2;
const CACHE_VER: u8 = 2;
const HORROR_GENRE: u64 = 27;
const GRANT_TTL: Duration = Duration::from_secs(4 * 3600);

/// Canonical tier name; accepts legacy "preteen" as "teen".
pub fn canon(t: &str) -> Option<&'static str> {
    match t.trim().to_ascii_lowercase().as_str() {
        "kids" => Some("kids"),
        "teen" | "preteen" => Some("teen"),
        "adult" => Some("adult"),
        _ => None,
    }
}

/// A tier's numeric rank (kids 0, teen 1, adult 2). Legacy "preteen" maps to teen (1).
pub fn rank(t: &str) -> Option<u8> {
    match canon(t)? {
        "kids" => Some(KIDS),
        "teen" => Some(TEEN),
        "adult" => Some(ADULT),
        _ => None,
    }
}

/// Normalize Stremio type + id (stripping episode suffix `:S:E`) into `"movie:<id>"` or `"tv:<id>"`.
pub fn canon_key(typ: &str, id: &str) -> String {
    let res = if typ == "movie" { "movie" } else { "tv" };
    let base = id.split(':').next().unwrap_or("").trim();
    format!("{res}:{base}")
}

/// Country-specific certification mapping: returns `(rank, explicit_adult)`.
fn cert_rank(country: &str, raw: &str) -> Option<(u8, bool)> {
    let c = raw.trim().to_ascii_uppercase();
    if c.is_empty() || matches!(c.as_str(), "NR" | "UNRATED" | "NOT RATED" | "N/A" | "NONE") {
        return None;
    }
    match country {
        "NZ" => match c.as_str() {
            "G" | "PG" => Some((KIDS, false)),
            "M" | "RP13" | "R13" | "PG13" => Some((TEEN, false)),
            "R15" | "RP16" | "R16" | "16" | "RP18" | "R18" | "18" => Some((ADULT, false)),
            "X" | "XXX" => Some((ADULT, true)),
            _ => None,
        },
        "AU" => match c.as_str() {
            "G" | "PG" | "C" | "P" | "CTC" => Some((KIDS, false)),
            "M" => Some((TEEN, false)),
            "MA15+" | "MA 15+" | "R18+" | "R 18+" | "AV15+" => Some((ADULT, false)),
            "X18+" | "X 18+" | "RC" => Some((ADULT, true)),
            _ => None,
        },
        "US" => match c.as_str() {
            "G" | "PG" | "TV-Y" | "TV-Y7" | "TV-Y7-FV" | "TV-G" | "TV-PG" => Some((KIDS, false)),
            "PG-13" | "TV-14" => Some((TEEN, false)),
            "R" | "TV-MA" => Some((ADULT, false)),
            "NC-17" | "X" | "XXX" => Some((ADULT, true)),
            _ => None,
        },
        "GB" => match c.as_str() {
            "U" | "PG" | "UC" => Some((KIDS, false)),
            "12" | "12A" => Some((TEEN, false)),
            "15" | "18" => Some((ADULT, false)),
            "R18" => Some((ADULT, true)),
            _ => None,
        },
        _ => None,
    }
}

/// Strictest certification from TMDB's `release_dates` / `content_ratings`, trying the user's region first then NZ -> AU -> US -> GB.
fn tmdb_cert(v: &Value) -> Option<(u8, bool, String)> { tmdb_cert_for(v, "NZ") }

fn tmdb_cert_for(v: &Value, region: &str) -> Option<(u8, bool, String)> {
    let results = v["results"].as_array()?;
    let reg = region.trim().to_ascii_uppercase();
    let mut order: Vec<&str> = Vec::with_capacity(5);
    if matches!(reg.as_str(), "NZ" | "AU" | "US" | "GB") { order.push(reg.as_str()); }
    for c in ["NZ", "AU", "US", "GB"] { if !order.contains(&c) { order.push(c); } }
    for country in order {
        let Some(entry) = results.iter().find(|r| r["iso_3166_1"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(country))) else {
            continue;
        };
        let raw_certs: Vec<&str> = match entry["release_dates"].as_array() {
            Some(d) => d.iter().filter_map(|r| r["certification"].as_str()).collect(),
            None => entry["rating"].as_str().into_iter().collect(),
        };
        let mut best: Option<(u8, bool, String)> = None;
        for raw in raw_certs {
            let Some((rk, exp)) = cert_rank(country, raw) else { continue };
            let label = if country == "US" { raw.trim().to_string() } else { format!("{} ({country})", raw.trim()) };
            let replace = match &best {
                None => true,
                Some((brk, bexp, _)) => (rk, exp) > (*brk, *bexp),
            };
            if replace {
                best = Some((rk, exp, label));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn csm_rank(age: u8) -> u8 {
    if age <= 10 { KIDS } else if age <= 14 { TEEN } else { ADULT }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetaInfo {
    pub tid: Option<u64>,
    pub title: Option<String>,
    pub cert: Option<String>,
    pub rank: Option<u8>,
    pub adult: bool,
    pub horror: bool,
    pub csm_age: Option<u8>,
    pub has_mdblist: bool,
    pub v: u8,
}

impl MetaInfo {
    fn from_json(e: &Value) -> Option<MetaInfo> {
        let v = e["v"].as_u64().unwrap_or(0) as u8;
        if v < CACHE_VER {
            return None; // refresh v1 entries once so horror/adult/NZ certs are populated
        }
        Some(MetaInfo {
            tid: e["tid"].as_u64(),
            title: e["title"].as_str().map(String::from),
            cert: e["cert"].as_str().map(String::from),
            rank: e["rank"].as_u64().map(|r| r as u8).filter(|r| *r <= ADULT),
            adult: e["adult"] == true,
            horror: e["horror"] == true,
            csm_age: e["csmAge"].as_u64().map(|a| a.min(25) as u8),
            has_mdblist: e["hasMdblist"] == true,
            v,
        })
    }

    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("v".into(), json!(CACHE_VER));
        if let Some(t) = self.tid { o.insert("tid".into(), json!(t)); }
        if let Some(t) = &self.title { o.insert("title".into(), json!(t)); }
        if let Some(c) = &self.cert { o.insert("cert".into(), json!(c)); }
        if let Some(r) = self.rank { o.insert("rank".into(), json!(r)); }
        if self.adult { o.insert("adult".into(), json!(true)); }
        if self.horror { o.insert("horror".into(), json!(true)); }
        if let Some(a) = self.csm_age { o.insert("csmAge".into(), json!(a)); }
        if self.has_mdblist { o.insert("hasMdblist".into(), json!(true)); }
        Value::Object(o)
    }

    pub fn effective_rank(&self) -> Option<u8> {
        match (self.rank, self.csm_age.map(csm_rank)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub fn display_cert(&self) -> String {
        match (&self.cert, self.csm_age) {
            (Some(c), Some(a)) => format!("{c} · {a}+"),
            (Some(c), None) => c.clone(),
            (None, Some(a)) => format!("{a}+"),
            (None, None) => "Unrated".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub allowed: bool,
    pub hide_in_search: bool,
    pub reason: String,
    pub cert: String,
    pub source: &'static str,
    pub horror: bool,
    pub adult: bool,
    pub csm_age: Option<u8>,
}

impl Verdict {
    fn open(cert: String, source: &'static str, info: Option<&MetaInfo>) -> Verdict {
        Verdict {
            allowed: true,
            hide_in_search: false,
            reason: String::new(),
            cert,
            source,
            horror: info.is_some_and(|i| i.horror),
            adult: info.is_some_and(|i| i.adult),
            csm_age: info.and_then(|i| i.csm_age),
        }
    }

    pub fn to_json(&self, hide: bool) -> Value {
        json!({
            "allowed": self.allowed,
            "hide": hide,
            "cert": self.cert,
            "reason": self.reason,
            "source": self.source,
            "horror": self.horror,
            "adult": self.adult,
            "csmAge": self.csm_age,
        })
    }
}

/// Optional MDBList enrichment: extracts Common Sense Media `age_rating` and fallback US certification.
fn mdblist_lookup(key: &str, imdb: &str) -> Option<(Option<u8>, Option<String>)> {
    if key.is_empty() || !imdb.starts_with("tt") { return None }
    let url = format!("https://api.mdblist.com/?apikey={key}&i={imdb}");
    let mut r = ureq::get(&url).config().timeout_global(Some(Duration::from_secs(10))).build().call().ok()?;
    let text = r.body_mut().read_to_string().ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v["response"] == false { return None }
    let csm = v["age_rating"].as_u64().filter(|a| *a > 0 && *a <= 25).map(|a| a as u8);
    let cert = v["certification"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    Some((csm, cert))
}

/// TMDB + optional MDBList lookup for an IMDb id. Returns None on transient network error so it isn't cached.
fn lookup(
    res: &str,
    imdb: &str,
    region: &str,
    fetch: impl Fn(&str) -> Result<Value, String>,
    mdb: impl Fn(&str) -> Option<(Option<u8>, Option<String>)>,
    has_mdb: bool,
) -> Option<MetaInfo> {
    if !core::valid_tmdb_id(if res == "movie" { "movie" } else { "series" }, imdb) {
        return Some(MetaInfo { v: CACHE_VER, ..Default::default() });
    }
    let found = fetch(&format!("find/{imdb}?external_source=imdb_id")).ok()?;
    let hit = found[format!("{res}_results")].as_array().and_then(|a| a.first());
    let mut info = MetaInfo { v: CACHE_VER, has_mdblist: has_mdb, ..Default::default() };
    if let Some(h) = hit {
        let tid = h["id"].as_u64().filter(|i| *i > 0);
        info.tid = tid;
        info.title = h["title"].as_str().or_else(|| h["name"].as_str()).map(String::from);
        info.adult = h["adult"] == true;
        info.horror = h["genre_ids"].as_array().is_some_and(|g| g.iter().any(|x| x.as_u64() == Some(HORROR_GENRE)));
        if let Some(tid) = tid {
            let what = if res == "movie" { "release_dates" } else { "content_ratings" };
            let certs = fetch(&format!("{res}/{tid}/{what}?language=en-US")).ok()?;
            if let Some((rk, exp, label)) = tmdb_cert_for(&certs, region) {
                info.rank = Some(rk);
                info.adult = info.adult || exp;
                info.cert = Some(label);
            }
        }
    }
    if has_mdb {
        if let Some((csm, mcert)) = mdb(imdb) {
            info.csm_age = csm;
            if info.cert.is_none() {
                if let Some(mc) = mcert {
                    if let Some((rk, exp)) = cert_rank("US", &mc) {
                        info.rank = Some(rk);
                        info.adult = info.adult || exp;
                        info.cert = Some(mc);
                    }
                }
            }
        }
    }
    Some(info)
}

/// `"movie:<id>"` or `"tv:<id>"`, id a TMDB number or an IMDb id.
pub fn valid_key(k: &str) -> bool {
    k.split_once(':').is_some_and(|(r, id)| {
        matches!(r, "movie" | "tv") && !id.is_empty() && id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn valid_profile_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 16 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProfileRule { Allow, Block }

impl ProfileRule {
    pub fn parse(s: &str) -> Option<ProfileRule> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(ProfileRule::Allow),
            "block" => Some(ProfileRule::Block),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self { ProfileRule::Allow => "allow", ProfileRule::Block => "block" }
    }
}

#[derive(Clone, Default)]
struct Overrides {
    global: HashMap<String, u8>,
    profiles: HashMap<String, HashMap<String, ProfileRule>>,
    titles: HashMap<String, String>, // optional friendly names for the Admin page
}

impl Overrides {
    fn from_json(v: &Value) -> Overrides {
        let mut out = Overrides::default();
        let Some(obj) = v.as_object() else { return out };
        for (k, val) in obj {
            if k == "_profiles" {
                for (pid, rules) in val.as_object().into_iter().flatten() {
                    if !valid_profile_id(pid) { continue }
                    let mut map = HashMap::new();
                    for (tk, rv) in rules.as_object().into_iter().flatten() {
                        if valid_key(tk) {
                            if let Some(r) = rv.as_str().and_then(ProfileRule::parse) {
                                map.insert(tk.clone(), r);
                            }
                        }
                    }
                    if !map.is_empty() { out.profiles.insert(pid.clone(), map); }
                }
            } else if k == "_titles" {
                for (tk, tv) in val.as_object().into_iter().flatten() {
                    if valid_key(tk) {
                        if let Some(t) = tv.as_str().filter(|s| !s.is_empty()) {
                            out.titles.insert(tk.clone(), t.to_string());
                        }
                    }
                }
            } else if valid_key(k) {
                if let Some(rk) = val.as_str().and_then(rank) {
                    out.global.insert(k.clone(), rk);
                }
            }
        }
        out
    }

    fn to_json(&self) -> Value {
        let mut root = Map::new();
        let sorted_g: BTreeMap<&String, &str> = self.global.iter().map(|(k, r)| (k, TIERS[*r as usize])).collect();
        for (k, t) in sorted_g { root.insert(k.clone(), json!(t)); }
        if !self.profiles.is_empty() {
            let mut pmap = Map::new();
            let sorted_p: BTreeMap<&String, &HashMap<String, ProfileRule>> = self.profiles.iter().collect();
            for (pid, rules) in sorted_p {
                if rules.is_empty() { continue }
                let sorted_r: BTreeMap<&String, &str> = rules.iter().map(|(k, r)| (k, r.as_str())).collect();
                pmap.insert(pid.clone(), json!(sorted_r));
            }
            if !pmap.is_empty() { root.insert("_profiles".into(), Value::Object(pmap)); }
        }
        if !self.titles.is_empty() {
            let sorted_t: BTreeMap<&String, &String> = self.titles.iter().collect();
            root.insert("_titles".into(), json!(sorted_t));
        }
        Value::Object(root)
    }

    fn save(&self) -> Result<(), String> {
        let tmp = format!("{FILE}.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.to_json()).unwrap()).map_err(|e| format!("cannot save {FILE}: {e}"))?;
        std::fs::rename(&tmp, FILE).map_err(|e| format!("cannot save {FILE}: {e}"))
    }
}

pub struct Ages {
    overrides: Mutex<Overrides>,
    seen: Mutex<HashMap<String, MetaInfo>>,
    grants: Mutex<HashMap<(String, String), Instant>>, // (profile_id, canon_key) -> granted_at
}

impl Ages {
    pub fn load() -> Ages {
        let v: Value = std::fs::read_to_string(FILE).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let c: Value = std::fs::read_to_string(CACHE_FILE).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        Ages {
            overrides: Mutex::new(Overrides::from_json(&v)),
            seen: Mutex::new(Self::cache_from_json(&c)),
            grants: Mutex::new(HashMap::new()),
        }
    }

    fn cache_from_json(v: &Value) -> HashMap<String, MetaInfo> {
        v.as_object().into_iter().flatten()
            .filter_map(|(k, e)| Some((k.clone(), MetaInfo::from_json(e)?)))
            .collect()
    }

    fn save_cache(&self) {
        let s = self.seen.lock().unwrap();
        let sorted: BTreeMap<&String, Value> = s.iter().map(|(k, m)| (k, m.to_json())).collect();
        let _ = std::fs::write(CACHE_FILE, serde_json::to_string(&json!(sorted)).unwrap_or_default());
    }

    pub fn clear_cache(&self) {
        self.seen.lock().unwrap().clear();
        let _ = std::fs::remove_file(CACHE_FILE);
    }

    pub fn cache_len(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// The global override for `"movie:<id>"` / `"tv:<id>"`, if any.
    pub fn get(&self, key: &str) -> Option<&'static str> {
        self.overrides.lock().unwrap().global.get(key).map(|r| TIERS[*r as usize])
    }

    /// Sets (or with None clears) a global title tier override and saves the file.
    pub fn set(&self, key: &str, tier: Option<&str>) -> Result<(), String> {
        self.set_with_title(key, tier, None)
    }

    pub fn set_with_title(&self, key: &str, tier: Option<&str>, title: Option<&str>) -> Result<(), String> {
        if !valid_key(key) { return Err("key must be movie:<id> or tv:<id>".into()) }
        let mut o = self.overrides.lock().unwrap().clone();
        match tier.filter(|t| !t.trim().is_empty()) {
            Some(t) => { o.global.insert(key.into(), rank(t).ok_or("tier must be kids, teen or adult")?); }
            None => { o.global.remove(key); }
        }
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            o.titles.insert(key.into(), t.to_string());
        }
        o.save()?;
        *self.overrides.lock().unwrap() = o;
        Ok(())
    }

    /// Sets (or clears with None) a per-profile `"allow"` / `"block"` override.
    pub fn set_profile_rule(&self, profile_id: &str, key: &str, rule: Option<&str>, title: Option<&str>) -> Result<(), String> {
        if !valid_profile_id(profile_id) { return Err("invalid profile id".into()) }
        if !valid_key(key) { return Err("key must be movie:<id> or tv:<id>".into()) }
        let mut o = self.overrides.lock().unwrap().clone();
        match rule.filter(|r| !r.trim().is_empty()) {
            Some(r) => {
                let parsed = ProfileRule::parse(r).ok_or("rule must be allow or block")?;
                o.profiles.entry(profile_id.into()).or_default().insert(key.into(), parsed);
            }
            None => {
                if let Some(m) = o.profiles.get_mut(profile_id) {
                    m.remove(key);
                    if m.is_empty() { o.profiles.remove(profile_id); }
                }
            }
        }
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            o.titles.insert(key.into(), t.to_string());
        }
        o.save()?;
        *self.overrides.lock().unwrap() = o;
        Ok(())
    }

    /// Grants a 4-hour in-memory Dad's-PIN unlock for `(profile_id, title)`.
    pub fn grant(&self, profile_id: &str, typ: &str, id: &str) {
        let mut g = self.grants.lock().unwrap();
        g.retain(|_, at| at.elapsed() < GRANT_TTL);
        g.insert((profile_id.to_string(), canon_key(typ, id)), Instant::now());
    }

    fn has_grant(&self, profile_id: &str, key: &str) -> bool {
        let g = self.grants.lock().unwrap();
        g.get(&(profile_id.to_string(), key.to_string())).is_some_and(|at| at.elapsed() < GRANT_TTL)
    }

    /// All overrides + title labels for the Admin page.
    pub fn overrides_json(&self) -> Value {
        let o = self.overrides.lock().unwrap();
        let cache = self.seen.lock().unwrap();
        let mut titles = o.titles.clone();
        for (k, info) in cache.iter() {
            if !titles.contains_key(k) {
                if let Some(t) = &info.title {
                    titles.insert(k.clone(), t.clone());
                }
            }
        }
        let global: BTreeMap<&String, &str> = o.global.iter().map(|(k, r)| (k, TIERS[*r as usize])).collect();
        let mut profiles: BTreeMap<&String, BTreeMap<&String, &str>> = BTreeMap::new();
        for (pid, rules) in &o.profiles {
            let map: BTreeMap<&String, &str> = rules.iter().map(|(k, r)| (k, r.as_str())).collect();
            if !map.is_empty() { profiles.insert(pid, map); }
        }
        json!({ "global": global, "profiles": profiles, "titles": titles })
    }

    /// Fetch (or read from cache) TMDB + optional MDBList classification metadata for a title.
    pub fn info(&self, st: &core::Shared, typ: &str, id: &str) -> Option<MetaInfo> {
        let mdb_key = core::mdblist_key(st);
        let has_mdb = !mdb_key.is_empty();
        let (_, region) = core::tmdb_conf(st);
        self.info_with_region(
            typ,
            id,
            &region,
            |p| {
                let (key, _) = core::tmdb_conf(st);
                if key.is_empty() { return Err("no TMDB key".into()) }
                core::tmdb_get(&key, p)
            },
            |imdb| mdblist_lookup(&mdb_key, imdb),
            has_mdb,
        )
    }

    fn info_with(
        &self,
        typ: &str,
        id: &str,
        fetch: impl Fn(&str) -> Result<Value, String>,
        mdb: impl Fn(&str) -> Option<(Option<u8>, Option<String>)>,
        has_mdb: bool,
    ) -> Option<MetaInfo> {
        self.info_with_region(typ, id, "NZ", fetch, mdb, has_mdb)
    }

    fn info_with_region(
        &self,
        typ: &str,
        id: &str,
        region: &str,
        fetch: impl Fn(&str) -> Result<Value, String>,
        mdb: impl Fn(&str) -> Option<(Option<u8>, Option<String>)>,
        has_mdb: bool,
    ) -> Option<MetaInfo> {
        let res = if typ == "movie" { "movie" } else { "tv" };
        let imdb = id.split(':').next().unwrap_or("");
        let key = format!("{res}:{imdb}");
        if let Some(hit) = self.seen.lock().unwrap().get(&key).cloned() {
            if !has_mdb || hit.has_mdblist {
                return Some(hit);
            }
        }
        let fresh = lookup(res, imdb, region, fetch, mdb, has_mdb)?;
        let mut s = self.seen.lock().unwrap();
        let is_new = !s.contains_key(&key);
        if s.len() >= 20_000 { s.clear() }
        s.insert(key, fresh.clone());
        let flush = is_new && s.len() % 25 == 0;
        drop(s);
        if flush { self.save_cache() }
        Some(fresh)
    }

    /// Full parental-control verdict for `(profile_id, profile_tier, typ, id)`.
    pub fn verdict(&self, st: &core::Shared, profile_id: &str, profile_tier: u8, typ: &str, id: &str) -> Verdict {
        let mdb_key = core::mdblist_key(st);
        let has_mdb = !mdb_key.is_empty();
        let (_, region) = core::tmdb_conf(st);
        self.verdict_with_region(
            profile_id,
            profile_tier,
            typ,
            id,
            &region,
            |p| {
                let (key, _) = core::tmdb_conf(st);
                if key.is_empty() { return Err("no TMDB key".into()) }
                core::tmdb_get(&key, p)
            },
            |imdb| mdblist_lookup(&mdb_key, imdb),
            has_mdb,
        )
    }

    fn verdict_with(
        &self,
        profile_id: &str,
        profile_tier: u8,
        typ: &str,
        id: &str,
        fetch: impl Fn(&str) -> Result<Value, String>,
        mdb: impl Fn(&str) -> Option<(Option<u8>, Option<String>)>,
        has_mdb: bool,
    ) -> Verdict {
        self.verdict_with_region(profile_id, profile_tier, typ, id, "NZ", fetch, mdb, has_mdb)
    }

    fn verdict_with_region(
        &self,
        profile_id: &str,
        profile_tier: u8,
        typ: &str,
        id: &str,
        region: &str,
        fetch: impl Fn(&str) -> Result<Value, String>,
        mdb: impl Fn(&str) -> Option<(Option<u8>, Option<String>)>,
        has_mdb: bool,
    ) -> Verdict {
        let res = if typ == "movie" { "movie" } else { "tv" };
        let imdb = id.split(':').next().unwrap_or("");
        let key = format!("{res}:{imdb}");

        if profile_tier >= ADULT {
            return Verdict::open(String::new(), "adult", None);
        }
        if self.has_grant(profile_id, &key) {
            return Verdict::open(String::new(), "pin-grant", None);
        }

        // Fast check by IMDb key before touching TMDB
        {
            let ov = self.overrides.lock().unwrap();
            if let Some(rule) = ov.profiles.get(profile_id).and_then(|m| m.get(&key)).copied() {
                return match rule {
                    ProfileRule::Allow => Verdict::open("Allowed".into(), "profile-allow", None),
                    ProfileRule::Block => Verdict { allowed: false, hide_in_search: false, reason: "Blocked for this profile".into(), cert: "Blocked".into(), source: "profile-block", horror: false, adult: false, csm_age: None },
                };
            }
            if let Some(rk) = ov.global.get(&key).copied() {
                let allowed = rk <= profile_tier;
                let label = TIERS[rk as usize];
                return Verdict {
                    allowed,
                    hide_in_search: false,
                    reason: if allowed { String::new() } else { format!("Set to {} only", label) },
                    cert: label.to_uppercase(),
                    source: "override",
                    horror: false,
                    adult: false,
                    csm_age: None,
                };
            }
        }

        // Non-IMDb ids (Live TV channels, etc.) pass unless explicitly overridden
        if !core::valid_tmdb_id(if res == "movie" { "movie" } else { "series" }, imdb) {
            return Verdict::open(String::new(), "non-imdb", None);
        }

        let info = self.info_with_region(typ, id, region, fetch, mdb, has_mdb);

        // Check TMDB-id-keyed overrides too
        if let Some(tid) = info.as_ref().and_then(|i| i.tid) {
            let tkey = format!("{res}:{tid}");
            let ov = self.overrides.lock().unwrap();
            if let Some(rule) = ov.profiles.get(profile_id).and_then(|m| m.get(&tkey)).copied() {
                return match rule {
                    ProfileRule::Allow => Verdict::open("Allowed".into(), "profile-allow", info.as_ref()),
                    ProfileRule::Block => Verdict { allowed: false, hide_in_search: false, reason: "Blocked for this profile".into(), cert: "Blocked".into(), source: "profile-block", horror: info.as_ref().is_some_and(|i| i.horror), adult: info.as_ref().is_some_and(|i| i.adult), csm_age: info.as_ref().and_then(|i| i.csm_age) },
                };
            }
            if let Some(rk) = ov.global.get(&tkey).copied() {
                let allowed = rk <= profile_tier;
                let label = TIERS[rk as usize];
                return Verdict {
                    allowed,
                    hide_in_search: false,
                    reason: if allowed { String::new() } else { format!("Set to {} only", label) },
                    cert: label.to_uppercase(),
                    source: "override",
                    horror: info.as_ref().is_some_and(|i| i.horror),
                    adult: info.as_ref().is_some_and(|i| i.adult),
                    csm_age: info.as_ref().and_then(|i| i.csm_age),
                };
            }
        }

        let Some(info) = info else {
            // Transient TMDB failure / no TMDB key: fail closed for kids, looser for teens
            return if profile_tier <= KIDS {
                Verdict { allowed: false, hide_in_search: false, reason: "Unrated (blocked for Kids)".into(), cert: "Unrated".into(), source: "unrated", horror: false, adult: false, csm_age: None }
            } else {
                Verdict::open("Unrated".into(), "unrated", None)
            };
        };

        let cert = info.display_cert();
        let src = if info.csm_age.is_some() { "mdblist" } else if info.rank.is_some() { "tmdb" } else { "unrated" };

        // Explicit adult / NC-17 / X is ALWAYS hard-hidden in Search and Browse for non-adult profiles
        if info.adult {
            return Verdict { allowed: false, hide_in_search: true, reason: "Adult content".into(), cert: if info.cert.is_some() { cert } else { "18+".into() }, source: src, horror: info.horror, adult: true, csm_age: info.csm_age };
        }

        // Kids: Horror blocked even if PG/unrated
        if profile_tier <= KIDS && info.horror {
            return Verdict { allowed: false, hide_in_search: false, reason: "Horror (blocked for Kids)".into(), cert, source: src, horror: true, adult: false, csm_age: info.csm_age };
        }

        match info.effective_rank() {
            Some(rk) => {
                let allowed = rk <= profile_tier;
                Verdict {
                    allowed,
                    hide_in_search: false,
                    reason: if allowed { String::new() } else { format!("Rated {cert}") },
                    cert,
                    source: src,
                    horror: info.horror,
                    adult: false,
                    csm_age: info.csm_age,
                }
            }
            None => {
                // Unrated: strict for Kids, looser for Teens
                if profile_tier <= KIDS {
                    Verdict { allowed: false, hide_in_search: false, reason: "Unrated (blocked for Kids)".into(), cert: "Unrated".into(), source: "unrated", horror: info.horror, adult: false, csm_age: info.csm_age }
                } else {
                    Verdict::open("Unrated".into(), "unrated", Some(&info))
                }
            }
        }
    }

    /// Browse filtering (Home, Catalogs, Rails, Trending, Similar): removes any item the profile cannot watch.
    pub fn keep(&self, st: &core::Shared, profile_id: &str, max: u8, items: Vec<Value>) -> Vec<Value> {
        if max >= ADULT { return items }
        core::par(items, |m| {
            let typ = m["type"].as_str().unwrap_or("");
            let id = m["id"].as_str().unwrap_or("");
            self.verdict(st, profile_id, max, typ, id).allowed.then_some(m)
        }).into_iter().flatten().collect()
    }

    /// Search filtering: hard-hides ONLY explicit Adult/NC-17 titles, and marks above-tier items with `_locked`, `_ageReason`, `_ageCert`.
    pub fn filter_search(&self, st: &core::Shared, profile_id: &str, max: u8, items: Vec<Value>) -> Vec<Value> {
        if max >= ADULT { return items }
        core::par(items, |mut m| {
            let typ = m["type"].as_str().unwrap_or("");
            let id = m["id"].as_str().unwrap_or("");
            let v = self.verdict(st, profile_id, max, typ, id);
            if v.hide_in_search { return None }
            if !v.allowed {
                m["_locked"] = json!(true);
                m["_ageReason"] = json!(v.reason);
                m["_ageCert"] = json!(v.cert);
            }
            Some(m)
        }).into_iter().flatten().collect()
    }

    /// Batch classification for TV & Windows local catalogs/search.
    pub fn classify_batch(&self, st: &core::Shared, profile_id: &str, max: u8, search_mode: bool, items: Vec<(String, String)>) -> Value {
        let mut results = Map::new();
        if max >= ADULT {
            for (typ, id) in items {
                let k = canon_key(&typ, &id);
                results.insert(k, json!({ "allowed": true, "hide": false, "cert": "", "reason": "" }));
            }
            return json!({ "tier": TIERS[ADULT as usize], "results": results });
        }
        let checked = core::par(items, |(typ, id)| {
            let k = canon_key(&typ, &id);
            let v = self.verdict(st, profile_id, max, &typ, &id);
            let hide = if search_mode { v.hide_in_search } else { !v.allowed };
            (k, v.to_json(hide))
        });
        for (k, val) in checked { results.insert(k, val); }
        json!({ "tier": TIERS[(max as usize).min(TIERS.len() - 1)], "results": results })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(p: &str) -> Result<Value, String> {
        Ok(match p {
            // PG-13 US movie (no NZ cert)
            "find/tt0000001?external_source=imdb_id" => json!({ "movie_results": [{ "id": 11, "title": "Teen Action", "adult": false, "genre_ids": [28] }] }),
            "movie/11/release_dates?language=en-US" => json!({ "results": [
                { "iso_3166_1": "GB", "release_dates": [{ "certification": "18" }] },
                { "iso_3166_1": "US", "release_dates": [{ "certification": "PG" }, { "certification": "" }, { "certification": "PG-13" }] }
            ] }),
            // Kids TV show
            "find/tt0000002?external_source=imdb_id" => json!({ "tv_results": [{ "id": 22, "name": "Cartoon", "adult": false, "genre_ids": [16] }] }),
            "tv/22/content_ratings?language=en-US" => json!({ "results": [{ "iso_3166_1": "US", "rating": "TV-Y7" }] }),
            // Unrated movie
            "find/tt0000003?external_source=imdb_id" => json!({ "movie_results": [{ "id": 33, "title": "Indie Unrated", "adult": false, "genre_ids": [18] }] }),
            "movie/33/release_dates?language=en-US" => json!({ "results": [{ "iso_3166_1": "US", "release_dates": [{ "certification": "NR" }] }] }),
            // 80s PG Horror movie (blocked for kids!)
            "find/tt0000005?external_source=imdb_id" => json!({ "movie_results": [{ "id": 55, "title": "Poltergeist", "adult": false, "genre_ids": [27, 53] }] }),
            "movie/55/release_dates?language=en-US" => json!({ "results": [{ "iso_3166_1": "US", "release_dates": [{ "certification": "PG" }] }] }),
            // R-rated movie (blocked for teen & kids, searchable with Parent PIN)
            "find/tt0000006?external_source=imdb_id" => json!({ "movie_results": [{ "id": 66, "title": "Deadpool", "adult": false, "genre_ids": [28, 35] }] }),
            "movie/66/release_dates?language=en-US" => json!({ "results": [{ "iso_3166_1": "NZ", "release_dates": [{ "certification": "R16" }] }, { "iso_3166_1": "US", "release_dates": [{ "certification": "R" }] }] }),
            // Explicit Adult / NC-17 movie (hard-hidden even in Search!)
            "find/tt0000007?external_source=imdb_id" => json!({ "movie_results": [{ "id": 77, "title": "Explicit", "adult": true, "genre_ids": [] }] }),
            "movie/77/release_dates?language=en-US" => json!({ "results": [{ "iso_3166_1": "US", "release_dates": [{ "certification": "NC-17" }] }] }),
            // NZ M movie -> teen
            "find/tt0000008?external_source=imdb_id" => json!({ "movie_results": [{ "id": 88, "title": "NZ M Film", "adult": false, "genre_ids": [12] }] }),
            "movie/88/release_dates?language=en-US" => json!({ "results": [{ "iso_3166_1": "NZ", "release_dates": [{ "certification": "M" }] }] }),
            _ => return Err("down".into()),
        })
    }

    fn no_mdb(_: &str) -> Option<(Option<u8>, Option<String>)> { None }

    #[test]
    fn three_tiers_nz_fallback_horror_unrated_and_overrides() {
        let a = Ages {
            overrides: Mutex::new(Overrides::from_json(&json!({
                "tv:22": "teen",
                "movie:tt0000009": "kids",
                "movie:tt0000010": "preteen",
                "bad": "kids",
                "_profiles": {
                    "kid1": { "movie:tt0000005": "allow" },
                    "teen1": { "movie:tt0000001": "block" }
                }
            }))),
            seen: Mutex::default(),
            grants: Mutex::default(),
        };

        assert_eq!(rank("preteen"), Some(TEEN), "legacy preteen maps to teen");
        // PG-13: blocked for kids, allowed for teen, blocked for teen1 via per-profile block
        assert!(!a.verdict_with("kid1", KIDS, "movie", "tt0000001", fake, no_mdb, false).allowed);
        assert!(a.verdict_with("teen2", TEEN, "movie", "tt0000001", fake, no_mdb, false).allowed);
        assert!(!a.verdict_with("teen1", TEEN, "movie", "tt0000001", fake, no_mdb, false).allowed);

        // PG Horror: blocked for generic kids profile, allowed for kid1 via per-profile allow!
        let v_horror = a.verdict_with("kid2", KIDS, "movie", "tt0000005", fake, no_mdb, false);
        assert!(!v_horror.allowed && v_horror.horror && !v_horror.hide_in_search);
        assert!(a.verdict_with("kid1", KIDS, "movie", "tt0000005", fake, no_mdb, false).allowed);

        // Unrated: blocked for kids, allowed for teen
        assert!(!a.verdict_with("kid1", KIDS, "movie", "tt0000003", fake, no_mdb, false).allowed);
        assert!(a.verdict_with("teen1", TEEN, "movie", "tt0000003", fake, no_mdb, false).allowed);

        // NZ R16 / US R: blocked for teen & kids, searchable (not hidden in search)
        let v_r = a.verdict_with("teen1", TEEN, "movie", "tt0000006", fake, no_mdb, false);
        assert!(!v_r.allowed && !v_r.hide_in_search && v_r.cert.contains("R16"));

        // Explicit adult / NC-17: hard-hidden in Search for kids & teen, open for adult
        let v_x = a.verdict_with("teen1", TEEN, "movie", "tt0000007", fake, no_mdb, false);
        assert!(!v_x.allowed && v_x.hide_in_search);
        assert!(a.verdict_with("main", ADULT, "movie", "tt0000007", fake, no_mdb, false).allowed);

        // NZ M -> teen
        assert!(!a.verdict_with("kid1", KIDS, "movie", "tt0000008", fake, no_mdb, false).allowed);
        assert!(a.verdict_with("teen2", TEEN, "movie", "tt0000008", fake, no_mdb, false).allowed);

        // One-time Parent PIN grant unlocks a show (including episodes) for that profile only
        a.grant("kid1", "series", "tt0000006:1:1");
        assert!(a.verdict_with("kid1", KIDS, "series", "tt0000006:1:2", fake, no_mdb, false).allowed);
        assert!(!a.verdict_with("kid2", KIDS, "series", "tt0000006:1:2", fake, no_mdb, false).allowed);

        // Live TV (non-IMDb) passes
        assert!(a.verdict_with("kid1", KIDS, "channel", "livetv:cnn", fake, no_mdb, false).allowed);
    }

    #[test]
    fn mdblist_common_sense_age_enriches_and_tightens() {
        let a = Ages { overrides: Mutex::default(), seen: Mutex::default(), grants: Mutex::default() };
        let mdb = |id: &str| match id {
            "tt0000003" => Some((Some(9), None)),  // unrated on TMDB, CSM says 9+ -> kids!
            "tt0000002" => Some((Some(16), None)), // TV-Y7 on TMDB, CSM says 16+ -> adult!
            _ => None,
        };
        assert!(a.verdict_with("kid1", KIDS, "movie", "tt0000003", fake, mdb, true).allowed);
        assert!(!a.verdict_with("teen1", TEEN, "series", "tt0000002", fake, mdb, true).allowed);
    }

    #[test]
    fn v2_cache_round_trips_and_drops_v1_entries() {
        let m = MetaInfo { tid: Some(11), title: Some("Film".into()), cert: Some("PG-13".into()), rank: Some(TEEN), adult: false, horror: true, csm_age: Some(13), has_mdblist: true, v: CACHE_VER };
        let seen = Ages::cache_from_json(&json!({
            "movie:tt0000001": m.to_json(),
            "movie:tt0000002": { "tid": 22, "rank": 0 } // legacy v1 entry dropped to refresh
        }));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen["movie:tt0000001"], m);
    }
}
