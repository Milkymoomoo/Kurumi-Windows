use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub const VERSION: &str = "0.2.0";

/// Public NTP services that answered a version-4 client query from this
/// project on 2026-10-28: mode 4, matching origin timestamp, non-zero
/// reference timestamp, and non-zero receive timestamp.
pub const SERVERS: &[&str] = &[
    "pool.ntp.org",
    "time.cloudflare.com",
    "time.google.com",
    "time.windows.com",
    "time.apple.com",
    "time.nist.gov",
    "ntp.ubuntu.com",
];

pub const DEFAULT_SERVER: &str = "pool.ntp.org";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub server: String,
    pub tray: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.to_string(),
            tray: false,
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    exe_dir().join("kurumi.cfg")
}

pub fn load_from(path: &Path) -> Config {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return Config::default(),
    };
    let mut config = Config::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "server" => {
                if let Some(server) = normalize_server(value) {
                    config.server = server;
                }
            }
            "tray" => match value.trim() {
                "1" => config.tray = true,
                "0" => config.tray = false,
                _ => {}
            },
            _ => {}
        }
    }
    config
}

pub fn save_to(path: &Path, config: &Config) -> Result<(), String> {
    let server = normalize_server(&config.server).ok_or_else(|| "The time server name is not valid.".to_string())?;
    let body = format!("server={server}\ntray={}\n", if config.tray { "1" } else { "0" });
    let parent = path.parent().unwrap_or(Path::new("."));
    let tmp = parent.join("kurumi.cfg.tmp");
    fs::write(&tmp, body).map_err(|error| format!("Could not write settings: {error}"))?;
    if path.exists() {
        fs::remove_file(path).map_err(|error| format!("Could not replace settings: {error}"))?;
    }
    fs::rename(&tmp, path).map_err(|error| format!("Could not replace settings: {error}"))?;
    Ok(())
}

pub fn normalize_server(input: &str) -> Option<String> {
    let mut text = input.trim();
    if text.is_empty() || text.len() > 253 || text.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return None;
    }
    if text.starts_with('[') && text.ends_with(']') && text.len() >= 2 {
        text = &text[1..text.len() - 1];
    }
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    if text.contains(':') || text.contains('/') || text.contains('\\') {
        return None;
    }
    let bare = text.trim_end_matches('.');
    if bare.is_empty() || bare.len() > 253 {
        return None;
    }
    if bare.split('.').all(valid_label) {
        Some(bare.to_ascii_lowercase())
    } else {
        None
    }
}

fn valid_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        && bytes[0] != b'-'
        && *bytes.last().unwrap() != b'-'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_verified_servers_and_rejects_junk() {
        for server in SERVERS {
            assert_eq!(normalize_server(server).as_deref(), Some(*server));
        }
        assert_eq!(normalize_server("  TiMe.GoOgLe.CoM ").as_deref(), Some("time.google.com"));
        assert_eq!(normalize_server("162.159.200.123").as_deref(), Some("162.159.200.123"));
        assert_eq!(normalize_server("[2606:4700:f1::123]").as_deref(), Some("2606:4700:f1::123"));
        assert!(normalize_server("").is_none());
        assert!(normalize_server("pool ntp.org").is_none());
        assert!(normalize_server("-bad.com").is_none());
        assert!(normalize_server("a..b").is_none());
        assert!(normalize_server("https://pool.ntp.org").is_none());
        assert!(normalize_server("pool.ntp.org:123").is_none());
        assert!(normalize_server(&"a".repeat(254)).is_none());
    }

    #[test]
    fn config_roundtrip_and_defaults() {
        let dir = std::env::temp_dir().join(format!("kurumi-cfg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kurumi.cfg");
        assert_eq!(load_from(&path), Config::default());
        let config = Config { server: "time.cloudflare.com".to_string(), tray: true };
        save_to(&path, &config).unwrap();
        assert_eq!(load_from(&path), config);
        fs::write(&path, "server=not a host\ntray=maybe\nextra=1\n").unwrap();
        assert_eq!(load_from(&path), Config::default());
        let _ = fs::remove_dir_all(&dir);
    }
}
