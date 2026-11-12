//! "Start when I sign in" setting. Windows only: a value under the current
//! user's Run key that launches the tray app.

use anyhow::Result;
use std::path::PathBuf;

/// The tray executable, expected next to the running program.
pub fn tray_exe() -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    let name = if cfg!(windows) { "osu-area-tray.exe" } else { "osu-area-tray" };
    Ok(me.with_file_name(name))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::Context;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "osu-area";

    pub fn is_enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN)
            .and_then(|k| k.get_value::<String, _>(NAME))
            .is_ok()
    }

    pub fn set_enabled(on: bool) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN).context("opening the Run key")?;
        if on {
            let exe = tray_exe()?;
            anyhow::ensure!(exe.is_file(), "{} not found", exe.display());
            key.set_value(NAME, &format!("\"{}\"", exe.display()))?;
        } else if is_enabled() {
            key.delete_value(NAME)?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_on: bool) -> Result<()> {
        anyhow::bail!("starting at sign-in is only supported on Windows")
    }
}

pub use imp::{is_enabled, set_enabled};
