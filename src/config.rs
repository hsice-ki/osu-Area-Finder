//! Where the background service keeps its files, and its settings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The service's home folder. `OSU_AREA_HOME` overrides the default:
/// `%LOCALAPPDATA%\osu-area` on Windows, `~/.local/share/osu-area` elsewhere.
pub fn home_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = var("OSU_AREA_HOME") {
        return p;
    }
    if cfg!(windows) {
        if let Some(p) = var("LOCALAPPDATA") {
            return p.join("osu-area");
        }
    }
    if let Some(p) = var("XDG_DATA_HOME") {
        return p.join("osu-area");
    }
    match var("HOME") {
        Some(h) => h.join(".local").join("share").join("osu-area"),
        None => PathBuf::from("osu-area-data"),
    }
}

fn default_jump() -> f64 {
    2.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    /// osu! install folder. Filled in automatically the first time osu! is seen running.
    #[serde(default)]
    pub osu_dir: Option<PathBuf>,
    /// Overrides the Songs folder found from the osu! install.
    #[serde(default)]
    pub songs_dir: Option<PathBuf>,
    /// Extra folders to watch for `.osr` files.
    #[serde(default)]
    pub replay_dirs: Vec<PathBuf>,
    /// Tablet area in mm, used only when the tablet driver cannot be read.
    #[serde(default)]
    pub area_w_mm: Option<f64>,
    #[serde(default)]
    pub area_h_mm: Option<f64>,
    /// Apply a recommended area to the tablet driver without asking.
    #[serde(default)]
    pub auto_apply: bool,
    #[serde(default = "default_jump")]
    pub jump_thresh: f64,
    /// Overrides the OpenTabletDriver settings file location.
    #[serde(default)]
    pub otd_settings: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            osu_dir: None,
            songs_dir: None,
            replay_dirs: Vec::new(),
            area_w_mm: None,
            area_h_mm: None,
            auto_apply: false,
            jump_thresh: default_jump(),
            otd_settings: None,
        }
    }
}

impl Config {
    pub fn path(home: &Path) -> PathBuf {
        home.join("config.json")
    }

    pub fn load(home: &Path) -> Result<Config> {
        let path = Self::path(home);
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        std::fs::create_dir_all(home)?;
        let path = Self::path(home);
        std::fs::write(&path, serde_json::to_string_pretty(self)?).with_context(|| format!("writing {}", path.display()))
    }

    pub fn area(&self) -> Option<(f64, f64)> {
        match (self.area_w_mm, self.area_h_mm) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some((w, h)),
            _ => None,
        }
    }
}
