// release builds are GUI-subsystem apps (no console window)
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod age_tier;
mod core;
mod pin;
mod player;
#[allow(dead_code)] // the desktop app only uses the language table
mod subs;
mod torrent;
mod ui;

/// Data directory for standalone desktop runs: stays in cwd if `--portable` is passed or `config.json` already exists there,
/// otherwise uses `%APPDATA%\MewtFlick` (or `$XDG_CONFIG_HOME/MewtFlick`).
fn resolve_data_dir(portable: bool, cwd_has_config: bool, appdata: Option<&str>, xdg: Option<&str>, home: Option<&str>) -> Option<std::path::PathBuf> {
    if portable || cwd_has_config { return None }
    if let Some(d) = appdata.filter(|s| !s.is_empty()) { return Some(std::path::PathBuf::from(d).join("MewtFlick")) }
    if let Some(d) = xdg.filter(|s| !s.is_empty()) { return Some(std::path::PathBuf::from(d).join("MewtFlick")) }
    home.filter(|s| !s.is_empty()).map(|h| std::path::PathBuf::from(h).join(".config").join("MewtFlick"))
}

fn main() {
    let portable = std::env::args().any(|a| a == "--portable");
    if let Some(dir) = resolve_data_dir(
        portable,
        std::path::Path::new("config.json").exists(),
        std::env::var("APPDATA").ok().as_deref(),
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    ) {
        if std::fs::create_dir_all(&dir).is_ok() { let _ = std::env::set_current_dir(&dir); }
    }
    let st = core::init();
    ui::run(st);
    torrent::stop_active();
}

#[cfg(test)]
mod main_tests {
    use super::*;
    #[test]
    fn data_dir_prefers_portable_or_existing_cwd() {
        assert_eq!(resolve_data_dir(true, false, Some("C:\\AppData"), None, None), None);
        assert_eq!(resolve_data_dir(false, true, Some("C:\\AppData"), None, None), None);
        assert_eq!(resolve_data_dir(false, false, Some("C:\\AppData"), None, None), Some(std::path::PathBuf::from("C:\\AppData").join("MewtFlick")));
        assert_eq!(resolve_data_dir(false, false, None, Some("/tmp/cfg"), None), Some(std::path::PathBuf::from("/tmp/cfg").join("MewtFlick")));
    }
}
