//! Shares everything this computer plays with one paired computer, after a clear yes.

use std::cell::RefCell;
use std::error::Error;
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use aria_net::link::{Server, Status, Transmitter};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows_core::BOOL;

use crate::roles::{self, Event, Role, Speaker};
use crate::stream::{Sender, connect};
use crate::{keys, listen};

type Outcome = Result<(), Box<dyn Error>>;

static STOP: AtomicBool = AtomicBool::new(false);

/// Ctrl+C, or closing the window: stop properly, so that the other computer hears a goodbye.
unsafe extern "system" fn stop(_: u32) -> BOOL {
    STOP.store(true, Relaxed);
    // When the window is closing, Windows ends the program as soon as this returns.
    thread::sleep(Duration::from_secs(1));
    true.into()
}

/// Listening and sharing in two separate programs would send the received sound back out, so
/// only one of them may run. `sharing`: whether this is the one that shares.
pub fn claim(sharing: bool) -> Result<File, Box<dyn Error>> {
    let file = File::create(std::env::temp_dir().join("aria-role.lock"))?;
    let (result, other) = if sharing {
        (file.try_lock(), "listening or sharing")
    } else {
        (file.try_lock_shared(), "sharing its sound")
    };
    result.map_err(|_| {
        format!("this computer is already {other}. Stop that first, or the sound would echo")
    })?;
    Ok(file)
}

/// What the notice shows. The capture thread only sets numbers; a slow or paused window must
/// not hold up the sound.
#[derive(Default)]
struct Notice {
    loudest: AtomicU32,
    away: AtomicBool,
    no_output: AtomicBool,
    done: AtomicBool,
}

fn show(notice: &Notice, name: &str) {
    let start = Instant::now();
    let live = std::io::stdout().is_terminal();
    let mut before = "";
    while !notice.done.load(Relaxed) {
        let level = f32::from_bits(notice.loudest.swap(0, Relaxed));
        let trouble = if notice.no_output.load(Relaxed) {
            "this computer has no sound output"
        } else if notice.away.load(Relaxed) {
            "contact lost, trying again"
        } else {
            ""
        };
        if live {
            // -60 dB to 0 dB in 20 steps.
            let bars = ((20.0 * level.max(1e-6).log10() + 60.0) / 3.0).clamp(0.0, 20.0) as usize;
            let secs = start.elapsed().as_secs();
            print!(
                "\r  SHARING ALL SOUND with {name}  {}:{:02}  [{:<20}]  Ctrl+C stops  {trouble:<35}",
                secs / 60,
                secs % 60,
                "#".repeat(bars)
            );
            let _ = std::io::stdout().flush();
        } else if trouble != before {
            println!(
                "{}",
                if trouble.is_empty() {
                    "sharing again"
                } else {
                    trouble
                }
            );
        }
        before = trouble;
        thread::sleep(Duration::from_millis(250));
    }
    if live {
        println!();
    }
}

/// Shares until stopped, or for `secs`.
pub fn run(who: &str, secs: Option<f64>) -> Outcome {
    let _claim = claim(true)?;
    println!("looking for {who}");
    share(connect(who)?, secs, &Role::default())
}

/// How long to stay ready to play after the last computer has left, since it may come back.
const LINGER: Duration = Duration::from_secs(10);

/// Shares with `who`, and plays what paired computers send here, without sending that back.
pub fn both(who: &str, secs: Option<f64>, ip: &str) -> Outcome {
    // Any other copy of Aria that plays or shares here would cause an echo.
    let _claim = claim(true)?;
    let _ = keys::may_answer(who)?; // fail now, not again and again, if it is not paired
    let identity = Arc::new(keys::store()?.identity()?);
    let server = Server::open(ip.parse()?, crate::PORT, identity, keys::is_paired)?;
    let _announcement = (ip == "0.0.0.0").then(keys::announce);
    let (role, done) = (Role::default(), AtomicBool::new(false));
    thread::scope(|s| {
        let listener = s.spawn(|| {
            let ended = hear(server, &role, &done).map_err(|e| e.to_string());
            if let Err(e) = &ended {
                eprintln!("stopped listening: {e}");
            }
            ended
        });
        let shared = wait_for(who, &listener).and_then(|link| share(link, secs, &role));
        done.store(true, Relaxed);
        let heard = listener.join().map_err(|_| "listening failed")?;
        shared?;
        Ok(heard?)
    })
}

