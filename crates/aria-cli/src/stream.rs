//! Windows sender and the single-PC streaming measurement.

use std::error::Error;
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::IAudioClient;
use windows::Win32::Media::Audio::{
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
};

use crate::listen::{self, Player};
use crate::packet::{self, FRAMES, Packet, SAMPLES};
use crate::roles::{self, Role};
use crate::win::{self, Killed, OTHER_HZ, TONE_DBFS};

type Outcome = Result<(), Box<dyn Error>>;

/// Cuts captured sound into packets and sends them to a connected socket.
struct Sender<'a> {
    socket: &'a UdpSocket,
    packet: Packet,
    fill: usize,
    failed: u64,
    last: Option<Instant>,
    longest: Duration,
}

impl<'a> Sender<'a> {
    fn new(socket: &'a UdpSocket) -> Self {
        let packet = Packet {
            stream: std::process::id(),
            seq: 0,
            position: 0,
            audio: [0; SAMPLES],
        };
        Self {
            socket,
            packet,
            fill: 0,
            failed: 0,
            last: None,
            longest: Duration::ZERO,
        }
    }

    fn push(&mut self, samples: &[f32]) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.longest = self.longest.max(now - last);
        }
        for &s in samples {
            self.packet.audio[self.fill] = (s * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            self.fill += 1;
            if self.fill == SAMPLES {
                if self.socket.send(&packet::encode(&self.packet)).is_err() {
                    self.failed += 1;
                }
                self.packet.seq += 1;
                self.packet.position += FRAMES as u64;
                self.fill = 0;
            }
        }
    }

    fn report(&self) {
        println!(
            "sender: packets={} send errors={} longest pause={:.1} ms",
            self.packet.seq,
            self.failed,
            self.longest.as_secs_f64() * 1e3
        );
    }
}

/// Sends to another computer. Nothing is encrypted yet, so this captures only the
/// test-tone child process and can never pick up the user's other sound.
pub fn send_test_tone(address: &str, port: u16, secs: f64) -> Outcome {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect((address, port))?;
    let tone = Killed(win::me(&["tone", "on", &(secs + 2.0).to_string()]).spawn()?);
    println!("sending a {OTHER_HZ} Hz test tone to {address}:{port} for {secs} s");
    let client = win::activate(
        tone.0.id(),
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )?;
    let mut sender = Sender::new(&socket);
    let gaps = win::capture(&client, secs, |samples| sender.push(samples))?;
    sender.report();
    println!("capture gaps={gaps}");
    Ok(())
}

/// Stand-in for the real app: one process that sends all sound except its own, over 127.0.0.1
/// only, and plays what it receives while listening. If self-exclusion failed, it would capture
/// its own playback and echo forever.
///
/// `toggle`: start and stop listening every `TOGGLE`, and check the stream against known noise.
pub fn loop_role(secs: f64, toggle: bool) -> Outcome {
    let inbound = UdpSocket::bind("127.0.0.1:0")?;
    let outbound = UdpSocket::bind("127.0.0.1:0")?;
    outbound.connect(inbound.local_addr()?)?;
    let role = Arc::new(Role::default());
    let shared = role.clone();
    let listener = thread::spawn(move || {
        listen_by_role(inbound, secs, toggle, &shared).map_err(|e| e.to_string())
    });
    let mut sender = Sender::new(&outbound);
    let sent = std::cell::Cell::new(0);
    let mut switches = Vec::new();
    roles::capture(
        &role,
        secs,
        |samples| {
            sender.push(samples);
            sent.set(sender.packet.seq);
        },
        |excluding, _| switches.push((sent.get() as f64 * 0.005, excluding)),
    )?;
    sender.report();
    let received = listener.join().expect("listener panicked")?;
    for (at, excluding) in &switches {
        let mode = if *excluding { "exclude" } else { "ordinary" };
        print!("  {mode} from {at:.2} s");
    }
    println!();
    if toggle {
        // Whole on-off periods fit in `secs`, so both directions must have happened.
        if switches.len() < 6 {
            return Err("too few switches".into());
        }
        let mut ours = 0;
        for f in roles::compare(&received)? {
            let excluding = switches
                .iter()
                .rev()
                .find(|(at, _)| *at * 1000.0 <= f.at)
                .is_some_and(|(_, excluding)| *excluding);
            if excluding && f.is_windows_gap() {
                println!("  known Windows gap in exclude mode {f}");
            } else {
                println!("  FAULT {f}");
                ours += 1;
            }
        }
        if ours > 0 {
            return Err("the stream differs from the source".into());
        }
        println!(
            "stream: matches the source sample for sample, apart from any Windows gaps listed"
        );
    }
    Ok(())
}

