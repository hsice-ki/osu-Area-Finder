//! OpenTabletDriver: read the current tablet area and change it.
//!
//! The area is read from and written to OpenTabletDriver's `settings.json`.
//! After a write, the driver's console tool is asked to load the file so the
//! running driver picks it up.
//!
//! Two layouts of the file are understood:
//!   * profiles: `Profiles[0].AbsoluteModeSettings.Tablet.{Width,Height,X,Y,Rotation}`
//!   * flat:     top-level `TabletWidth`, `TabletHeight`, `TabletX`, `TabletY`

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabletArea {
    pub width: f64,
    pub height: f64,
    pub x: f64,
    pub y: f64,
}

pub fn is_daemon_process(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("opentabletdriver.daemon")
}

/// Default location of OpenTabletDriver's settings file.
pub fn default_settings_path() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library").join("Application Support")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))?
    };
    Some(dir.join("OpenTabletDriver").join("settings.json"))
}

fn num(v: Option<&Value>) -> Option<f64> {
    v?.as_f64()
}

fn profile_area(root: &Value) -> Option<&Value> {
    root.get("Profiles")?.as_array()?.iter().find_map(|p| {
        let t = p.get("AbsoluteModeSettings")?.get("Tablet")?;
        (t.get("Width").is_some() && t.get("Height").is_some()).then_some(t)
    })
}

fn parse_area(root: &Value) -> Option<TabletArea> {
    let (w, h, x, y) = match profile_area(root) {
        Some(t) => (num(t.get("Width")), num(t.get("Height")), num(t.get("X")), num(t.get("Y"))),
        None => (
            num(root.get("TabletWidth")),
            num(root.get("TabletHeight")),
            num(root.get("TabletX")),
            num(root.get("TabletY")),
        ),
    };
    let (width, height) = (w?, h?);
    (width > 0.0 && height > 0.0).then_some(TabletArea { width, height, x: x.unwrap_or(0.0), y: y.unwrap_or(0.0) })
}

/// The tablet area saved in the settings file. `Ok(None)` if the file does
/// not exist or holds no area in a layout this tool knows.
pub fn read_area(path: &Path) -> Result<Option<TabletArea>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("{} is not valid JSON", path.display()))?;
    Ok(parse_area(&root))
}

/// Set the area's width and height in the settings file, keeping its centre
/// and every other setting. The previous file is kept next to it as
/// `settings.json.osu-area.bak`.
pub fn write_area(path: &Path, width: f64, height: f64) -> Result<()> {
    if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
        bail!("area must be positive");
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("{} is not valid JSON", path.display()))?;

    let has_profile = profile_area(&root).is_some();
    if has_profile {
        let profiles = root.get_mut("Profiles").and_then(Value::as_array_mut).unwrap();
        let t = profiles
            .iter_mut()
            .find_map(|p| {
                let t = p.get_mut("AbsoluteModeSettings")?.get_mut("Tablet")?;
                (t.get("Width").is_some() && t.get("Height").is_some()).then_some(t)
            })
            .unwrap();
        t["Width"] = width.into();
        t["Height"] = height.into();
    } else if root.get("TabletWidth").is_some() && root.get("TabletHeight").is_some() {
        root["TabletWidth"] = width.into();
        root["TabletHeight"] = height.into();
    } else {
        bail!("{} has no tablet area in a layout this tool knows", path.display());
    }

    let mut bak = path.as_os_str().to_owned();
    bak.push(".osu-area.bak");
    std::fs::copy(path, PathBuf::from(bak)).context("backing up the tablet settings")?;
    std::fs::write(path, serde_json::to_string_pretty(&root)?).with_context(|| format!("writing {}", path.display()))
}

/// The console tool that ships next to the daemon.
pub fn console_path(daemon_exe: &Path) -> Option<PathBuf> {
    let dir = daemon_exe.parent()?;
    ["OpenTabletDriver.Console.exe", "OpenTabletDriver.Console"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// Ask the running driver to load the settings file.
pub fn reload(console: &Path, settings: &Path) -> Result<()> {
    let mut cmd = std::process::Command::new(console);
    cmd.arg("loadsettings").arg(settings);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().with_context(|| format!("running {}", console.display()))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("the tablet driver refused to load the settings: {}", msg.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("osu-area-otd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        std::fs::write(&p, body).unwrap();
        p
    }

    const PROFILES: &str = r#"{"Profiles":[{"Tablet":"Some Tablet","AbsoluteModeSettings":{
        "Display":{"Width":1920.0,"Height":1080.0,"X":960.0,"Y":540.0,"Rotation":0.0},
        "Tablet":{"Width":100.0,"Height":62.5,"X":76.0,"Y":47.5,"Rotation":0.0},
        "LockAspectRatio":true},"Filters":[{"Path":"x","Enable":true}]}],"LockUsableAreaDisplay":true}"#;

    #[test]
    fn reads_and_writes_profile_layout() {
        let p = tmp("profiles", PROFILES);
        let a = read_area(&p).unwrap().unwrap();
        assert_eq!(a, TabletArea { width: 100.0, height: 62.5, x: 76.0, y: 47.5 });

        write_area(&p, 80.0, 50.0).unwrap();
        let b = read_area(&p).unwrap().unwrap();
        assert_eq!(b, TabletArea { width: 80.0, height: 50.0, x: 76.0, y: 47.5 });

        // Everything else is untouched, and the old file is kept.
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["Profiles"][0]["AbsoluteModeSettings"]["Display"]["Width"], 1920.0);
        assert_eq!(v["Profiles"][0]["Filters"][0]["Path"], "x");
        assert_eq!(v["LockUsableAreaDisplay"], true);
        let bak = p.with_file_name("settings.json.osu-area.bak");
        assert_eq!(std::fs::read_to_string(bak).unwrap(), PROFILES);
    }

    #[test]
    fn reads_and_writes_flat_layout() {
        let p = tmp("flat", r#"{"TabletWidth":152,"TabletHeight":95,"TabletX":76,"TabletY":47.5,"Other":1}"#);
        assert_eq!(read_area(&p).unwrap().unwrap().width, 152.0);
        write_area(&p, 120.0, 75.0).unwrap();
        let a = read_area(&p).unwrap().unwrap();
        assert_eq!((a.width, a.height, a.x), (120.0, 75.0, 76.0));
    }

    #[test]
    fn unknown_or_missing_files_are_not_guessed_at() {
        let p = tmp("unknown", r#"{"Something":{"Width":5}}"#);
        assert_eq!(read_area(&p).unwrap(), None);
        assert!(write_area(&p, 10.0, 10.0).is_err());
        assert_eq!(read_area(&p.with_file_name("nope.json")).unwrap(), None);
        assert!(read_area(&tmp("broken", "{not json")).is_err());
    }
}
