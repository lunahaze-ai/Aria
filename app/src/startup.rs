//! "Start with Windows": a line in the user's own list of programs that Windows starts after
//! signing in. It needs no administrator, and is also shown in Windows' settings.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use tauri::{AppHandle, Manager, State};

/// Aria was started by Windows, so it opens nothing.
pub const QUIET: &str = "--quiet";

#[cfg(windows)]
mod list {
    use std::path::{Path, PathBuf};

    use windows::Win32::System::Registry::*;
    use windows_core::HSTRING;

    const NAME: &str = "Aria";

    /// Tests have a list of their own, which Windows does not read.
    fn key(part: &str) -> HSTRING {
        let test = std::env::var_os("ARIA_PROFILE").is_some();
        let list = match test {
            true => r"Software\io.github.lunahaze-ai.aria.test",
            false => r"Software\Microsoft\Windows\CurrentVersion",
        };
        HSTRING::from(format!(r"{list}\{part}"))
    }

    fn command() -> Option<String> {
        let mut text = [0u16; 1024];
        let mut size = size_of_val(&text) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key("Run"),
                &HSTRING::from(NAME),
                RRF_RT_REG_SZ,
                None,
                Some(text.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        result.is_ok().then(|| {
            let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
            String::from_utf16_lossy(&text[..end])
        })
    }

    /// Windows' settings and Task Manager switch a program off here: the first byte is then odd.
    const APPROVED: &str = r"Explorer\StartupApproved\Run";

    fn switched_off() -> bool {
        let mut bytes = [0u8; 64];
        let mut size = size_of_val(&bytes) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key(APPROVED),
                &HSTRING::from(NAME),
                RRF_RT_REG_BINARY,
                None,
                Some(bytes.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        result.is_ok() && bytes[0] % 2 == 1
    }

    pub fn is_on() -> bool {
        command().is_some() && !switched_off()
    }

    pub fn set(on: bool, exe: &Path) -> windows_core::Result<()> {
        let name = HSTRING::from(NAME);
        unsafe {
            if !on {
                return RegDeleteKeyValueW(HKEY_CURRENT_USER, &key("Run"), &name).ok();
            }
            let command = format!("\"{}\" {}", exe.display(), super::QUIET);
            let command: Vec<u16> = command.encode_utf16().chain([0]).collect();
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &key("Run"),
                &name,
                REG_SZ.0,
                Some(command.as_ptr().cast()),
                size_of_val(&command[..]) as u32,
            )
            .ok()?;
            if switched_off() {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, &key(APPROVED), &name).ok()?;
            }
        }
        Ok(())
    }

    /// If Aria's file was moved since, Windows would look for it in the old place.
    pub fn follow(exe: &Path) {
        let Some(command) = command() else { return };
        let old = command.split('"').nth(1).map(PathBuf::from);
        if old.is_none_or(|old| !old.exists()) && !switched_off() {
            let _ = set(true, exe);
        }
    }
}

/// It is switched on once, when the first computer has been added, and the popover says so until
/// it is closed. After that only the user changes it.
pub struct Startup {
    exe: PathBuf,
    /// This file exists once the user has seen or changed the choice.
    known: PathBuf,
    /// What the popover still has to say.
    news: AtomicBool,
}

impl Startup {
    pub fn new(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let startup = Self {
            exe: tauri::process::current_binary(&app.env())?,
            known: app.path().app_local_data_dir()?.join("startup"),
            news: false.into(),
        };
        #[cfg(windows)]
        list::follow(&startup.exe);
        Ok(startup)
    }

    /// Nothing where Aria cannot do this.
    pub fn is_on(&self) -> Option<bool> {
        #[cfg(windows)]
        return Some(list::is_on());
        #[cfg(not(windows))]
        None
    }

    pub fn is_news(&self) -> bool {
        self.news.load(SeqCst)
    }

    /// There is another computer now, so Aria is worth starting with Windows.
    pub fn useful(&self) {
        if self.is_on().is_some() && !self.is_news() && !self.known.exists() {
            self.set(true);
            self.news.store(true, SeqCst);
        }
    }

    /// The popover was closed.
    pub fn seen(&self) {
        if self.news.swap(false, SeqCst) {
            self.remember();
        }
    }

    fn remember(&self) {
        if let Err(e) = fs::write(&self.known, "") {
            eprintln!("could not remember the choice to start with Windows: {e}");
        }
    }

    fn set(&self, on: bool) {
        #[cfg(windows)]
        if let Err(e) = list::set(on, &self.exe) {
            eprintln!("could not change whether Aria starts with Windows: {e}");
        }
        #[cfg(not(windows))]
        let _ = (on, &self.exe);
    }
}

/// Returns what is true afterwards, so that the switch never shows a wish.
#[tauri::command]
pub fn start_with_windows(startup: State<Startup>, on: bool) -> Option<bool> {
    startup.set(on);
    startup.remember();
    startup.is_on()
}