const TOGGLE: Duration = Duration::from_millis(1200);

/// Receives throughout, but plays only while listening is on and capture has confirmed that
/// Aria's own sound is excluded. Returns the received left channel when `toggle` is set.
fn listen_by_role(
    socket: UdpSocket,
    secs: f64,
    toggle: bool,
    role: &Role,
) -> Result<Vec<f32>, Box<dyn Error>> {
    let start = Instant::now();
    let mut received = Vec::new();
    let mut player: Option<Player> = None;
    let mut underruns = 0;
    listen::receive(socket, secs, |packet| {
        let periods = start.elapsed().as_millis() / TOGGLE.as_millis();
        let wanted = !toggle || periods % 2 == 1;
        if wanted {
            role.listening.store(true, SeqCst);
            if player.is_none() && role.may_play.load(SeqCst) {
                player = Some(Player::start()?);
            }
        } else {
            // Stop playing first: only then may capture go back to ordinary loopback.
            if let Some(p) = player.take() {
                underruns += p.underruns();
            }
            role.listening.store(false, SeqCst);
        }
        if let Some((audio, missing)) = packet {
            if let Some(p) = &mut player {
                p.push(audio, missing);
            }
            if toggle {
                received.extend(audio.iter().step_by(2));
            }
        }
        Ok(())
    })?;
    underruns += player.map_or(0, |p| p.underruns());
    println!("player: underruns={underruns}");
    Ok(received)
}

/// For each test noise burst, find the delay of the streamed copy, its strength relative to
/// the original, and the strength of any second echo at twice that delay. Sound that is not our burst is
/// counted in the second result, since other apps may be playing during the test.
fn find_copies(x: &[f32]) -> (Vec<(f64, f64, f64)>, usize) {
    let known: Vec<f32> = win::burst().collect();
    let known_energy: f64 = known.iter().map(|s| (*s as f64).powi(2)).sum();
    let mut foreign = 0;
    let burst = win::BURST_FRAMES;
    let max_lag = 48 * 220;
    let mut out = Vec::new();
    let mut i = 0;
    while i + burst + 2 * max_lag < x.len() {
        if x[i].abs() < 1e-4 {
            i += 1;
            continue;
        }
        let dot = |lag: usize| -> f64 {
            (0..burst)
                .map(|k| x[i + k] as f64 * x[i + lag + k] as f64)
                .sum()
        };
        let energy = dot(0);
        let like: f64 = (0..burst).map(|k| x[i + k] as f64 * known[k] as f64).sum();
        if like / (energy * known_energy).sqrt() < 0.95 {
            foreign += 1;
            i += burst;
            continue;
        }
        let best = (burst..max_lag)
            .map(|l| (dot(l), l))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let (peak, lag) = best.expect("lags");
        let near = (2 * lag - 48..2 * lag + 48).map(dot).fold(0.0, f64::max);
        out.push((lag as f64 / 48.0, peak / energy, near / energy));
        i += 48 * (win::BURST_PERIOD_MS - 50);
    }
    (out, foreign)
}

