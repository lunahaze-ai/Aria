//! Keeps Aria up to date from its GitHub releases, without surprises: it looks once a day and
//! downloads while no sound is connected, but only the user's click installs anything.

#[cfg(windows)]
mod http;
pub mod release;

use std::io::{ErrorKind, Result, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{fs, thread};

use release::{FILE, Release, Version};
use serde::Serialize;

/// Starting Aria should not be slowed down by it.
const FIRST: Duration = Duration::from_secs(30);
const DAILY: Duration = Duration::from_secs(24 * 3600);
/// After a check that failed.
const RETRY: Duration = Duration::from_secs(3600);
/// How often to see whether sound has ended, so that a download may start.
const QUIET: Duration = Duration::from_secs(30);
const MOST: usize = 100 << 20;
/// Kept beside a download: which release it is.
const NOTE: &str = "aria.txt";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    /// This copy cannot update itself.
    #[default]
    Off,
    /// Has not looked yet.
    Unknown,
    Checking,
    Latest,
    /// There is a newer version, not downloaded because sound is connected or the user cancelled.
    Available,
    Downloading,
    /// Downloaded and checked. Waits for the user.
    Ready,
    Installing,
    Unreachable,
    /// The download is not the file that GitHub described. It has been deleted.
    Damaged,
    /// Aria's own file could not be replaced. The old version keeps working.
    NotInstalled,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub stage: Stage,
    pub version: String,
    /// The newer version, or empty.
    pub next: String,
    pub percent: u8,
    /// The user does not want to be reminded of this one.
    pub later: bool,
    /// This start is the first of a new version, and the user has not closed the popover yet.
    pub updated: bool,
}

pub struct Options {
    pub version: &'static str,
    /// The address that describes the latest release. Empty: never look for updates.
    pub latest: String,
    /// The address of the folder that holds a folder of files for each version.
    pub files: String,
    /// Where to keep a download.
    pub folder: PathBuf,
    /// Aria's own file.
    pub exe: PathBuf,
}

enum Do {
    Check,
    Download,
}

struct Shared {
    update: Mutex<Update>,
    cancel: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Update> {
        self.update.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, stage: Stage) {
        self.lock().stage = stage;
    }
}

pub struct Updater {
    shared: Arc<Shared>,
    todo: Option<Sender<Do>>,
    files: Option<(Files, Version)>,
}

/// `busy` says whether sound is connected: a download could make it stutter.
pub fn start(options: Options, busy: impl Fn() -> bool + Send + 'static) -> Updater {
    let update = Update {
        version: options.version.into(),
        ..Update::default()
    };
    let shared = Arc::new(Shared {
        update: update.into(),
        cancel: false.into(),
    });
    let possible = cfg!(windows) && !options.latest.is_empty();
    let Some(own) = release::version(options.version).filter(|_| possible) else {
        return Updater {
            shared,
            todo: None,
            files: None,
        };
    };
    let files = Files {
        folder: options.folder,
        exe: options.exe,
    };
    {
        let mut update = shared.lock();
        update.updated = files.old().exists();
        update.stage = Stage::Unknown;
        // Downloaded earlier, but not installed yet.
        if let Some((_, v)) = files.downloaded().filter(|(_, v)| *v > own) {
            update.stage = Stage::Ready;
            update.next = release::text(v);
            update.later = files.later() == update.next;
        }
    }
    let (todo, orders) = channel();
    let worker = Worker {
        shared: shared.clone(),
        files: files.clone(),
        own,
        latest: options.latest,
        source: options.files,
        busy: Box::new(busy),
        release: None,
        declined: false,
    };
    thread::spawn(move || worker.run(&orders));
    Updater {
        shared,
        todo: Some(todo),
        files: Some((files, own)),
    }
}

impl Updater {
    pub fn update(&self) -> Update {
        self.shared.lock().clone()
    }

