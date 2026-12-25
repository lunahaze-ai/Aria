//! Connects the updater to the popover. What it does and when is decided in `aria-update`.

use std::thread;

use aria_engine::engine::State::{Playing, Silent};
use aria_update::{Options, Updater};
use tauri::{AppHandle, Manager, State};

use crate::{Aria, stop};

const LATEST: &str = "https://api.github.com/repos/lunahaze-ai/Aria/releases/latest";
const FILES: &str = "https://github.com/lunahaze-ai/Aria/releases/download";

pub fn start(app: &AppHandle) -> Result<Updater, Box<dyn std::error::Error>> {
    let (mut latest, mut files) = (LATEST.to_string(), FILES.to_string());
    if cfg!(feature = "test-updates") {
        let server = std::env::var("ARIA_UPDATE_SOURCE").unwrap_or_default();
        (latest, files) = (format!("{server}/latest"), format!("{server}/download"));
    } else if std::env::var_os("ARIA_PROFILE").is_some() {
        latest.clear(); // tests stay on this computer
    }
    let options = Options {
        version: env!("CARGO_PKG_VERSION"),
        latest,
        files,
        folder: app.path().app_local_data_dir()?.join("update"),
        exe: tauri::process::current_binary(&app.env())?,
    };
    let app = app.clone();
    Ok(aria_update::start(options, move || {
        let view = app.state::<Aria>().view();
        let hears = |c: &aria_engine::engine::Row| matches!(c.state, Playing | Silent);
        view.heard_by.is_some() || view.computers.iter().any(hears)
    }))
}

/// What the user chose about updates.
#[tauri::command]
pub fn update(app: AppHandle, updater: State<Updater>, action: &str) {
    match action {
        "check" => updater.check(),
        "download" => updater.download(),
        "cancel" => updater.cancel(),
        "later" => updater.later(),
        "seen" => updater.seen(),
        "install" => {
            // Not on the window's own thread: copying and saying goodbye take a moment.
            thread::spawn(move || {
                if app.state::<Updater>().install() {
                    stop(&app);
                    app.restart();
                }
            });
        }
        _ => {}
    }
}
