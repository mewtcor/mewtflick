// Native P2P BitTorrent-to-HTTP streaming engine powered by librqbit (no Node.js server required).
// Starts lazily on first P2P playback, serves seekable HTTP Range streams on 127.0.0.1, and deletes temp files on stop.
use librqbit::api::{Api, TorrentIdOrHash};
use librqbit::http_api::{HttpApi, HttpApiOptions};
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
];

const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "avi", "mov", "webm", "m4v", "ts", "wmv", "mpg", "mpeg"];

struct Engine {
    rt: tokio::runtime::Runtime,
    session: Arc<Session>,
    port: u16,
    active: Mutex<Option<usize>>,
}

static ENGINE: Mutex<Option<Arc<Engine>>> = Mutex::new(None);

fn get_or_start() -> Result<Arc<Engine>, String> {
    let mut guard = ENGINE.lock().unwrap();
    if let Some(eng) = guard.as_ref() {
        return Ok(eng.clone());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("mewtflick-p2p")
        .build()
        .map_err(|e| format!("Could not start P2P runtime: {e}"))?;

    let cache_dir = std::env::temp_dir().join("mewtflick-p2p");
    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::create_dir_all(&cache_dir);

    let (session, port) = rt.block_on(async {
        let session = Session::new_with_opts(
            cache_dir,
            SessionOptions {
                persistence: None,
                fastresume: false,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| format!("Could not start P2P session: {e}"))?;

        let listener = librqbit_dualstack_sockets::TcpListener::bind_tcp(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Default::default(),
        )
        .map_err(|e| format!("Could not bind local P2P HTTP port: {e}"))?;
        let port = listener.bind_addr().port();

        let api = Api::new(session.clone(), None, None);
        let http = HttpApi::new(
            api,
            Some(HttpApiOptions {
                read_only: true,
                ..Default::default()
            }),
        );
        tokio::spawn(async move {
            let _ = http.make_http_api_and_run(listener, None).await;
        });
        Ok::<_, String>((session, port))
    })?;

    let eng = Arc::new(Engine { rt, session, port, active: Mutex::new(None) });
    *guard = Some(eng.clone());
    Ok(eng)
}

fn clean_info_hash(raw: &str) -> Result<String, String> {
    let h = raw.trim();
    let valid_hex = h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit());
    let valid_b32 = h.len() == 32 && h.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid_hex || valid_b32 {
        Ok(h.to_ascii_lowercase())
    } else {
        Err("Invalid torrent infoHash".into())
    }
}

fn collect_trackers(sources: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for src in sources {
        if let Some(t) = src.strip_prefix("tracker:").map(str::trim) {
            if (t.starts_with("udp://") || t.starts_with("http://") || t.starts_with("https://"))
                && seen.insert(t.to_string())
            {
                out.push(t.to_string());
            }
        }
    }
    for &t in DEFAULT_TRACKERS {
        if seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }
    out
}

fn pick_video_file(files: &[(String, u64)], requested: Option<usize>) -> Option<usize> {
    if let Some(idx) = requested.filter(|&i| i < files.len()) {
        return Some(idx);
    }
    let is_video = |name: &str| {
        name.rsplit('.').next().is_some_and(|ext| {
            VIDEO_EXTS.iter().any(|&v| ext.eq_ignore_ascii_case(v))
        })
    };
    files
        .iter()
        .enumerate()
        .filter(|(_, (name, _))| is_video(name))
        .max_by_key(|(_, (_, len))| *len)
        .or_else(|| files.iter().enumerate().max_by_key(|(_, (_, len))| *len))
        .map(|(i, _)| i)
}

/// Starts streaming a torrent by `infoHash` and returns a seekable local `http://127.0.0.1:<port>/...` URL for libmpv.
pub fn stream_url(info_hash: &str, file_idx: Option<usize>, sources: &[String]) -> Result<String, String> {
    let hash = clean_info_hash(info_hash)?;
    let trackers = collect_trackers(sources);
    let magnet = format!("magnet:?xt=urn:btih:{hash}");
    let eng = get_or_start()?;

    // Clean up any previous active torrent so disk cache stays bounded.
    if let Some(prev) = eng.active.lock().unwrap().take() {
        let session = eng.session.clone();
        let _ = eng.rt.block_on(session.delete(TorrentIdOrHash::Id(prev), true));
    }

    let (id, chosen_idx) = eng.rt.block_on(async {
        let opts = AddTorrentOptions {
            overwrite: true,
            only_files: file_idx.map(|i| vec![i]),
            trackers: Some(trackers),
            ..Default::default()
        };
        let resp = tokio::time::timeout(
            Duration::from_secs(45),
            eng.session.add_torrent(AddTorrent::from_url(magnet), Some(opts)),
        )
        .await
        .map_err(|_| "Timed out waiting for P2P torrent metadata (no peers found)".to_string())?
        .map_err(|e| format!("Could not add torrent: {e}"))?;

        let (id, handle) = match resp {
            AddTorrentResponse::Added(id, h) | AddTorrentResponse::AlreadyManaged(id, h) => (id, h),
            AddTorrentResponse::ListOnly(_) => return Err("Torrent opened in list-only mode".into()),
        };

        let files: Vec<(String, u64)> = handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .map(|f| (f.relative_filename.to_string_lossy().into_owned(), f.len))
                    .collect()
            })
            .map_err(|e| format!("Torrent metadata unavailable: {e}"))?;

        let chosen = pick_video_file(&files, file_idx)
            .ok_or_else(|| "Torrent contains no playable files".to_string())?;

        if file_idx != Some(chosen) {
            let mut only = HashSet::new();
            only.insert(chosen);
            let _ = eng.session.update_only_files(&handle, &only).await;
        }
        Ok::<_, String>((id, chosen))
    })?;

    *eng.active.lock().unwrap() = Some(id);
    Ok(format!("http://127.0.0.1:{}/torrents/{id}/stream/{chosen_idx}", eng.port))
}

