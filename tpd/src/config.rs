//! The first of `$TPD_CONFIG`, `$XDG_CONFIG_HOME/tpd/config.toml`, `~/.config/tpd/config.toml`
//! and `/etc/tpd/config.toml` that exists. Every field is optional.
//!
//! ```toml
//! autostart = ["tpd-linux exec start-hyprland --no-nixgl"]
//! greeter = "/usr/local/bin/tpd-greeter"
//!
//! [keyboard]
//! layout = "us"
//! variant = ""
//! options = "caps:escape"
//! ```

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Shell commands started in every new session (the desktop).
    pub autostart: Vec<String>,
    /// The login screen: a greetd greeter, run as `nobody` while nobody is logged in.
    pub greeter: String,
    pub keyboard: Keyboard,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keyboard {
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            autostart: Vec::new(),
            greeter: "/usr/local/bin/tpd-greeter".into(),
            keyboard: Keyboard::default(),
        }
    }
}

impl Config {
    /// Candidate files in priority order: the user's, then the system-wide one (tpd started
    /// before any login has no HOME).
    fn candidates() -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = std::env::var_os("TPD_CONFIG").map(PathBuf::from).into_iter().collect();
        let user = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        paths.extend(user.map(|base| base.join("tpd/config.toml")));
        paths.push(PathBuf::from("/etc/tpd/config.toml"));
        paths
    }

    /// The first config file that exists, else the defaults. A malformed file is an error.
    pub fn load() -> Result<(Self, Option<PathBuf>)> {
        let Some(path) = Self::candidates().into_iter().find(|path| path.exists()) else {
            return Ok((Self::default(), None));
        };
        let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let config = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        Ok((config, Some(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn partial_file_keeps_defaults() {
        let config: Config = toml::from_str("autostart = [\"desktop\"]\n[keyboard]\nlayout = \"de\"").unwrap();
        assert_eq!(config.autostart, ["desktop"]);
        assert_eq!(config.greeter, "/usr/local/bin/tpd-greeter");
        assert_eq!(config.keyboard.layout, "de");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("autostrat = [\"desktop\"]").is_err());
    }
}
