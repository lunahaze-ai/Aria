//! The icon, and where its popover opens.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use aria_engine::engine::{Stage, State, View};
use tauri::image::Image;
use tauri::tray::{MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Rect};

use crate::{POPOVER, lock};

pub const WIDTH: f64 = 320.0;
/// Between the popover and the edges of the screen.
const MARGIN: f64 = 12.0;
const ID: &str = "aria";

/// For each size six icons side by side: outline, filled and dot, first for a dark taskbar and
/// then for a light one. Drawn by `icons/draw.mjs`.
const ICONS: [(u32, &[u8]); 6] = [
    (16, include_bytes!("../icons/tray-16.png")),
    (20, include_bytes!("../icons/tray-20.png")),
    (24, include_bytes!("../icons/tray-24.png")),
    (32, include_bytes!("../icons/tray-32.png")),
    (40, include_bytes!("../icons/tray-40.png")),
    (48, include_bytes!("../icons/tray-48.png")),
];

/// The icon in the size that the taskbar shows, so that nothing has to be scaled.
fn icon(app: &AppHandle, kind: usize, light_taskbar: bool) -> tauri::Result<Image<'static>> {
    let scale = app.primary_monitor()?.map_or(1.0, |m| m.scale_factor());
    let wanted = (16.0 * scale).round() as u32;
    let fits = ICONS.iter().find(|(n, _)| *n >= wanted);
    let (n, png) = fits.unwrap_or(&ICONS[ICONS.len() - 1]);
    let all = Image::from_bytes(png)?;
    let (row, one) = (all.width() as usize * 4, *n as usize * 4);
    let at = (kind + if light_taskbar { 3 } else { 0 }) * one;
    let rows = all.rgba().chunks_exact(row);
    let pixels = rows.flat_map(|r| &r[at..at + one]).copied().collect();
    Ok(Image::new_owned(pixels, *n, *n))
}

#[derive(Default)]
pub struct Popover {
    height: Mutex<f64>,
    /// Where the icon was when it was last clicked.
    icon: Mutex<Option<Rect>>,
    closed: Mutex<Option<Instant>>,
    shown: Mutex<Option<(usize, bool, String)>>,
}

pub fn create(app: &App) -> tauri::Result<()> {
    TrayIconBuilder::with_id(ID)
        .icon(icon(app.handle(), 0, taskbar_is_light())?)
        .tooltip("Aria")
        .on_tray_icon_event(|tray, event| {
            let TrayIconEvent::Click {
                rect,
                button_state: MouseButtonState::Up,
                ..
            } = event
            else {
                return;
            };
            let app = tray.app_handle();
            let popover = app.state::<Popover>();
            *lock(&popover.icon) = Some(rect);
            // Clicking the icon while the popover is open has just closed it, by taking the focus.
            let closed = *lock(&popover.closed);
            if !is_open(app) && closed.is_none_or(|t| t.elapsed() > Duration::from_millis(300)) {
                open(app);
            } else {
                hide(app);
            }
        })
        .build(app)?;
    Ok(())
}

pub fn is_open(app: &AppHandle) -> bool {
    let window = app.get_webview_window(POPOVER);
    window.is_some_and(|w| w.is_visible().unwrap_or(false))
}

pub fn open(app: &AppHandle) {
    let height = *lock(&app.state::<Popover>().height);
    if let Some(window) = app.get_webview_window(POPOVER) {
        fit(app, height);
        let _ = window.show();
        let _ = window.set_focus();
        app.state::<crate::Aria>().welcome();
    }
}

pub fn hide(app: &AppHandle) {
    if !is_open(app) {
        return;
    }
    if let Some(window) = app.get_webview_window(POPOVER) {
        let _ = window.hide();
        let _ = app.emit_to(POPOVER, "closed", ());
        *lock(&app.state::<Popover>().closed) = Some(Instant::now());
        app.state::<crate::Startup>().seen();
    }
}

/// Makes the popover as high as its content, next to the icon and inside the screen.
pub fn fit(app: &AppHandle, height: f64) {
    let popover = app.state::<Popover>();
    let height = if height > 0.0 { height } else { 200.0 };
    *lock(&popover.height) = height;
    let Some(window) = app.get_webview_window(POPOVER) else {
        return;
    };
    let icon = *lock(&popover.icon);
    let icon = icon.map(|r| {
        let (p, s) = (
            r.position.to_physical::<f64>(1.0),
            r.size.to_physical::<f64>(1.0),
        );
        (p.x + s.width / 2.0, p.y + s.height / 2.0)
    });
    let monitor = match icon {
        Some((x, y)) => app.monitor_from_point(x, y),
        None => app.primary_monitor(),
    };
    let Ok(Some(monitor)) = monitor else { return };
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let screen = (
        [area.position.x as f64, area.position.y as f64],
        [area.size.width as f64, area.size.height as f64],
    );
    let size: PhysicalSize<f64> = LogicalSize::new(WIDTH, height).to_physical(scale);
    let (at, height) = place(icon, screen, size, MARGIN * scale);
    let _ = window.set_size(PhysicalSize::new(size.width.round(), height.round()));
    let _ = window.set_position(PhysicalPosition::new(at[0].round(), at[1].round()));
}

