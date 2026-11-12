//! Finding osu! and its folders.

use std::path::{Path, PathBuf};

/// True for the process name of osu! (stable and lazer both use `osu!`).
pub fn is_osu_process(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "osu!.exe" || n == "osu!"
}

#[derive(Clone, Debug, PartialEq)]
pub struct OsuDirs {
    pub root: PathBuf,
    /// Folder holding the `.osu` beatmap files, if this install has one.
    pub songs: Option<PathBuf>,
    /// Folders where this install writes `.osr` files.
    pub replay_dirs: Vec<PathBuf>,
    pub lazer: bool,
}

/// lazer installs live in an `osulazer` folder and keep data elsewhere.
fn looks_like_lazer(root: &Path) -> bool {
    root.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("osulazer"))
}

/// `BeatmapDirectory` from `osu!.<user>.cfg`, if the user moved the Songs folder.
fn songs_from_cfg(root: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.starts_with("osu!.") && name.ends_with(".cfg")) || name == "osu!.cfg" {
            continue;
        }
        let Ok(bytes) = std::fs::read(e.path()) else { continue };
        for line in String::from_utf8_lossy(&bytes).lines() {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "BeatmapDirectory" && !v.trim().is_empty() {
                    let p = PathBuf::from(v.trim());
                    return Some(if p.is_absolute() { p } else { root.join(p) });
                }
            }
        }
    }
    None
}

impl OsuDirs {
    /// Work out the folders from the directory that contains the osu! executable.
    pub fn from_root(root: &Path) -> OsuDirs {
        if looks_like_lazer(root) {
            // lazer keeps maps in a hashed file store, not as .osu files, so
            // only replays the player exports can be read.
            let data = std::env::var_os("APPDATA")
                .map(|a| PathBuf::from(a).join("osu"))
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/osu")));
            return OsuDirs {
                root: root.to_path_buf(),
                songs: None,
                replay_dirs: data.map(|d| vec![d.join("exports")]).unwrap_or_default(),
                lazer: true,
            };
        }
        let songs = songs_from_cfg(root).unwrap_or_else(|| root.join("Songs"));
        OsuDirs {
            root: root.to_path_buf(),
            songs: Some(songs),
            // Data/r: every local score's replay, written by the game itself.
            // Replays: replays the player exported by hand.
            replay_dirs: vec![root.join("Data").join("r"), root.join("Replays")],
            lazer: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_names() {
        assert!(is_osu_process("osu!.exe"));
        assert!(is_osu_process("OSU!.EXE"));
        assert!(is_osu_process("osu!"));
        assert!(!is_osu_process("osu-area.exe"));
    }

    #[test]
    fn stable_folders_and_moved_songs() {
        let root = std::env::temp_dir().join(format!("osu-area-osu-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let d = OsuDirs::from_root(&root);
        assert_eq!(d.songs, Some(root.join("Songs")));
        assert_eq!(d.replay_dirs, vec![root.join("Data").join("r"), root.join("Replays")]);
        assert!(!d.lazer);

        std::fs::write(root.join("osu!.cfg"), "BeatmapDirectory = Wrong\n").unwrap();
        std::fs::write(root.join("osu!.me.cfg"), "Volume = 5\nBeatmapDirectory = MySongs\n").unwrap();
        assert_eq!(OsuDirs::from_root(&root).songs, Some(root.join("MySongs")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lazer_is_recognised() {
        let d = OsuDirs::from_root(Path::new("/x/osulazer/current"));
        assert!(d.lazer);
        assert!(d.songs.is_none());
    }
}
