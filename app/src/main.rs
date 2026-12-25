//! The tray icon and its popover. Everything else happens in `aria-engine`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(debug_assertions)]
#[global_allocator]
static GUARD: aria_engine::Guard = aria_engine::Guard;

mod notice;
mod startup;
mod tray;
mod update;

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use aria_engine::engine::{Engine, Options, View};
use aria_update::{Update, Updater};
use notice::Notices;
use serde::Serialize;
use startup::Startup;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};

const POPOVER: &str = "popover";
const PORT: u16 = 47_800;

#[derive(Default)]
struct Aria {
    engine: Mutex<Option<Engine>>,
    /// Why there is no engine.
    trouble: Mutex<Option<String>>,
    quitting: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Aria {
    fn start(&self) {
        let mut engine = lock(&self.engine);
        if engine.is_some() || self.quitting.load(SeqCst) {
            return;
        }
        let result = options().and_then(Engine::start);
        *lock(&self.trouble) = result.as_ref().err().map(|e| e.to_string());
        *engine = result.ok();
    }

    /// The user has opened the popover. With nobody paired yet, there is only one thing to do.
    fn welcome(&self) {
        if let Some(engine) = lock(&self.engine).as_ref() {
            let view = engine.view();
            if view.computers.is_empty() && view.pairing.is_none() {
                engine.pair();
            }
        }
    }

    fn view(&self) -> View {
        let running = lock(&self.engine).as_ref().map(Engine::view);
        running.unwrap_or_else(|| View {
            problem: lock(&self.trouble).clone(),
            ..View::default()
        })
    }
}

/// The user's own keys on every network, unless a test says otherwise.
fn options() -> Result<Options, Box<dyn std::error::Error>> {
    let test = |name: &str| std::env::var(name).ok();
    let place = |s: String| {
        let (name, address) = s.split_once('=').ok_or("ARIA_PLACE: name=address:port")?;
        Ok::<_, Box<dyn std::error::Error>>((name.to_string(), address.parse()?))
    };
    Ok(Options {
        profile: test("ARIA_PROFILE").unwrap_or_default(),
        ip: test("ARIA_IP").map_or(Ok([0, 0, 0, 0].into()), |ip| ip.parse())?,
        port: test("ARIA_PORT").map_or(Ok(PORT), |p| p.parse())?,
        places: test("ARIA_PLACE")
            .map(place)
            .transpose()?
            .into_iter()
            .collect(),
    })
}

/// Everything the popover shows.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shown {
    #[serde(flatten)]
    view: View,
    update: Update,
    /// Whether Windows starts Aria.
    startup: Option<bool>,
    startup_is_news: bool,
}

fn shown(app: &AppHandle) -> Shown {
    let startup = app.state::<Startup>();
    Shown {
        view: app.state::<Aria>().view(),
        update: app.state::<Updater>().update(),
        startup: startup.is_on(),
        startup_is_news: startup.is_news(),
    }
}

#[tauri::command]
fn view(app: AppHandle) -> Shown {
    shown(&app)
}

/// What the user chose in the popover. `id` is a computer; the engine ignores unknown ones.
#[tauri::command]
fn act(aria: State<Aria>, action: &str, id: &str, value: u8) {
    let engine = lock(&aria.engine);
    let Some(engine) = engine.as_ref() else {
        return;
    };
    match action {
        "hear" => engine.hear(id, value != 0),
        "volume" => engine.set_volume(id, value, false),
        "saveVolume" => engine.set_volume(id, value, true),
        "allow" => engine.allow(id),
        "notNow" => engine.not_now(id),
        "stop" => engine.stop(id),
        "playHere" => engine.play_here(),
        "forget" => engine.forget(id),
        "pair" => engine.pair(),
        "pairWith" => engine.pair_with(id), // the name it announces
        "digitsMatch" => engine.digits_match(),
        "stopPairing" => engine.stop_pairing(),
        _ => {}
    }
}

