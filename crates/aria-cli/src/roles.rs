//! Windows capture that switches mode by role.
//!
//! Only sending: ordinary loopback, which has no gaps when other apps start or stop.
//! Also listening: exclude mode, so Aria never captures the remote sound it plays.
//!
//! The new capture overlaps the old one and is joined where the sound itself matches. Windows'
//! timestamps are only a fallback: between the two modes they disagree by a varying 14-18 ms.
//! Matching picks the join only. Keeping Aria's own sound out relies on exclude mode alone.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::thread;
use std::time::{Duration, Instant};

use crate::listen::Player;
use crate::win::{self, Killed, Tap};

/// A new capture's first stretch is ignored: exclude mode starts with 31 ms of silence, and
/// ordinary loopback could still contain the tail of Aria's own playback.
const WARM_UP: i64 = 100 * MS;
/// Frames compared when lining up the two captures (20 ms).
const MATCH: usize = 960;
/// How much already-delivered sound is kept for lining up (200 ms, interleaved stereo).
const HISTORY: usize = 9600 * 2;
/// Give up matching and use timestamps once this much new sound is waiting (150 ms).
const GIVE_UP: usize = 7200 * 2;
/// Pause before looking for an output again.
const RETRY: Duration = Duration::from_millis(300);
const MS: i64 = 10_000; // Windows audio timestamps count 100 ns units

#[derive(Default)]
pub struct Role {
    /// Set before playing remote sound; clear after playback has stopped.
    pub listening: AtomicBool,
    /// Remote sound may be played only while this is true.
    pub may_play: AtomicBool,
}

/// Plays remote sound only while capture is confirmed to leave Aria's own sound out.
#[derive(Default)]
pub struct Speaker {
    pub player: Option<Player>,
    /// Whether playback was ever disturbed.
    pub interrupted: bool,
}

impl Speaker {
    /// Call often. `wanted`: whether there is, or soon will be, something to hear.
    pub fn update(&mut self, role: &Role, wanted: bool) -> Result<(), Box<dyn Error>> {
        if wanted {
            role.listening.store(true, SeqCst);
        }
        if wanted && role.may_play.load(SeqCst) {
            if self.player.is_none() {
                self.player = Some(Player::start()?);
            }
            return Ok(());
        }
        // Stop playing first: only then may capture go back to ordinary loopback.
        if let Some(p) = self.player.take() {
            println!("player: {}", p.report());
            self.interrupted |= p.faults() != [0; 3];
            p.stop();
        }
        if !wanted {
            role.listening.store(false, SeqCst);
        }
        Ok(())
    }
}

/// What `capture` tells its caller.
pub enum Event {
    /// `matched`: joined by the sound itself, not only by time.
    Switched { excluding: bool, matched: bool },
    /// Whether there is an output to capture.
    Output(bool),
}

struct Next {
    tap: Tap,
    excluding: bool,
    ready_at: Option<i64>,
    /// Sound since `ready_at`, with the time of its first sample.
    held: Vec<f32>,
    held_from: i64,
}

/// Finds the last `MATCH` frames of `recent` inside `within`; returns the index just after them.
/// Repeating sound can match in several places, and the latest one is used.
fn find_end(recent: &[f32], within: &[f32]) -> Option<usize> {
    let needle = &recent[recent.len().checked_sub(MATCH * 2)?..];
    let needle_energy = dot(needle, needle);
    if needle_energy < 1e-9 || within.len() < needle.len() {
        return None;
    }
    // Running energy totals, so each position costs only one multiplication pass.
    let mut total = 0.0f64;
    let totals: Vec<f64> = std::iter::once(0.0)
        .chain(within.iter().map(|s| {
            total += (*s as f64).powi(2);
            total
        }))
        .collect();
    let mut best = (0.95, None);
    for i in (0..=within.len() - needle.len()).step_by(2) {
        let end = i + needle.len();
        let energy = totals[end] - totals[i];
        let likeness = dot(&within[i..end], needle) / (needle_energy * energy).sqrt().max(1e-12);
        if likeness > best.0 - 1e-6 {
            best = (likeness.max(best.0), Some(end));
        }
    }
    best.1
}

