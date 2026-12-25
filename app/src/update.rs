//! Connects the updater to the popover. What it does and when is decided in `aria-update`.

use std::thread;

use aria_engine::engine::State::{Playing, Silent};
use aria_update::{Options, Updater};
use tauri::{AppHandle, Manager, State};

use crate::{Aria, stop};

const RELEASES: &str = "https://github.com/lunahaze-ai/Aria/releases";

pub fn start(app: &AppHandle) -> Result<Updater, Box<dyn std::error::Error>> {
    let (mut key, mut source) = (include_str!("../update.pub").to_string(), RELEASES.into());
    let test = |name: &str| std::env::var(name).unwrap_or_default();
    if cfg!(feature = "test-updates") {
        (key, source) = (test("ARIA_UPDATE_KEY"), test("ARIA_UPDATE_SOURCE"));
    } else if std::env::var_os("ARIA_PROFILE").is_some() {
        key.clear(); // tests stay on this computer
    }
    let options = Options {
        version: env!("CARGO_PKG_VERSION"),
        key,
        source,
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