#[tauri::command]
fn fit(app: AppHandle, height: f64) {
    tray::fit(&app, height);
}

#[tauri::command]
fn hide(app: AppHandle) {
    tray::hide(&app);
}

#[tauri::command]
fn quit(app: AppHandle) {
    tray::hide(&app);
    // Not on the window's own thread: saying goodbye to other computers takes a moment.
    thread::spawn(move || {
        stop(&app);
        app.exit(0);
    });
}

fn stop(app: &AppHandle) {
    let aria = app.state::<Aria>();
    aria.quitting.store(true, SeqCst);
    lock(&app.state::<Mutex<Notices>>()).clear();
    let engine = lock(&aria.engine).take();
    drop(engine);
}

/// Keeps the icon, and the popover while it is open, up to date.
fn watch(app: &AppHandle) {
    let aria = app.state::<Aria>();
    let (mut last, mut tried) = (None, Instant::now());
    while !aria.quitting.load(SeqCst) {
        if tried.elapsed() > Duration::from_secs(3) {
            tried = Instant::now();
            aria.start(); // once another copy of Aria has made room
        }
        let now = shown(app);
        tray::update(app, &now.view);
        if !now.view.computers.is_empty() && now.view.pairing.is_none() {
            app.state::<Startup>().useful();
        }
        let open = tray::is_open(app);
        lock(&app.state::<Mutex<Notices>>()).update(app, &now.view, open);
        if !open {
            last = None;
        } else if last.as_ref() != Some(&now) {
            let _ = app.emit_to(POPOVER, "view", &now);
            last = Some(now);
        }
        thread::sleep(Duration::from_millis(if open { 200 } else { 500 }));
    }
}

fn main() {
    let mut context = tauri::generate_context!();
    if std::env::var_os("ARIA_PROFILE").is_some() {
        // A test runs beside the user's own copy, with settings of its own.
        context.config_mut().identifier += ".test";
    }
    let app = tauri::Builder::default()
        // Must come first. Starting Aria again opens the popover of the copy that runs.
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|a| a == startup::QUIET) {
                tray::open(app);
            }
        }))
        .manage(Aria::default())
        .manage(tray::Popover::default())
        .invoke_handler(tauri::generate_handler![
            view,
            act,
            fit,
            hide,
            quit,
            update::update,
            startup::start_with_windows
        ])
        .setup(|app| {
            app.manage(update::start(app.handle())?);
            app.manage(Startup::new(app.handle())?);
            app.manage(Mutex::new(Notices::new(app.handle())));
            tray::create(app)?;
            WebviewWindowBuilder::new(app, POPOVER, WebviewUrl::App("index.html".into()))
                .title("Aria")
                .inner_size(tray::WIDTH, 200.0)
                .decorations(false)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .skip_taskbar(true)
                .always_on_top(true)
                .visible(false)
                .build()?;
            app.state::<Aria>().start();
            // Started by hand, or new after an update: show where it lives.
            let quiet = std::env::args().any(|a| a == startup::QUIET);
            if !quiet || app.state::<Updater>().update().updated {
                tray::open(app.handle());
            }
            let handle = app.handle().clone();
            thread::spawn(move || watch(&handle));
            Ok(())
        })
        .on_window_event(|window, event| match event {
            // Tests keep it open, so that they do not need the screen for themselves.
            tauri::WindowEvent::Focused(false) if std::env::var_os("ARIA_STAY_OPEN").is_none() => {
                tray::hide(window.app_handle());
            }
            tauri::WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close(); // Alt+F4 closes the popover, not Aria
                tray::hide(window.app_handle());
            }
            _ => {}
        })
        .build(context);
    match app {
        Ok(app) => app.run(|app, event| {
            if let RunEvent::Exit = event {
                stop(app);
            }
        }),
        Err(e) => {
            eprintln!("Aria could not start: {e}");
            std::process::exit(1);
        }
    }
}