/// Sum of products, in lanes the compiler can run in parallel.
fn dot(a: &[f32], b: &[f32]) -> f64 {
    let mut lanes = [0f32; 16];
    for (x, y) in a.as_chunks::<16>().0.iter().zip(b.as_chunks::<16>().0) {
        for k in 0..16 {
            lanes[k] += x[k] * y[k];
        }
    }
    lanes.iter().map(|s| *s as f64).sum()
}

/// How to continue from the old capture into the new one without a break.
#[derive(Debug, PartialEq)]
enum Join {
    /// The new capture is behind: ignore this many of its next samples.
    Skip(usize),
    /// The new capture is ahead: its waiting sound from this index has not been delivered yet.
    From(usize),
}

fn find_join(delivered: &[f32], held: &[f32]) -> Option<Join> {
    find_end(held, delivered)
        .map(|i| Join::Skip(delivered.len() - i))
        .or_else(|| find_end(delivered, held).map(Join::From))
}

/// Captures while `running`, sending interleaved stereo to `sink`. Follows the user to another
/// output, and waits for one if there is none.
pub fn capture(
    role: &Role,
    running: impl FnMut() -> bool,
    sink: impl FnMut(&[f32]),
    on_event: impl FnMut(Event),
) -> windows_core::Result<()> {
    let result = capture_by_role(role, running, sink, on_event);
    role.may_play.store(false, SeqCst);
    result
}

fn capture_by_role(
    role: &Role,
    mut running: impl FnMut() -> bool,
    mut sink: impl FnMut(&[f32]),
    mut on_event: impl FnMut(Event),
) -> windows_core::Result<()> {
    let _priority = win::AudioPriority::new()?;
    let mut excluding = false;
    let mut current: Option<Tap> = None;
    let mut end = 0i64; // time just after the last sample passed to `sink`
    let mut delivered: Vec<f32> = Vec::new(); // the last sound passed to `sink`
    let mut skip = 0; // samples of `current` to ignore, already delivered by the old capture
    let mut next: Option<Next> = None;
    let mut checked = Instant::now();
    while running() {
        // The user may switch to another output, or unplug this one.
        if checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            if current.as_ref().is_some_and(|t| !t.is_default()) {
                current = None;
            }
        }
        let Some(tap) = &mut current else {
            // In the same mode as before, so what `may_play` promises stays true.
            next = None;
            skip = 0;
            current = Tap::open(excluding).ok();
            on_event(Event::Output(current.is_some()));
            if current.is_none() {
                thread::sleep(RETRY);
            }
            continue;
        };
        tap.wait();
        let read = tap.drain(|at, samples| {
            let ignored = skip.min(samples.len());
            skip -= ignored;
            sink(&samples[ignored..]);
            end = at + duration(samples);
            delivered.extend(&samples[ignored..]);
            // Moving what is kept takes time, so not on every read.
            if delivered.len() > 8 * HISTORY {
                delivered.drain(..delivered.len() - HISTORY);
            }
        });
        if read.is_err() {
            current = None; // the output has gone; find the new one
            continue;
        }

        let wanted = role.listening.load(SeqCst);
        if !wanted {
            role.may_play.store(false, SeqCst);
        }
        if wanted == excluding {
            next = None;
            continue;
        }
        if next.is_none() {
            let Ok(tap) = Tap::open(wanted) else {
                current = None; // most likely the output has just gone
                thread::sleep(RETRY);
                continue;
            };
            next = Some(Next {
                tap,
                excluding: wanted,
                ready_at: None,
                held: Vec::new(),
                held_from: 0,
            });
        }
        let Some(n) = next.as_mut() else { continue };
        let read = n.tap.drain(|at, samples| {
            let ready = *n.ready_at.get_or_insert(at + WARM_UP);
            if at >= ready {
                if n.held.is_empty() {
                    n.held_from = at;
                }
                n.held.extend(samples);
            }
        });
        if read.is_err() {
            next = None;
            continue;
        }
        if n.held.len() < MATCH * 2 {
            continue;
        }
        let recent = &delivered[delivered.len().saturating_sub(HISTORY)..];
        let found = find_join(recent, &n.held);
        if found.is_none() && n.held.len() < GIVE_UP {
            continue;
        }
        let matched = found.is_some();
        // Silence cannot be matched, and ordinary loopback delivers nothing at all while the
        // PC is silent. There is nothing audible to break then, so timestamps are good enough.
        let new_end = n.held_from + duration(&n.held);
        let apart = ((new_end - end).abs() as f64 * 0.0048).round() as usize * 2;
        let join = found.unwrap_or(if new_end > end {
            Join::From(n.held.len().saturating_sub(apart))
        } else {
            Join::Skip(apart)
        });
        skip = 0;
        match join {
            Join::Skip(samples) => skip = samples,
            Join::From(i) => {
                sink(&n.held[i..]);
                delivered.extend(&n.held[i..]);
            }
        }
        end = new_end;
        if let Some(n) = next.take() {
            current = Some(n.tap);
            excluding = n.excluding;
            role.may_play.store(excluding, SeqCst);
            on_event(Event::Switched { excluding, matched });
        }
    }
    Ok(())
}