/// `only` runs a single test, "tone", "bursts", "toggle", "privacy", "soak" or "churn".
pub fn suite(only: Option<&str>) -> Outcome {
    let wanted = |name| only.is_none_or(|o| o == name);
    if wanted("tone") {
        tone_test(11.0, false)?;
    }
    if only == Some("churn") {
        churn_test()?;
    }
    if only == Some("soak") {
        tone_test(55.0, true)?;
    }
    if wanted("bursts") {
        burst_test()?;
    }
    if wanted("toggle") {
        toggle_test()?;
    }
    if wanted("privacy") {
        privacy_test()?;
    }
    Ok(())
}

fn left(client: &IAudioClient, secs: f64) -> Result<Vec<f32>, Box<dyn Error>> {
    let mut x = Vec::new();
    let gaps = win::capture(client, secs, |s| x.extend(s.iter().step_by(2)))?;
    println!("recorder: gaps={gaps}");
    Ok(x)
}

/// Does Windows interrupt a capture when some other app starts or stops playing?
/// Records a steady tone three ways at once while a second app comes and goes.
fn churn_test() -> Outcome {
    println!("[4] a second app starts and stops while a steady tone is captured");
    let tone = Killed(win::me(&["tone", "on", "16"]).spawn()?);
    let idle = Killed(win::me(&["idle", "16"]).spawn()?); // excluded; makes no sound
    thread::sleep(Duration::from_millis(500));
    let begin = std::time::Instant::now();
    let record =
        |name: &'static str, client: fn(u32) -> windows_core::Result<IAudioClient>, pid| {
            thread::spawn(move || -> Result<(), String> {
                win::init_com().map_err(|e| e.to_string())?;
                let client = client(pid).map_err(|e| e.to_string())?;
                let started = begin.elapsed().as_secs_f64();
                let x = left(&client, 12.0).map_err(|e| e.to_string())?;
                let gaps: Vec<String> = dropouts(&x)
                    .iter()
                    .map(|(at, ms)| format!("{:.2} s ({ms:.1} ms)", at + started))
                    .collect();
                println!("{name}: gaps at {}", gaps.join(", "));
                Ok(())
            })
        };
    let threads = [
        record(
            "exclude mode ",
            |p| win::activate(p, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
            idle.0.id(),
        ),
        record(
            "include mode ",
            |p| win::activate(p, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
            tone.0.id(),
        ),
        record("ordinary     ", |_| win::endpoint_loopback(), 0),
    ];
    for wait in [3.0, 2.0] {
        thread::sleep(Duration::from_secs_f64(wait));
        let from = begin.elapsed().as_secs_f64();
        let status = win::me(&["tone", "other", "2"]).status()?;
        println!(
            "second app ran {from:.2} to {:.2} s ({status})",
            begin.elapsed().as_secs_f64()
        );
    }
    for t in threads {
        t.join().expect("recorder panicked")?;
    }
    Ok(())
}

/// Start time (s) and length (ms) of every stretch of silence of 0.5 ms or more.
fn dropouts(x: &[f32]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut run = 0;
    for (i, s) in x.iter().chain([&1.0]).enumerate() {
        if *s == 0.0 {
            run += 1;
        } else {
            if run >= 24 {
                out.push(((i - run) as f64 / 48_000.0, run as f64 / 48.0));
            }
            run = 0;
        }
    }
    out
}

/// `commands`: use the real send and listen commands instead of the combined app stand-in.
fn tone_test(secs: f64, commands: bool) -> Outcome {
    println!("[1] steady tone for {secs} s: is the streamed copy present and unbroken?");
    let run = (secs + 3.0).to_string();
    let (tone, aria) = if commands {
        let listener = win::me(&["listen", &run, "127.0.0.1"]).spawn()?;
        thread::sleep(Duration::from_millis(300));
        // The sender's process tree contains the test tone, and nothing else audible.
        (win::me(&["send", "127.0.0.1", &run]).spawn()?, listener)
    } else {
        let tone = win::me(&["tone", "on", &(secs + 5.0).to_string()]).spawn()?;
        (tone, win::me(&["loop", &run]).spawn()?)
    };
    let (tone, mut aria) = (Killed(tone), Killed(aria));
    thread::sleep(Duration::from_millis(1500));
    // Record each process on its own, so a stuttering source or another app's sound
    // is not mistaken for a fault in Aria.
    let record = |pid: u32| {
        thread::spawn(move || -> Result<Vec<f32>, String> {
            win::init_com().map_err(|e| e.to_string())?;
            win::activate(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
                .map_err(|e| e.to_string())
                .and_then(|c| left(&c, secs).map_err(|e| e.to_string()))
                // A new recording starts with about 30 ms of silence.
                .map(|mut x| x.split_off(9600))
        })
    };
    let (source, copy) = (record(tone.0.id()), record(aria.0.id()));
    let source = source.join().expect("recorder panicked")?;
    let copy = copy.join().expect("recorder panicked")?;
    let ok = aria.0.wait()?.success();
    let mut clean = [false; 2];
    for (i, (name, x)) in [("source", &source), ("copy", &copy)].iter().enumerate() {
        let gaps = dropouts(x);
        let lost: f64 = gaps.iter().map(|g| g.1).sum();
        println!(
            "{name}: {:.1} dB, {} gaps totalling {lost:.0} ms in {:.1} s",
            win::level(x, OTHER_HZ),
            gaps.len(),
            x.len() as f64 / 48_000.0
        );
        for (at, ms) in &gaps {
            println!("  gap at {at:.2} s for {ms:.1} ms");
        }
        clean[i] = gaps.is_empty() && x.len() as f64 > (secs - 1.0) * 48_000.0;
    }
    let verdict = match clean {
        [true, true] if ok => "PASS",
        [false, _] => "INVALID: the test tone itself stuttered",
        _ => "FAIL",
    };
    println!("=> {verdict}\n");
    Ok(())
}

/// Known noise streams without a break while Aria keeps starting and stopping listening.
/// The stream must match the source exactly, and playback must appear only while listening.
fn toggle_test() -> Outcome {
    println!("[5] streaming while listening is switched on and off");
    let source = Killed(win::me(&["tone", "noise", "14"]).spawn()?);
    thread::sleep(Duration::from_millis(500));
    let mut aria = Killed(win::me(&["loop", "10.5", "toggle"]).spawn()?);
    thread::sleep(Duration::from_millis(200));
    let client = win::activate(
        aria.0.id(),
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )?;
    let played = left(&client, 10.0)?;
    let ok = aria.0.wait()?.success();
    drop(source);
    let mut heard_ok = true;
    let periods = sounding(&played);
    for &(from, to) in &periods {
        // Playback also repeats any Windows gap that was in the stream.
        let verdict = match roles::compare(&played[from..to]) {
            Ok(f) if f.is_empty() => "matches the source".into(),
            Ok(f) if f.iter().all(|f| f.is_windows_gap()) => "matches, with a Windows gap".into(),
            Ok(f) => {
                heard_ok = false;
                f.iter()
                    .map(|f| format!("FAULT {f}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
            Err(e) => {
                heard_ok = false;
                e
            }
        };
        println!(
            "Aria played {:.2} to {:.2} s: {verdict}",
            from as f64 / 48_000.0,
            to as f64 / 48_000.0
        );
    }
    let pass = ok && heard_ok && periods.len() == 4;
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

/// Stretches of sound separated by at least 0.3 s of silence, as sample ranges.
fn sounding(x: &[f32]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, _) in x.iter().enumerate().filter(|(_, s)| **s != 0.0) {
        match out.last_mut() {
            Some(last) if i - last.1 < 14_400 => last.1 = i + 1,
            _ => out.push((i, i + 1)),
        }
    }
    out
}

/// Runs the real `send` and `listen` commands while an unrelated app plays 1 kHz.
fn privacy_test() -> Outcome {
    println!("[3] send/listen commands: does another app's sound stay out of the stream?");
    let other = Killed(win::me(&["tone", "other", "9"]).spawn()?);
    let mut listener = Killed(win::me(&["listen", "7", "127.0.0.1"]).spawn()?);
    thread::sleep(Duration::from_millis(300));
    let mut sender = Killed(win::me(&["send", "127.0.0.1", "6"]).spawn()?);
    thread::sleep(Duration::from_millis(1200));
    // Record only what the listener plays, and separately prove the other app was audible.
    let client = win::activate(
        listener.0.id(),
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )?;
    let heard = left(&client, 2.0)?.split_off(9600);
    let client = win::activate(
        other.0.id(),
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )?;
    let control = left(&client, 1.5)?.split_off(9600);
    let ok = sender.0.wait()?.success() & listener.0.wait()?.success();
    let tone = win::level(&heard, OTHER_HZ);
    let leak = win::level(&heard, win::OWN_HZ);
    let played = win::level(&control, win::OWN_HZ);
    println!(
        "listener plays: test tone {tone:.1} dB, other app {leak:.1} dB (it was playing at {played:.1} dB)"
    );
    let pass = ok && (tone - TONE_DBFS).abs() < 0.5 && leak < win::ABSENT_DBFS && played > -41.0;
    println!("=> {}", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

fn burst_test() -> Outcome {
    println!("[2] noise bursts: delay of the copy, and does it echo?");
    let bursts = Killed(win::me(&["tone", "bursts", "13"]).spawn()?);
    let mut aria = Killed(win::me(&["loop", "11"]).spawn()?);
    thread::sleep(Duration::from_millis(1500));
    // Ordinary loopback records the original and Aria's copy together on one clock.
    let client = win::endpoint_loopback()?;
    let x = left(&client, 8.5)?;
    let ok = aria.0.wait()?.success();
    drop(bursts);
    let (copies, foreign) = find_copies(&x);
    println!("chunks of sound that are not the test signal: {foreign}");
    let mut delays: Vec<f64> = copies.iter().map(|c| c.0).collect();
    delays.sort_by(f64::total_cmp);
    if delays.is_empty() {
        println!("=> FAIL: no bursts recorded");
        return Ok(());
    }
    let strength = copies.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
    let echo = copies.iter().map(|c| c.2).fold(0.0, f64::max);
    println!(
        "bursts={} delay median={:.1} ms min={:.1} max={:.1} | weakest copy={strength:.2} strongest second echo={echo:.4}",
        delays.len(),
        delays[delays.len() / 2],
        delays[0],
        delays[delays.len() - 1]
    );
    let clean = ok && copies.len() >= 15 && strength > 0.9 && echo < 0.01;
    let verdict = match (foreign, clean) {
        (0, true) => "PASS",
        (0, false) => "FAIL",
        _ => "INVALID: other sound was recorded; run again with nothing else playing",
    };
    println!("=> {verdict}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounding_splits_on_long_silence_only() {
        let mut x = vec![0.0; 96_000];
        x[1000..2000].fill(0.1);
        x[3000..4000].fill(0.1);
        x[50_000..60_000].fill(0.1);
        assert_eq!(sounding(&x), vec![(1000, 4000), (50_000, 60_000)]);
    }

    #[test]
    fn finds_dropouts_but_not_zero_crossings() {
        let mut x = vec![0.5; 48_000];
        x[100] = 0.0;
        x[24_000..24_480].fill(0.0);
        x[47_952..].fill(0.0);
        assert_eq!(dropouts(&x), vec![(0.5, 10.0), (0.999, 1.0)]);
    }

    #[test]
    fn finds_delay_and_second_echo() {
        let mut x = vec![0.0; 96_000];
        for (i, s) in win::burst().enumerate() {
            x[1000 + i] += s;
            x[1000 + 2400 + i] += s;
            x[1000 + 4800 + i] += s * 0.5;
        }
        x[40_000..40_100].fill(0.02); // another app
        let (c, foreign) = find_copies(&x);
        assert_eq!((c.len(), foreign), (1, 1));
        assert!((c[0].0 - 50.0).abs() < 0.05, "{c:?}");
        assert!(
            (c[0].1 - 1.0).abs() < 0.01 && (c[0].2 - 0.5).abs() < 0.01,
            "{c:?}"
        );
    }
}