/// The popover's top left corner, and its height if the screen is too low for it.
fn place(
    icon: Option<(f64, f64)>,
    ([left, top], [width, height]): ([f64; 2], [f64; 2]),
    size: PhysicalSize<f64>,
    margin: f64,
) -> ([f64; 2], f64) {
    let (right, bottom) = (left + width, top + height);
    let (x, y) = icon.unwrap_or((right, bottom));
    let tall = size.height.min(height - 2.0 * margin);
    let most = right - size.width - margin;
    let x = (x - size.width / 2.0).min(most).max(left + margin);
    let y = match y < top + height / 2.0 {
        true => top + margin, // the taskbar is at the top
        false => bottom - tall - margin,
    };
    ([x, y], tall)
}

fn wants(name: &str) -> String {
    format!("{name} wants to listen to this computer")
}

/// The notification about a request: title and text.
pub fn request(name: &str) -> [String; 2] {
    [wants(name), "Open Aria to allow it, or not.".into()]
}

/// Shows the state in the icon, and in words when pointing at it.
pub fn update(app: &AppHandle, view: &View) {
    let heard: Vec<&str> = view
        .computers
        .iter()
        .filter(|c| matches!(c.state, State::Playing | State::Silent))
        .map(|c| c.name.as_str())
        .collect();
    let mut words = vec!["Aria".to_string()];
    if let Some(who) = view.asking.first() {
        words.push(wants(&who.name));
    }
    let compare = view.pairing.as_ref();
    let compare = compare.filter(|p| p.stage == Stage::Compare);
    if let Some(other) = compare {
        words.push(format!("Compare the numbers to add {}", other.name));
    }
    if view.paused {
        words.push("Headphones disconnected".into());
    }
    if !heard.is_empty() {
        words.push(format!("Listening to {}", heard.join(", ")));
    }
    if let Some(who) = &view.heard_by {
        words.push(format!("{} is listening to this computer", who.name));
    }
    let needs_user =
        !view.asking.is_empty() || compare.is_some() || view.paused || view.problem.is_some();
    let kind = match (needs_user, words.len()) {
        (true, _) => 2,
        (false, 2..) => 1,
        _ => 0,
    };
    let next = (kind, taskbar_is_light(), words.join("\n"));
    let popover = app.state::<Popover>();
    let mut shown = lock(&popover.shown);
    if shown.as_ref() == Some(&next) {
        return;
    }
    if let Some(tray) = app.tray_by_id(ID) {
        if let Ok(icon) = icon(app, kind, next.1) {
            let _ = tray.set_icon(Some(icon));
        }
        // Windows shows at most 127 characters.
        let _ = tray.set_tooltip(Some(next.2.chars().take(120).collect::<String>()));
    }
    *shown = Some(next);
}

#[cfg(windows)]
fn taskbar_is_light() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_core::w;
    let (mut value, mut size) = (0u32, 4u32);
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    result.is_ok() && value != 0
}

#[cfg(not(windows))]
fn taskbar_is_light() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_popover_stays_inside_the_screen() {
        let screen = ([0.0, 0.0], [1920.0, 1032.0]);
        let size = PhysicalSize::new(320.0, 400.0);
        // Near the right end of a taskbar at the bottom, and without a click yet.
        let corner = ([1588.0, 620.0], 400.0);
        assert_eq!(place(Some((1900.0, 1056.0)), screen, size, 12.0), corner);
        assert_eq!(place(None, screen, size, 12.0), corner);
        // Taskbar at the top, on a second screen to the left.
        let second = ([-1920.0, 48.0], [1920.0, 1032.0]);
        let at = place(Some((-1000.0, 20.0)), second, size, 12.0);
        assert_eq!(at, ([-1160.0, 60.0], 400.0));
        // Content higher than the screen.
        let size = PhysicalSize::new(320.0, 3000.0);
        assert_eq!(place(None, screen, size, 12.0), ([1588.0, 12.0], 1008.0));
    }
}