/// Length of interleaved 48 kHz stereo in 100 ns units.
fn duration(samples: &[f32]) -> i64 {
    (samples.len() as f64 / 2.0 / 0.0048).round() as i64
}

type Outcome = Result<(), Box<dyn Error>>;
const CYCLES: usize = 5;
const CHECK: usize = 240; // compare in 5 ms steps

/// Another app plays known noise while Aria repeatedly starts and stops listening.
pub fn suite() -> Outcome {
    println!("switching capture mode {CYCLES} times each way while another app plays known noise");
    let secs = CYCLES as f64 * 1.6 + 1.0;
    let source = Killed(win::me(&["tone", "noise", &(secs + 2.0).to_string()]).spawn()?);
    thread::sleep(Duration::from_millis(500));
    let ok = win::me(&["roles", &secs.to_string()]).status()?.success();
    drop(source);
    println!("=> {}", if ok { "PASS" } else { "FAIL" });
    Ok(())
}

/// Stand-in for Aria: captures by role, and plays 1 kHz whenever it is listening.
pub fn role(secs: f64) -> Outcome {
    let role = Arc::new(Role::default());
    let shared = role.clone();
    let listener = thread::spawn(move || -> Result<(), String> {
        win::init_com().map_err(|e| e.to_string())?;
        for _ in 0..CYCLES {
            thread::sleep(Duration::from_millis(600));
            shared.listening.store(true, SeqCst);
            let asked = Instant::now();
            while !shared.may_play.load(SeqCst) {
                if asked.elapsed() > Duration::from_secs(2) {
                    return Err("the switch to exclude mode never happened".into());
                }
                thread::sleep(Duration::from_millis(1));
            }
            win::play_own(0.6).map_err(|e| e.to_string())?;
            shared.listening.store(false, SeqCst);
        }
        Ok(())
    });
    let mut x: Vec<f32> = Vec::new();
    let mut switches = Vec::new();
    let recorded = std::cell::Cell::new(0);
    let start = Instant::now();
    capture(
        &role,
        || start.elapsed().as_secs_f64() < secs,
        |s| {
            x.extend(s.iter().step_by(2));
            recorded.set(x.len());
        },
        |event| {
            if let Event::Switched { excluding, matched } = event {
                switches.push((recorded.get(), excluding, matched));
            }
        },
    )?;
    listener.join().expect("listener panicked")?;

    for (at, excluding, matched) in &switches {
        let mode = if *excluding { "exclude" } else { "ordinary" };
        let how = if *matched { "sound" } else { "time" };
        println!(
            "  switched to {mode} at {:.3} s, joined by {how}",
            *at as f64 / 48_000.0
        );
    }
    let faults = compare(&x)?;
    for f in &faults {
        println!("  fault {f}");
    }
    println!(
        "{} switches, {:.1} s captured, {} faults",
        switches.len(),
        x.len() as f64 / 48_000.0,
        faults.len()
    );
    if switches.len() != CYCLES * 2 || !faults.is_empty() {
        return Err("switching was not clean".into());
    }
    Ok(())
}