    fn order(&self, what: Do) {
        if let Some(todo) = &self.todo {
            let _ = todo.send(what);
        }
    }

    pub fn check(&self) {
        self.order(Do::Check);
    }

    pub fn download(&self) {
        self.order(Do::Download);
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, SeqCst);
    }

    /// Not now: it stays available in the menu, but asks for no attention any more.
    pub fn later(&self) {
        let mut update = self.shared.lock();
        update.later = true;
        if let Some((files, ..)) = &self.files {
            let _ = fs::write(files.folder.join("later"), &update.next);
        }
    }

    /// The popover was closed, so the news that Aria is new has been seen.
    pub fn seen(&self) {
        self.shared.lock().updated = false;
    }

    /// Puts the new version in the place of this one. If true, Aria must now restart.
    pub fn install(&self) -> bool {
        let Some((files, own)) = &self.files else {
            return false;
        };
        {
            let mut update = self.shared.lock();
            if !matches!(update.stage, Stage::Ready | Stage::NotInstalled) {
                return false;
            }
            update.stage = Stage::Installing;
        }
        // Checked again, because it has been lying on the disk.
        let stage = match files.downloaded().filter(|(_, v)| v > own) {
            None => Stage::Damaged,
            Some((file, _)) => match files.replace(&file) {
                Ok(()) => return true,
                Err(e) => {
                    eprintln!("could not install the update: {e}");
                    Stage::NotInstalled
                }
            },
        };
        self.shared.set(stage);
        false
    }
}

#[derive(Clone)]
struct Files {
    folder: PathBuf,
    exe: PathBuf,
}

impl Files {
    /// The version before this one. Windows cannot delete it while it still runs.
    fn old(&self) -> PathBuf {
        self.exe.with_extension("old.exe")
    }

    fn later(&self) -> String {
        fs::read_to_string(self.folder.join("later")).unwrap_or_default()
    }

    fn downloaded(&self) -> Option<(Vec<u8>, Version)> {
        let note = fs::read_to_string(self.folder.join(NOTE)).ok()?;
        let release = Release::from_note(&note)?;
        let file = fs::read(self.folder.join(FILE)).ok()?;
        release.is(&file).then_some((file, release.version))
    }

    fn discard(&self) {
        for name in [FILE, NOTE] {
            let _ = fs::remove_file(self.folder.join(name));
        }
    }

    fn replace(&self, new: &[u8]) -> Result<()> {
        let fresh = self.exe.with_extension("new.exe");
        let old = self.old();
        let written = fs::File::create(&fresh).and_then(|mut f| {
            f.write_all(new)?;
            f.sync_all()
        });
        let result = written.and_then(|()| {
            gone(&old)?;
            // A running program can be renamed, but not overwritten.
            fs::rename(&self.exe, &old)?;
            fs::rename(&fresh, &self.exe).inspect_err(|_| {
                let _ = fs::rename(&old, &self.exe);
            })
        });
        match result {
            Ok(()) => self.discard(),
            Err(_) => drop(fs::remove_file(&fresh)),
        }
        result
    }
}

