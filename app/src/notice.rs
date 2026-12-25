//! The only notification there is: a computer asks to listen while the popover is closed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aria_engine::engine::{View, Who};
use tauri::{AppHandle, Manager};

/// A computer that waits asks every few seconds. Only after so long without is it a new request.
const FORGOTTEN: Duration = Duration::from_secs(600);

/// When each computer was last seen asking, also after "Not now".
#[derive(Default)]
struct Requests(HashMap<String, Instant>);

impl Requests {
    /// Who asks for the first time.
    fn new_one<'a>(&mut self, view: &'a View, now: Instant) -> Option<&'a Who> {
        self.0.retain(|_, last| now - *last < FORGOTTEN);
        for told_no in view.computers.iter().filter(|c| c.wants) {
            self.0.insert(told_no.id.clone(), now);
        }
        let mut new = None;
        for who in &view.asking {
            if self.0.insert(who.id.clone(), now).is_none() {
                new = Some(who);
            }
        }
        new
    }
}

pub struct Notices {
    requests: Requests,
    /// Whom the notification on the screen is about.
    #[cfg(windows)]
    shown: Option<(String, toast::Toast)>,
    #[cfg(windows)]
    id: String,
}

impl Notices {
    pub fn new(app: &AppHandle) -> Self {
        #[cfg(windows)]
        let id = app.config().identifier.clone();
        #[cfg(windows)]
        if let Err(e) = app
            .path()
            .app_local_data_dir()
            .map_err(Into::into)
            .and_then(|folder| toast::register(&id, &folder))
        {
            eprintln!("notifications may not work: {e}");
        }
        #[cfg(not(windows))]
        let _ = app.path();
        Self {
            requests: Requests::default(),
            #[cfg(windows)]
            shown: None,
            #[cfg(windows)]
            id,
        }
    }

    /// Aria is ending, so nobody would answer a click.
    pub fn clear(&mut self) {
        #[cfg(windows)]
        if let Some((_, old)) = self.shown.take() {
            old.hide();
        }
    }

    /// With the popover open the request is on the screen already.
    pub fn update(&mut self, app: &AppHandle, view: &View, open: bool) {
        let new = self.requests.new_one(view, Instant::now());
        #[cfg(windows)]
        {
            let over =
                |(who, _): &mut (String, _)| open || view.asking.iter().all(|a| a.id != *who);
            if let Some((_, old)) = self.shown.take_if(over) {
                old.hide();
            }
            let Some(who) = new.filter(|_| !open) else {
                return;
            };
            self.clear();
            let app = app.clone();
            let [title, body] = crate::tray::request(&who.name);
            match toast::show(&self.id, &title, &body, move || crate::tray::open(&app)) {
                Ok(toast) => self.shown = Some((who.id.clone(), toast)),
                Err(e) => eprintln!("could not notify: {e}"),
            }
        }
        #[cfg(not(windows))]
        let _ = (new, app, open);
    }
}

#[cfg(windows)]
mod toast {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::{DateTime, IReference, TypedEventHandler};
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    use windows_core::{HSTRING, h};

    const ICON: &[u8] = include_bytes!("../icons/notice.png");

    pub struct Toast(ToastNotifier, ToastNotification);

    impl Toast {
        pub fn hide(&self) {
            let _ = self.0.Hide(&self.1);
        }
    }

    /// Tells Windows Aria's name and icon, for this user only.
    pub fn register(id: &str, folder: &Path) -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(folder)?;
        let icon = folder.join("notice.png");
        if fs::read(&icon).ok().as_deref() != Some(ICON) {
            fs::write(&icon, ICON)?;
        }
        let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{id}"));
        for (name, value) in [
            ("DisplayName", "Aria"),
            ("IconUri", &icon.display().to_string()),
        ] {
            let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    &HSTRING::from(name),
                    REG_SZ.0,
                    Some(value.as_ptr().cast()),
                    size_of_val(&value[..]) as u32,
                )
                .ok()?;
            }
        }
        Ok(())
    }

    /// Without a sound: it would be heard in someone's headphones.
    pub fn show(
        id: &str,
        title: &str,
        body: &str,
        clicked: impl Fn() + Send + Sync + 'static,
    ) -> windows_core::Result<Toast> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(h!(
            r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual><audio silent="true"/></toast>"#
        ))?;
        // Names come from other computers, so they are set as text and never read as XML.
        let lines = xml.GetElementsByTagName(h!("text"))?;
        for (i, words) in [title, body].into_iter().enumerate() {
            let words = xml.CreateTextNode(&HSTRING::from(words))?;
            lines.Item(i as u32)?.AppendChild(&words)?;
        }
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        // Should Aria crash, Windows removes it.
        let since_1601 = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            + std::time::Duration::from_secs(11_644_473_600 + 600);
        let end = DateTime {
            universal_time: (since_1601.as_nanos() / 100) as i64,
        };
        toast.SetExpirationTime(&IReference::<DateTime>::from(end))?;
        toast.Activated(&TypedEventHandler::new(move |_, _| {
            clicked();
            Ok(())
        }))?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(id))?;
        notifier.Show(&toast)?;
        Ok(Toast(notifier, toast))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_computer_is_new_only_once() {
        let who = |id: &str| Who {
            id: id.into(),
            name: id.into(),
        };
        let asks = View {
            asking: vec![who("a")],
            ..View::default()
        };
        let both = View {
            asking: vec![who("a"), who("b")],
            ..View::default()
        };
        let nobody = View::default();
        let mut requests = Requests::default();
        let start = Instant::now();
        let mut new = |view: &View, seconds| {
            let now = start + Duration::from_secs(seconds);
            requests.new_one(view, now).map(|w| w.id.clone())
        };
        assert_eq!(new(&asks, 0).as_deref(), Some("a"));
        for s in (5..2000).step_by(5) {
            assert_eq!(new(&asks, s), None);
        }
        assert_eq!(new(&nobody, 2100), None);
        assert_eq!(new(&both, 2300).as_deref(), Some("b")); // `a` was only away for a while
        assert_eq!(new(&nobody, 2901), None);
        assert_eq!(new(&asks, 2902).as_deref(), Some("a"));
    }
}