/// Tries until the other computer runs Aria too, since one of the two has to be first.
fn wait_for<T>(
    who: &str,
    listener: &thread::ScopedJoinHandle<T>,
) -> Result<Transmitter, Box<dyn Error>> {
    let mut told = String::new();
    loop {
        let problem = match connect(who) {
            Ok(link) => return Ok(link),
            Err(e) => e.to_string(),
        };
        if listener.is_finished() {
            return Err("nothing was shared".into());
        }
        if problem != told {
            println!("waiting for {who}, Ctrl+C stops ({problem})");
            told = problem;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Plays paired computers while any is connected, until `done`.
fn hear(mut server: Server, role: &Role, done: &AtomicBool) -> Outcome {
    let mut speaker = Speaker::default();
    let mut last: Option<Instant> = None;
    let mut failed: Option<Instant> = None;
    let running = || !done.load(Relaxed);
    listen::receive(&mut server, running, keys::name_of, |connected, packet| {
        if connected {
            last = Some(Instant::now());
        }
        let wanted = last.is_some_and(|t| t.elapsed() < LINGER);
        // Without an output, try again now and then.
        if failed.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            let result = speaker.update(role, wanted);
            if let (Err(e), None) = (&result, failed) {
                println!("cannot play here yet: {e}");
            }
            failed = result.is_err().then(Instant::now);
        }
        if let (Some(player), Some(packet)) = (&mut speaker.player, packet) {
            player.push(&packet);
        }
        Ok(())
    })?;
    speaker.update(role, false)
}

/// Asks, then sends everything this computer plays, apart from what Aria itself plays.
fn share(link: Transmitter, secs: Option<f64>, role: &Role) -> Outcome {
    let name = keys::name_of(link.peer());
    println!("\n  Share everything this computer plays with {name}?");
    println!("  That includes calls, videos, music and notification sounds.\n");
    if !keys::yes("Start sharing? [yes/no] ")? {
        println!("nothing was shared");
        return Ok(());
    }
    unsafe { SetConsoleCtrlHandler(Some(stop), true)? };
    println!("sharing all sound with {name}, encrypted. It keeps playing here too");

    let notice = Arc::new(Notice::default());
    let shown = notice.clone();
    let title = name.clone();
    let window = thread::spawn(move || show(&shown, &title));
    let mut sender = Sender::new(link);
    let ended = capture(&mut sender, secs, &notice, role);
    notice.done.store(true, Relaxed);
    let _ = window.join();
    sender.report();
    drop(sender); // says goodbye
    println!("stopped sharing");
    match ended? {
        None => Ok(()),
        Some(aria_net::Error::Closed) => {
            println!("{name} stopped listening");
            Ok(())
        }
        Some(e) => Err(e.into()),
    }
}

/// Returns why the connection ended, or None if stopped here.
fn capture(
    sender: &mut Sender,
    secs: Option<f64>,
    notice: &Notice,
    role: &Role,
) -> Result<Option<aria_net::Error>, Box<dyn Error>> {
    let start = Instant::now();
    let sender = RefCell::new(sender);
    let mut ended = None;
    let running = || {
        match sender.borrow().link.status() {
            Some(Status::Lost) => notice.away.store(true, Relaxed),
            Some(Status::Back) => notice.away.store(false, Relaxed),
            Some(Status::Ended(e)) => ended = Some(e),
            None => {}
        }
        let on = secs.is_none_or(|s| start.elapsed().as_secs_f64() < s);
        on && ended.is_none() && !STOP.load(Relaxed)
    };
    let sink = |samples: &[f32]| {
        let loudest = samples.iter().fold(0f32, |a, s| a.max(s.abs()));
        notice.loudest.fetch_max(loudest.to_bits(), Relaxed);
        sender.borrow_mut().push(samples);
    };
    roles::capture(role, running, sink, |event| {
        if let Event::Output(there) = event {
            notice.no_output.store(!there, Relaxed);
        }
    })?;
    Ok(ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_and_sharing_exclude_each_other() {
        let Ok(first) = claim(false) else {
            return; // the user is sharing right now
        };
        let second = claim(false).expect("two may listen, for tests");
        assert!(claim(true).is_err());
        drop((first, second));
    }
}