fn gone(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

struct Worker {
    shared: Arc<Shared>,
    files: Files,
    own: Version,
    latest: String,
    source: String,
    busy: Box<dyn Fn() -> bool + Send>,
    /// The one that is available.
    release: Option<Release>,
    /// The user cancelled its download, so only the user starts it again.
    declined: bool,
}

impl Worker {
    fn run(mut self, orders: &Receiver<Do>) {
        for _ in 0..40 {
            if gone(&self.files.old()).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(250)); // the old version is still ending
        }
        let mut next = Instant::now() + FIRST;
        loop {
            let wait = next.saturating_duration_since(Instant::now()).min(QUIET);
            let asked = match orders.recv_timeout(wait) {
                Ok(Do::Check) => {
                    next = Instant::now() + self.check();
                    false
                }
                Ok(Do::Download) => true,
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= next {
                        next = Instant::now() + self.check();
                    }
                    false
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let stage = self.shared.lock().stage;
            let again = asked && matches!(stage, Stage::Damaged | Stage::Unreachable);
            if again {
                next = Instant::now() + self.check();
            }
            let available = self.shared.lock().stage == Stage::Available;
            if available && (asked || !self.declined && !(self.busy)()) {
                self.download(asked);
            }
        }
    }

    /// Returns when to look again.
    fn check(&mut self) -> Duration {
        let before = self.shared.lock().stage;
        if before == Stage::Installing {
            return RETRY;
        }
        // One that is ready stays so while looking for a still newer one.
        let ready = matches!(before, Stage::Ready | Stage::NotInstalled);
        if !ready {
            self.shared.set(Stage::Checking);
        }
        let found = self.latest();
        let mut update = self.shared.lock();
        if update.stage == Stage::Installing {
            return RETRY;
        }
        let known = release::version(&update.next)
            .filter(|_| ready)
            .unwrap_or(self.own);
        match found {
            Ok(Some(release)) if release.version > known => {
                let next = release::text(release.version);
                self.declined &= update.next == next;
                self.release = Some(release);
                update.later = self.files.later() == next;
                update.next = next;
                update.stage = Stage::Available;
            }
            Ok(_) if !ready => update.stage = Stage::Latest,
            Err(e) if !ready => {
                eprintln!("could not look for updates: {e}");
                update.stage = Stage::Unreachable;
                return RETRY;
            }
            _ => {}
        }
        DAILY
    }

    fn latest(&self) -> Result<Option<Release>> {
        let mut answer = Vec::new();
        let result = get(&self.latest, 1 << 20, |piece, _| {
            answer.extend_from_slice(piece);
            Ok(())
        });
        match result {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None), // nothing released yet
            other => other?,
        }
        let release = Release::from_github(&answer).ok_or(ErrorKind::InvalidData)?;
        Ok(Some(release))
    }

    fn download(&mut self, asked: bool) {
        let Some(release) = &self.release else { return };
        self.shared.cancel.store(false, SeqCst);
        {
            let mut update = self.shared.lock();
            update.stage = Stage::Downloading;
            update.percent = 0;
        }
        let result = self.fetch(release, asked);
        let cancelled = self.shared.cancel.load(SeqCst);
        let mut update = self.shared.lock();
        update.stage = match result {
            Ok(true) => Stage::Ready,
            Ok(false) => Stage::Damaged,
            // Cancelled, or sound has started and it goes on by itself later.
            Err(e) if e.kind() == ErrorKind::Interrupted => Stage::Available,
            Err(e) => {
                eprintln!("could not download the update: {e}");
                Stage::Unreachable
            }
        };
        if update.stage != Stage::Ready {
            self.declined = cancelled;
            self.files.discard();
        }
    }

    /// Whether the file is the one that GitHub described.
    fn fetch(&self, release: &Release, asked: bool) -> Result<bool> {
        fs::create_dir_all(&self.files.folder)?;
        self.files.discard();
        let mut file = fs::File::create(self.files.folder.join(FILE))?;
        let mut done = 0;
        let url = format!("{}/v{}/{FILE}", self.source, release::text(release.version));
        get(&url, MOST, |piece, whole| {
            if self.shared.cancel.load(SeqCst) || !asked && (self.busy)() {
                return Err(ErrorKind::Interrupted.into());
            }
            done += piece.len();
            self.shared.lock().percent = (done * 100).checked_div(whole).unwrap_or(0) as u8;
            file.write_all(piece)
        })?;
        drop(file);
        fs::write(self.files.folder.join(NOTE), release.note())?;
        Ok(self.files.downloaded().is_some())
    }
}

#[cfg(windows)]
use http::get;

#[cfg(not(windows))]
fn get(_: &str, _: usize, _: impl FnMut(&[u8], usize) -> Result<()>) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests;
