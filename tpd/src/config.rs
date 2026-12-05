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
//!
//! # Serve the Linux VM's display (tpd-linux) instead of only Wayland clients.
//! [linux]
//! user = "emiel"
//! dir = "/Users/emiel/.tpd/linux"
//! dpi = 220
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
    /// Present: tpd runs the Linux VM and shows its display once a session runs.
    pub linux: Option<Linux>,
}

/// The Linux VM tpd runs next to the greeter and the session.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Linux {
    /// The Mac account that owns the VM image and runs the VM (not root: the VM is the
    /// least-privileged thing tpd starts).
    pub user: String,
    /// The image directory (`TPD_LINUX_DIR`): the user's own home is not known to a root daemon.
    pub dir: PathBuf,
    /// Pixel density of the panel as the guest's display announces it.
    #[serde(default = "default_dpi")]
    pub dpi: u32,
}

fn default_dpi() -> u32 {
    220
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
            linux: None,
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
    fn no_linux_section_means_no_vm() {
        assert!(toml::from_str::<Config>("autostart = []").unwrap().linux.is_none());
    }

    #[test]
    fn linux_section_names_the_vm_owner_and_image() {
        let config: Config = toml::from_str("[linux]\nuser = \"emiel\"\ndir = \"/Users/emiel/.tpd/linux\"").unwrap();
        let linux = config.linux.unwrap();
        assert_eq!(linux.user, "emiel");
        assert_eq!(linux.dir, std::path::Path::new("/Users/emiel/.tpd/linux"));
        assert_eq!(linux.dpi, 220);

        let config: Config = toml::from_str("[linux]\nuser = \"u\"\ndir = \"/d\"\ndpi = 192").unwrap();
        assert_eq!(config.linux.unwrap().dpi, 192);
    }

    #[test]
    fn linux_section_needs_user_and_dir() {
        assert!(toml::from_str::<Config>("[linux]\nuser = \"emiel\"").is_err());
        assert!(toml::from_str::<Config>("[linux]\ndir = \"/d\"").is_err());
        assert!(toml::from_str::<Config>("[linux]\nuser = \"u\"\ndir = \"/d\"\nshell = \"x\"").is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("autostrat = [\"desktop\"]").is_err());
    }
}