/// Stops the currently streaming torrent (if any) and deletes its temporary files.
pub fn stop_active() {
    let eng = ENGINE.lock().unwrap().clone();
    let Some(eng) = eng else { return };
    if let Some(id) = eng.active.lock().unwrap().take() {
        let session = eng.session.clone();
        let _ = eng.rt.block_on(session.delete(TorrentIdOrHash::Id(id), true));
    }
}

/// Non-blocking P2P status string for the player HUD (peer count & download speed), or None when not streaming P2P.
pub fn active_status() -> Option<String> {
    let eng = ENGINE.try_lock().ok()?.clone()?;
    let id = (*eng.active.try_lock().ok()?)?;
    let handle = eng.session.get(TorrentIdOrHash::Id(id))?;
    let st = handle.stats();
    if let Some(live) = st.live {
        let peers = live.snapshot.peer_stats.live;
        let mbps = live.download_speed.mbps;
        if mbps >= 0.05 {
            return Some(format!("P2P · {peers} peers · {mbps:.1} MB/s"));
        }
        return Some(format!("P2P · {peers} peers"));
    }
    Some("P2P · connecting…".into())
}

/// Non-blocking cleanup helper for UI close paths.
pub fn stop_active_async() {
    if ENGINE.lock().unwrap().is_none() {
        return;
    }
    std::thread::spawn(stop_active);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_hash_validation_accepts_hex_and_base32_only() {
        assert_eq!(
            clean_info_hash("CAB507494D02EBB1178B38F2E9D7BE299C86B862").unwrap(),
            "cab507494d02ebb1178b38f2e9d7be299c86b862"
        );
        assert!(clean_info_hash("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567").is_ok());
        assert!(clean_info_hash("short").is_err());
        assert!(clean_info_hash("cab507494d02ebb1178b38f2e9d7be299c86b86!").is_err());
    }

    #[test]
    fn collect_trackers_keeps_valid_sources_and_appends_defaults_without_dupes() {
        let sources = vec![
            "tracker:udp://custom.example:80/announce".into(),
            "tracker:udp://tracker.opentrackr.org:1337/announce".into(),
            "dht:abc123".into(),
            "tracker:javascript:bad".into(),
        ];
        let out = collect_trackers(&sources);
        assert_eq!(out[0], "udp://custom.example:80/announce");
        assert_eq!(
            out.iter().filter(|t| t.as_str() == "udp://tracker.opentrackr.org:1337/announce").count(),
            1
        );
        assert!(!out.iter().any(|t| t.contains("javascript") || t.contains("dht:")));
    }

    #[test]
    fn pick_video_file_prefers_requested_idx_then_largest_video() {
        let files = vec![
            ("README.txt".into(), 50_000_000),
            ("sample.mkv".into(), 5_000_000),
            ("Movie.1080p.mkv".into(), 1_400_000_000),
            ("poster.jpg".into(), 500_000),
        ];
        assert_eq!(pick_video_file(&files, Some(1)), Some(1));
        assert_eq!(pick_video_file(&files, None), Some(2));
        assert_eq!(pick_video_file(&files, Some(99)), Some(2));
    }
}
