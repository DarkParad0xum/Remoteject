//! Remoteject-Server-Verwaltung: Einstellungen, Start, Stopp und Tray-Symbol für den Server unter Windows, als Dienst oder im
//! selben Ordner.
//!
//! Ohne Argument öffnet sich das Fenster. Die übrigen Aufrufe sind für das Programm selbst, den Autostart und die MSI:
//!   --tray                     nur das Symbol (Autostart)
//!   --window                   das Fenster, gestartet vom Wirt (`host`)
//!   --do start|stop|restart    eine Aktion, beim Dienst mit Adminrechten
//!   --quit [--remove]          alles hier beenden, vor Update und Deinstallation (`--remove`: auch den Autostart austragen)
//!   --resume                   nach dem Update wieder starten, was `--quit` beendet hat
//!   --screenshot <png> [--page <Nr>] [--dialog about|ask|tray] [--set "Design=Dark;Sprache=en"]   Foto mit Beispielwerten
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod form;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod prefs;
#[cfg(windows)]
mod win;

/// Programmsymbol für Titelleiste, Taskleiste, Über-Dialog und Infobereich
#[cfg(windows)]
pub const LOGO: &[u8] = include_bytes!("../../../assets/remoteject.png");

#[cfg(windows)]
fn main() {
    use control::{Action, Target};
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    let after = |name: &str| args.iter().skip_while(|a| *a != name).nth(1).cloned();

    let shot = frameject::shot::Shot::from_args();
    let target = if shot.is_some() { Target::sample() } else { Target::find() };
    let mut prefs = if shot.is_some() { prefs::Prefs::default() } else { prefs::Prefs::load(&target) };
    for (name, value) in after("--set").unwrap_or_default().split(';').filter_map(|p| p.split_once('=')) {
        prefs.set(name, value);
    }
    prefs::set_lang(prefs.lang);

    if let Some(action) = after("--do") {
        let action = match action.as_str() {
            "start" => Action::Start,
            "stop" => Action::Stop,
            "restart" => Action::Restart,
            _ => std::process::exit(2),
        };
        if let Err(e) = target.act(action) {
            win::error_box(&e);
            std::process::exit(1);
        }
        return;
    }
    if has("--quit") {
        return host::quit(&target, has("--remove"));
    }
    if has("--resume") {
        return host::resume(&target);
    }
    if has("--window") || shot.is_some() {
        let page = after("--page").and_then(|p| p.parse().ok()).unwrap_or(0);
        if let Err(e) = app::run(target, prefs, shot, page, &after("--dialog").unwrap_or_default()) {
            win::error_box(&e);
            std::process::exit(1);
        }
        return;
    }
    host::run(target, !has("--tray"));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Only for Windows.");
}
