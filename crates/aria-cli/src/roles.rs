//! Test of switching the capture mode by role, with real sound.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::thread;
use std::time::{Duration, Instant};

use aria_platform::capture::{Event, Role, capture};

use crate::win::{self, Killed};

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