/// Checks that `x` is the known noise with nothing lost, repeated or added.
pub fn compare(x: &[f32]) -> Result<Vec<Fault>, String> {
    if x.len() < 9600 {
        return Err("too little sound to compare".into());
    }
    let known = |n: i64| if n < 0 { 0.0 } else { win::noise(n as u64) };
    let same = |i: usize, shift: i64| -> bool {
        (i..i + CHECK).all(|k| (x[k] - known(k as i64 + shift)).abs() < SAME)
    };
    const SAME: f32 = 1e-4; // -80 dBFS; Aria's own tone peaks at 0.01
    let find = |i: usize, near: i64, range: i64| (near - range..near + range).find(|s| same(i, *s));
    let mut faults = Vec::new();
    let Some(mut shift) = find(4800, 400_000, 500_000) else {
        return Err("the known noise was not found".into());
    };
    let mut bad_from = None;
    for i in (4800..x.len() - CHECK).step_by(CHECK) {
        if same(i, shift) {
            if let Some(from) = bad_from.take() {
                faults.push(Fault::new(x, from, i, 0));
            }
        } else if let Some(s) = find(i, shift, 9600) {
            faults.push(Fault::new(x, bad_from.take().unwrap_or(i), i, s - shift));
            shift = s;
        } else {
            bad_from.get_or_insert(i);
        }
    }
    if let Some(from) = bad_from {
        faults.push(Fault::new(x, from, x.len(), 0));
    }
    Ok(faults)
}

/// A stretch that differs from the source. Times are in ms.
pub struct Fault {
    pub at: f64,
    unmatched: f64,
    silent: f64,
    /// Source sound skipped; negative means repeated.
    skipped: f64,
}

impl Fault {
    fn new(x: &[f32], from: usize, to: usize, skipped: i64) -> Self {
        let silent = x[from..to].iter().filter(|s| **s == 0.0).count();
        let ms = |n: f64| n / 48.0;
        Self {
            at: ms(from as f64),
            unmatched: ms((to - from) as f64),
            silent: ms(silent as f64),
            skipped: ms(skipped as f64),
        }
    }

    /// Exclude mode's own 31.3 ms silences, one or several in a row.
    pub fn is_windows_gap(&self) -> bool {
        let gaps = (self.silent / 31.3).round();
        gaps >= 1.0 && (self.silent - gaps * 31.35).abs() < 0.5 * gaps
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "at {:.3} s: {:.1} ms unmatched ({:.1} ms silent), {:+.2} ms skipped",
            self.at / 1000.0,
            self.unmatched,
            self.silent,
            self.skipped
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_handles_a_capture_that_is_behind_or_ahead() {
        let x: Vec<f32> = (0..40_000).map(win::noise).collect();
        // New capture is 2000 samples behind, then 2000 ahead.
        assert_eq!(
            find_join(&x[10_000..30_000], &x[20_000..28_000]),
            Some(Join::Skip(2000))
        );
        assert_eq!(
            find_join(&x[10_000..30_000], &x[20_000..32_000]),
            Some(Join::From(10_000))
        );
        // Silence and unrelated sound must not match.
        assert_eq!(find_join(&x[..20_000], &[0.0; 4000]), None);
        assert_eq!(find_join(&x[..10_000], &x[20_000..30_000]), None);
    }

    #[test]
    fn compare_finds_lost_and_added_sound() {
        let good: Vec<f32> = (0..96_000).map(|n| win::noise(n + 30_000)).collect();
        assert!(compare(&good).unwrap().is_empty());

        let mut lost = good.clone();
        lost.drain(48_000..48_480);
        let f = compare(&lost).unwrap();
        assert!(f.len() == 1 && (f[0].skipped - 10.0).abs() < 0.01 && !f[0].is_windows_gap());

        let mut gap = good.clone();
        gap[60_000..61_505].fill(0.0);
        assert!(compare(&gap).unwrap().iter().all(Fault::is_windows_gap));

        let mut added = good;
        added[60_000..60_480].iter_mut().for_each(|s| *s += 0.01);
        assert_eq!(compare(&added).unwrap().len(), 1);
    }
}
