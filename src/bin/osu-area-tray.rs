//! The background app. On Windows it has no window: it lives in the
//! notification area (the "hidden icons" menu) and is controlled from there.
//! On other systems it just runs the service in the foreground.

#![cfg_attr(windows, windows_subsystem = "windows")]

use osu_area::config;
use osu_area::service::{self, Service, Status, SystemProbe};
use osu_area::simulate::Model;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};

#[allow(dead_code)]
enum Cmd {
    Decide,
    Apply,
    ApplySim(Model),
    AutoApply(bool),
    Quit,
}

#[derive(Default)]
struct Shared {
    status: Status,
    auto_apply: bool,
}

fn log(home: &Path, msg: &str) {
    let _ = std::fs::create_dir_all(home);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("service.log")) {
        let _ = writeln!(f, "{} {msg}", osu_area::util::iso(osu_area::util::now_unix()));
    }
}

/// Runs the service until told to quit. All file and driver work happens here.
fn worker(home: &Path, rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>) {
    let mut svc = match Service::new(home) {
        Ok(s) => s,
        Err(e) => {
            log(home, &format!("cannot start: {e:#}"));
            shared.lock().unwrap().status.message = format!("Cannot start: {e:#}");
            return;
        }
    };
    if let Err(e) = svc.decide() {
        log(home, &format!("cannot refresh decision: {e:#}"));
    }
    let mut probe = SystemProbe::new();
    let mut last_msg = String::new();
    loop {
        let now = probe.probe();
        let status = match svc.tick(&now) {
            Ok(s) => s,
            Err(e) => {
                let mut s = svc.status().clone();
                s.message = format!("{e:#}");
                s
            }
        };
        if status.message != last_msg {
            last_msg = status.message.clone();
            if !last_msg.is_empty() {
                log(home, &last_msg);
            }
        }
        let wait = service::poll_interval(&status);
        {
            let mut sh = shared.lock().unwrap();
            sh.status = status;
            sh.auto_apply = svc.cfg.auto_apply;
        }
        let result = match rx.recv_timeout(wait) {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Ok(Cmd::Decide) => svc.decide(),
            Ok(Cmd::Apply) => svc.apply_recommended(&now).map(|_| ()),
            Ok(Cmd::ApplySim(m)) => svc.apply_sim(m, &now).map(|_| ()),
            Ok(Cmd::AutoApply(on)) => svc.set_auto_apply(on),
        };
        if let Err(e) = result {
            log(home, &format!("{e:#}"));
        }
    }
}

#[cfg(not(windows))]
fn main() {
    let home = config::home_dir();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (_tx, rx) = std::sync::mpsc::channel::<Cmd>();
    println!("osu-area running in the foreground (the tray icon is Windows only). Files: {}", home.display());
    let printer = shared.clone();
    std::thread::spawn(move || {
        let mut last = Status::default();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = printer.lock().unwrap().status.clone();
            if now != last {
                println!("\n{}", service::describe(&now));
                last = now;
            }
        }
    });
    worker(&home, rx, shared);
}

#[cfg(windows)]
fn main() {
    let home = config::home_dir();
    if let Err(e) = windows_app::run(&home) {
        log(&home, &format!("tray stopped: {e:#}"));
    }
}

