//! Shares everything this computer plays with one paired computer, after a clear yes.

use std::error::Error;
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use aria_net::link::Status;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows_core::BOOL;

use crate::keys;
use crate::stream::{Sender, connect};
use crate::win::{AudioPriority, Tap};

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
    let link = connect(who)?;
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
    let ended = capture(&mut sender, secs, &notice);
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
) -> Result<Option<aria_net::Error>, Box<dyn Error>> {
    let _priority = AudioPriority::new()?;
    let start = Instant::now();
    let running = || !STOP.load(Relaxed) && secs.is_none_or(|s| start.elapsed().as_secs_f64() < s);
    let mut tap: Option<Tap> = None;
    let mut checked = Instant::now();
    while running() {
        match sender.link.status() {
            Some(Status::Lost) => notice.away.store(true, Relaxed),
            Some(Status::Back) => notice.away.store(false, Relaxed),
            Some(Status::Ended(e)) => return Ok(Some(e)),
            None => {}
        }
        // The user may switch to another output, or unplug this one.
        if checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            if tap.as_ref().is_some_and(|t| !t.is_default()) {
                tap = None;
            }
        }
        let Some(t) = &mut tap else {
            tap = Tap::open().ok();
            notice.no_output.store(tap.is_none(), Relaxed);
            if tap.is_none() {
                thread::sleep(Duration::from_millis(300));
            }
            continue;
        };
        let read = t.read(|samples| {
            let loudest = samples.iter().fold(0f32, |a, s| a.max(s.abs()));
            notice.loudest.fetch_max(loudest.to_bits(), Relaxed);
            sender.push(samples);
        });
        if read.is_err() {
            tap = None; // the output has gone; find the new one
        }
    }
    Ok(None)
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
