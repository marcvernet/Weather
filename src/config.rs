//! JSON file backed user configuration (unit preference + saved locations).

use crate::api::Location;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_unit")]
    pub unit: String,
    #[serde(default)]
    pub locations: Vec<Location>,
    #[serde(default)]
    pub geo_declined: bool,
    /// Id of the page that was on screen when the app last closed, so the
    /// next start opens where you left off instead of always at the first.
    #[serde(default)]
    pub last_location: Option<String>,
    /// Whether the app may speak up about incoming rain while its window
    /// is out of the way. A window, not a daemon: it can only say it
    /// while it runs. Default: yes.
    #[serde(default = "yes")]
    pub notify_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            unit: default_unit(),
            locations: Vec::new(),
            geo_declined: false,
            last_location: None,
            notify_enabled: true,
        }
    }
}

fn default_unit() -> String {
    "celsius".into()
}

fn yes() -> bool {
    true
}

impl Config {
    fn path() -> PathBuf {
        glib::user_config_dir().join("com.github.marcvernet.Weather").join("config.json")
    }

    pub fn load() -> Config {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config written by an older version must still load, gaining a
    /// `last_location` of None rather than failing.
    #[test]
    fn old_configs_gain_an_empty_last_location() {
        let cfg: Config = serde_json::from_str(
            r#"{"unit":"celsius","locations":[],"geo_declined":false}"#,
        )
        .expect("old config should deserialize");
        assert_eq!(cfg.last_location, None);
    }

    #[test]
    fn last_location_round_trips() {
        let mut cfg = Config::default();
        cfg.last_location = Some("51.6208,-3.9432".into());
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.last_location.as_deref(), Some("51.6208,-3.9432"));
    }
}