#[cfg(windows)]
mod windows_app {
    use super::*;
    use anyhow::Result;
    use osu_area::{startup, store};
    use std::sync::mpsc::channel;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIconBuilder};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, SetTimer, TranslateMessage, MSG,
    };

    /// A pink ring on a transparent background, 32x32.
    fn icon() -> Result<Icon> {
        let n = 32i32;
        let mut rgba = Vec::with_capacity((n * n * 4) as usize);
        for y in 0..n {
            for x in 0..n {
                let d = (((x - n / 2) as f64 + 0.5).powi(2) + ((y - n / 2) as f64 + 0.5).powi(2)).sqrt();
                let px: [u8; 4] = if (9.0..=14.5).contains(&d) {
                    [255, 102, 170, 255]
                } else if d < 4.0 {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 0]
                };
                rgba.extend_from_slice(&px);
            }
        }
        Ok(Icon::from_rgba(rgba, n as u32, n as u32)?)
    }

    fn open(path: &Path) {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }

    fn latest_report(home: &Path) -> Option<std::path::PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(home.join("reports")).ok()?.flatten().map(|e| e.path()).collect();
        files.sort();
        files.pop()
    }

    /// The line of the decision text that says what happens to the area.
    fn area_line(decision: &str) -> String {
        decision
            .lines()
            .find(|l| l.starts_with("Tablet area:"))
            .unwrap_or("No decision yet")
            .to_string()
    }

    pub fn run(home: &Path) -> Result<()> {
        // Only one copy at a time.
        let name: Vec<u16> = "osu-area-tray-single-instance\0".encode_utf16().collect();
        unsafe {
            CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return Ok(());
            }
        }

        let shared = Arc::new(Mutex::new(Shared::default()));
        let (tx, rx) = channel::<Cmd>();
        let (whome, wshared) = (home.to_path_buf(), shared.clone());
        let handle = std::thread::spawn(move || worker(&whome, rx, wshared));

        let s_osu = MenuItem::new("osu!: checking...", false, None);
        let s_tablet = MenuItem::new("Tablet area: checking...", false, None);
        let s_plays = MenuItem::new("Plays logged: 0", false, None);
        let s_decision = MenuItem::new("No decision yet", false, None);
        let s_message = MenuItem::new(" ", false, None);
        let m_check = MenuItem::new("Check now", true, None);
        let m_apply = MenuItem::new("Apply recommended area", false, None);
        // One info line and one apply item per simulated-area model, in `Model::ALL` order.
        let s_sims: Vec<MenuItem> = Model::ALL.iter().map(|m| MenuItem::new(format!("{}: off", m.label()), false, None)).collect();
        let m_sims: Vec<MenuItem> =
            Model::ALL.iter().map(|m| MenuItem::new(format!("Apply {} area", m.label()), false, None)).collect();
        let m_auto = CheckMenuItem::new("Apply area changes automatically", true, false, None);
        let m_startup = CheckMenuItem::new("Start when I sign in", true, startup::is_enabled(), None);
        let m_report = MenuItem::new("Open latest report", true, None);
        let m_folder = MenuItem::new("Open data folder", true, None);
        let m_quit = MenuItem::new("Quit", true, None);

        let menu = Menu::new();
        menu.append_items(&[
            &s_osu,
            &s_tablet,
            &s_plays,
            &s_decision,
            &s_message,
            &PredefinedMenuItem::separator(),
            &s_sims[0],
            &s_sims[1],
            &PredefinedMenuItem::separator(),
            &m_check,
            &m_apply,
            &m_sims[0],
            &m_sims[1],
            &m_auto,
            &m_startup,
            &PredefinedMenuItem::separator(),
            &m_report,
            &m_folder,
            &PredefinedMenuItem::separator(),
            &m_quit,
        ])?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("osu-area")
            .with_icon(icon()?)
            .build()?;

        let mut shown = Status::default();
        let mut shown_auto = false;
        let mut first = true;
        unsafe {
            // Wake the message loop once a second to refresh the menu text.
            SetTimer(std::ptr::null_mut(), 0, 1000, None);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);

                while let Ok(ev) = MenuEvent::receiver().try_recv() {
                    if ev.id() == m_quit.id() {
                        let _ = tx.send(Cmd::Quit);
                        let _ = handle.join();
                        return Ok(());
                    } else if ev.id() == m_check.id() {
                        let _ = tx.send(Cmd::Decide);
                    } else if ev.id() == m_apply.id() {
                        let _ = tx.send(Cmd::Apply);
                    } else if let Some(i) = m_sims.iter().position(|m| ev.id() == m.id()) {
                        let _ = tx.send(Cmd::ApplySim(Model::ALL[i]));
                    } else if ev.id() == m_auto.id() {
                        let _ = tx.send(Cmd::AutoApply(m_auto.is_checked()));
                    } else if ev.id() == m_startup.id() {
                        if let Err(e) = startup::set_enabled(m_startup.is_checked()) {
                            log(home, &format!("{e:#}"));
                        }
                        m_startup.set_checked(startup::is_enabled());
                    } else if ev.id() == m_report.id() {
                        match latest_report(home) {
                            Some(p) => open(&p),
                            None => open(home),
                        }
                    } else if ev.id() == m_folder.id() {
                        open(home);
                    }
                }

                let (status, auto) = {
                    let sh = shared.lock().unwrap();
                    (sh.status.clone(), sh.auto_apply)
                };
                if first || status != shown || auto != shown_auto {
                    first = false;
                    s_osu.set_text(if status.osu_running {
                        "osu!: running"
                    } else if status.osu_dir.is_some() {
                        "osu!: not running"
                    } else {
                        "osu!: not found yet (start osu! once)"
                    });
                    let area = match status.area {
                        Some((w, h)) => format!("{} mm", store::area_key(w, h)),
                        None => "unknown".to_string(),
                    };
                    s_tablet.set_text(format!(
                        "Tablet area: {area} (OpenTabletDriver {})",
                        if status.otd_running { "running" } else { "not running" }
                    ));
                    s_plays.set_text(format!("Plays logged: {}", status.plays));
                    s_decision.set_text(area_line(&status.decision));
                    s_message.set_text(if status.message.is_empty() { " " } else { status.message.as_str() });
                    m_apply.set_enabled(status.recommended.is_some());
                    m_apply.set_text(match &status.recommended {
                        Some(r) => format!("Apply recommended area ({r} mm)"),
                        None => "Apply recommended area".to_string(),
                    });
                    for (i, m) in Model::ALL.iter().enumerate() {
                        let sim = status.sims.iter().find(|s| s.label == m.label());
                        s_sims[i].set_text(match sim {
                            Some(s) => format!("{}: {}", s.label, s.detail),
                            None => format!("{}: off", m.label()),
                        });
                        let rec = sim.and_then(|s| s.recommended.as_ref());
                        m_sims[i].set_enabled(rec.is_some());
                        m_sims[i].set_text(match rec {
                            Some(r) => format!("Apply {} area ({r} mm)", m.label()),
                            None => format!("Apply {} area", m.label()),
                        });
                    }
                    m_auto.set_checked(auto);
                    let _ = tray.set_tooltip(Some(format!("osu-area: {} plays, area {area}", status.plays)));
                    shown = status;
                    shown_auto = auto;
                }
            }
        }
        let _ = tx.send(Cmd::Quit);
        Ok(())
    }
}
