//! Windows sender and the single-PC streaming measurement.

use std::error::Error;
use std::io::Write;
use std::process::Child;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use aria_core::{FRAMES, SAMPLES};
use aria_net::connection::Identity;
use aria_net::link::{self, Heard, Reply, Server, Status, Transmitter};
use aria_net::pairing::{self, Door, EXPIRY, Pending, request};
use aria_platform::store::{Paired, Store};
use windows::Win32::Media::Audio::IAudioClient;
use windows::Win32::Media::Audio::{
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
};

use aria_engine::sender::Sender;

use crate::keys::{self, PROFILE};
use crate::listen;
use crate::roles;
use crate::win::{self, Killed, OTHER_HZ, TONE_DBFS};
use aria_platform::capture::{self, Role, Speaker};

type Outcome = Result<(), Box<dyn Error>>;

/// Opens a link to a paired computer, by name or address.
pub fn connect(who: &str) -> Result<Transmitter, Box<dyn Error>> {
    let identity = Arc::new(keys::store()?.identity()?);
    let expected = keys::may_answer(who)?;
    let mut link = Err(aria_net::Error::TimedOut);
    for place in keys::locate(who)? {
        link = Transmitter::start(place, identity.clone(), expected.clone());
        if link.is_ok() {
            break;
        }
    }
    Ok(link.map_err(|e| format!("could not send to {who}: {e}"))?)
}

/// Sends only the test-tone child process, never the user's other sound. For that, see `share`.
pub fn send_test_tone(who: &str, secs: f64, high: bool) -> Outcome {
    println!("looking for {who}");
    let link = connect(who)?;
    let (name, hz) = if high {
        ("other", win::OWN_HZ)
    } else {
        ("on", OTHER_HZ)
    };
    let tone = Killed(win::me(&["tone", name, &(secs + 2.0).to_string()]).spawn()?);
    println!(
        "sending a {hz} Hz test tone to {}, encrypted, for {secs} s",
        keys::name_of(link.peer())
    );
    let client = win::activate(
        tone.0.id(),
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )?;
    let mut sender = Sender::new(link);
    let mut ended = None;
    let gaps = win::capture_while(&client, secs, |samples| {
        sender.push(samples);
        match sender.link.status() {
            Some(Status::Lost) => println!("contact lost; trying to restore it"),
            Some(Status::Back) => println!("contact restored"),
            Some(Status::Ended(e)) => ended = Some(e),
            None => {}
        }
        ended.is_none()
    })?;
    sender.report();
    println!("capture gaps={gaps}");
    match ended {
        None => Ok(()),
        Some(aria_net::Error::Closed) => {
            println!("the other computer stopped listening");
            Ok(())
        }
        Some(e) => Err(e.into()),
    }
}

/// Stand-in for the real app: one process that sends all sound except its own, over 127.0.0.1
/// only, and plays what it receives while listening. If self-exclusion failed, it would capture
/// its own playback and echo forever.
///
/// `toggle`: start and stop listening every `TOGGLE`, and check the stream against known noise.
pub fn loop_role(secs: f64, toggle: bool) -> Outcome {
    let (hearing, heard) = (Identity::generate()?, Arc::new(Identity::generate()?));
    let allowed = *heard.public();
    let here = std::net::Ipv4Addr::LOCALHOST.into();
    let server = Server::open(here, 0, Arc::new(hearing), move |k| *k == allowed)?;
    let address = server.address();
    let role = Arc::new(Role::default());
    let shared = role.clone();
    let listener = thread::spawn(move || {
        listen_by_role(server, secs, toggle, &shared).map_err(|e| e.to_string())
    });
    let mut sender = Sender::new(Transmitter::start(address, heard, |_| true)?);
    let sent = std::cell::Cell::new(0);
    let mut switches = Vec::new();
    let start = Instant::now();
    capture::capture(
        &role,
        || start.elapsed().as_secs_f64() < secs,
        |samples| {
            sender.push(samples);
            sent.set(sender.blocks);
        },
        |event| {
            if let capture::Event::Switched { excluding, .. } = event {
                switches.push((sent.get() as f64 * 0.005, excluding));
            }
        },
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
    mut server: Server,
    secs: f64,
    toggle: bool,
    role: &Role,
) -> Result<Vec<f32>, Box<dyn Error>> {
    let start = Instant::now();
    let mut received = Vec::new();
    let mut speaker = Speaker::default();
    let got = listen::receive(
        &mut server,
        || start.elapsed().as_secs_f64() < secs,
        |_| "itself".into(),
        |_, packet| {
            let periods = start.elapsed().as_millis() / TOGGLE.as_millis();
            speaker.update(role, !toggle || periods % 2 == 1)?;
            if let Some(packet) = packet {
                if let Some(p) = &mut speaker.output.player {
                    p.push(&packet);
                }
                if toggle {
                    received.extend(packet.audio.iter().step_by(2));
                }
            }
            Ok(())
        },
    )?;
    speaker.update(role, false)?;
    if got == 0 {
        return Err(listen::NOTHING.into());
    }
    if speaker.output.interrupted {
        return Err("playback was interrupted".into());
    }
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
        // Drift correction shifts sound by fractions of a sample, which weakens the match but not
        // the sound, so take the strength from the energy where the match was found.
        let copy: f64 = x[i + lag - 8..i + lag + burst + 8]
            .iter()
            .map(|s| (*s as f64).powi(2))
            .sum();
        let strength = if peak / energy > 0.5 {
            (copy / energy).sqrt()
        } else {
            0.0
        };
        out.push((lag as f64 / 48.0, strength, near / energy));
        i += 48 * (win::BURST_PERIOD_MS - 50);
    }
    (out, foreign)
}

/// Three sets of throwaway keys for the real `send` and `listen` commands, erased afterwards.
/// The first is the listener, paired with the other two.
struct TestKeys([Store; 3]);

const TEST_KEYS: [&str; 3] = ["test listener", "test sender 1", "test sender 2"];

impl TestKeys {
    fn new() -> Result<Self, Box<dyn Error>> {
        let open = |i: usize| Store::open(TEST_KEYS[i]);
        let keys = Self([open(0)?, open(1)?, open(2)?]);
        for s in &keys.0 {
            s.erase()?; // left over if an earlier run was killed
        }
        let public =
            |i: usize| -> Result<_, Box<dyn Error>> { Ok(*keys.0[i].identity()?.public()) };
        for i in [1, 2] {
            keys.0[0].remember(Paired::new(public(i)?, TEST_KEYS[i]))?;
            keys.0[i].remember(Paired::new(public(0)?, TEST_KEYS[0]))?;
        }
        Ok(keys)
    }

    fn command(&self, who: usize, args: &[&str]) -> std::io::Result<Child> {
        win::me(args).env(PROFILE, TEST_KEYS[who]).spawn()
    }
}

impl Drop for TestKeys {
    fn drop(&mut self) {
        for s in &self.0 {
            if let Err(e) = s.erase() {
                eprintln!("could not remove test keys: {e}");
            }
        }
    }
}

/// `only` runs a single test, "tone", "bursts", "toggle", "privacy", "soak", "churn", "settled", "mix", "share", "both", "app", "pair" or "idle".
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
        burst_test(8.5)?;
    }
    if only == Some("settled") {
        burst_test(50.0)?;
    }
    if wanted("toggle") {
        toggle_test()?;
    }
    if wanted("privacy") {
        privacy_test()?;
    }
    if wanted("mix") {
        mix_test()?;
    }
    if wanted("share") {
        share_test()?;
    }
    if wanted("both") {
        both_test()?;
    }
    if wanted("app") {
        app_test()?;
    }
    if wanted("pair") {
        pair_test()?;
    }
    if only == Some("idle") {
        idle_test()?;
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

/// Median level of the test tone over 0.1 s pieces. Drift correction varies the pitch by a few
/// hundredths of a percent, which would smear a single long measurement.
fn steady_level(x: &[f32], hz: f64) -> f64 {
    let mut levels: Vec<f64> = x
        .as_chunks::<4800>()
        .0
        .iter()
        .map(|c| win::level(c, hz))
        .collect();
    levels.sort_by(f64::total_cmp);
    levels.get(levels.len() / 2).copied().unwrap_or(-200.0)
}

/// `commands`: use the real send and listen commands instead of the combined app stand-in.
fn tone_test(secs: f64, commands: bool) -> Outcome {
    println!("[1] steady tone for {secs} s: is the streamed copy present and unbroken?");
    let run = (secs + 3.0).to_string();
    let keys = TestKeys::new()?;
    let (tone, aria) = if commands {
        let listener = keys.command(0, &["listen", &run, "127.0.0.1"])?;
        thread::sleep(Duration::from_millis(300));
        // The sender's process tree contains the test tone, and nothing else audible.
        (keys.command(1, &["send", "127.0.0.1", &run])?, listener)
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
            steady_level(x, OTHER_HZ),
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
        // Drift correction resamples what is played, so it cannot match the source exactly as the
        // stream must. Look for silences; `loop` itself fails if the player altered anything.
        let gaps = dropouts(&played[from..to]);
        // Playback also repeats any Windows gap that was in the stream.
        let windows = gaps.iter().all(|(_, ms)| (ms - 31.3).abs() < 1.5);
        heard_ok &= windows;
        let verdict = match (gaps.is_empty(), windows) {
            (true, _) => "unbroken".into(),
            (_, true) => "unbroken, apart from a Windows gap".into(),
            _ => format!("FAULT: silences at (s, ms) {gaps:.1?}"),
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
    let keys = TestKeys::new()?;
    let other = Killed(win::me(&["tone", "other", "9"]).spawn()?);
    let mut listener = Killed(keys.command(0, &["listen", "7", "127.0.0.1"])?);
    thread::sleep(Duration::from_millis(300));
    let mut sender = Killed(keys.command(1, &["send", "127.0.0.1", "6"])?);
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

/// Two real senders to one listener. The second starts later and leaves early, and the first
/// must play on undisturbed.
fn mix_test() -> Outcome {
    println!("[6] two senders at once: are both heard, and does one leave the other alone?");
    let keys = TestKeys::new()?;
    let mut listener = Killed(keys.command(0, &["listen", "11", "127.0.0.1"])?);
    thread::sleep(Duration::from_millis(300));
    let mut first = Killed(keys.command(1, &["send", "127.0.0.1", "11"])?);
    thread::sleep(Duration::from_millis(1200));
    let pid = listener.0.id();
    let recorder = thread::spawn(move || -> Result<Vec<f32>, String> {
        win::init_com().map_err(|e| e.to_string())?;
        win::activate(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
            .map_err(|e| e.to_string())
            .and_then(|c| left(&c, 8.5).map_err(|e| e.to_string()))
            .map(|mut x| x.split_off(9600))
    });
    thread::sleep(Duration::from_millis(1500));
    let mut second = Killed(keys.command(2, &["send", "127.0.0.1", "3", "high"])?);
    let x = recorder.join().expect("recorder panicked")?;
    let ok = second.0.wait()?.success() & listener.0.wait()?.success() & first.0.wait()?.success();
    let part = |from: f64, to: f64| &x[(from * 48e3) as usize..(to * 48e3) as usize];
    let mut pass = ok;
    // Seconds into the recording; the second sender plays from about 1.6 to 4.7 s.
    for (name, from, to, high) in [
        ("before", 0.2, 1.0, false),
        ("during", 2.5, 4.0, true),
        ("after", 5.5, 8.0, false),
    ] {
        let x = part(from, to);
        let levels = [OTHER_HZ, win::OWN_HZ].map(|hz| steady_level(x, hz));
        println!(
            "{name}: first {:.1} dB, second {:.1} dB",
            levels[0], levels[1]
        );
        pass &= (levels[0] - TONE_DBFS).abs() < 0.5;
        pass &= if high {
            (levels[1] - TONE_DBFS).abs() < 0.5
        } else {
            levels[1] < win::ABSENT_DBFS
        };
    }
    let gaps = dropouts(&x);
    // The level of the first tone in every 0.1 s, throughout the second one's coming and going.
    let steady = x
        .as_chunks::<4800>()
        .0
        .iter()
        .map(|c| win::level(c, OTHER_HZ))
        .fold((0.0f64, -200.0f64), |r, l| (r.0.min(l), r.1.max(l)));
    println!(
        "first sender throughout: {:.1} to {:.1} dB, {} gaps",
        steady.0,
        steady.1,
        gaps.len()
    );
    pass &= gaps.is_empty() && steady.1 - steady.0 < 0.5;
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

/// Runs the real `both` command. This test is the other computer: it sends a 1 kHz tone that is
/// played here, and checks that the tone does not come back in what is shared.
fn both_test() -> Outcome {
    println!("[9] both: does sound from the other computer stay out of what is shared?");
    println!("    (sound from your other apps makes this test fail)");
    const SECS: f64 = 25.0;
    let keys = TestKeys::new()?;
    let aria = *keys.0[0].identity()?.public();
    let me = Arc::new(keys.0[1].identity()?);
    let here = std::net::Ipv4Addr::new(127, 0, 0, 2);
    // `both` starts first here, so it also has to wait for this.
    let mut child = win::me(&["both", "127.0.0.2", &SECS.to_string(), "127.0.0.1"])
        .env(PROFILE, TEST_KEYS[0])
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("no input")?;
    let mut child = Killed(child);
    let pid = child.0.id();
    thread::sleep(Duration::from_millis(1500));
    let mut server = Server::open(here.into(), crate::PORT, me.clone(), move |k| *k == aria)?;

    let start = Instant::now();
    let now = move || start.elapsed().as_secs_f64();
    let until = move |t: f64| thread::sleep(Duration::from_secs_f64((t - now()).max(0.0)));
    // Connected from the start, but the tone only from 7 to 14 s.
    let sending = thread::spawn(move || -> Result<(), String> {
        let address = (std::net::Ipv4Addr::LOCALHOST, crate::PORT).into();
        until(6.5);
        let link = Transmitter::start(address, me, |_| true).map_err(|e| e.to_string())?;
        let mut sender = Sender::new(link);
        let step = std::f64::consts::TAU * win::OWN_HZ / 48_000.0;
        for block in 0..1600 {
            until(7.0 + block as f64 * 0.005);
            let sample = |n: usize| (0.01 * (step * (block * FRAMES + n) as f64).sin()) as f32;
            let mut audio: Vec<f32> = (0..SAMPLES).map(|i| sample(i / 2)).collect();
            if block >= 1400 {
                audio.fill(0.0); // sound that ends, not a sender that vanishes
            }
            sender.push(&audio);
        }
        Ok(())
    });
    // What Aria plays, recorded apart from everything else.
    let recorder = thread::spawn(move || -> Result<Vec<f32>, String> {
        win::init_com().map_err(|e| e.to_string())?;
        until(4.0);
        win::activate(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
            .map_err(|e| e.to_string())
            .and_then(|c| left(&c, 12.0).map_err(|e| e.to_string()))
    });
    // The user's own sound: before and during the tone, then from the middle of it until
    // after capture has gone back to ordinary loopback.
    let mut noises = [(4.0, "6"), (12.0, "14.5")].into_iter().peekable();
    let mut playing = Vec::new();
    let (mut heard, mut answered, mut before) = (Vec::<f32>::new(), false, 0);
    let (mut next, mut lost, mut late) = (0, 0, (f64::MAX, f64::MIN));
    while child.0.try_wait()?.is_none() && now() < SECS + 15.0 {
        if !answered && now() > 2.0 {
            writeln!(stdin, "yes")?;
            answered = true;
        }
        if let Some((_, secs)) = noises.next_if(|(at, _)| now() >= *at) {
            playing.push(Killed(win::me(&["tone", "noise", secs]).spawn()?));
        }
        if let Heard::Audio { packet, .. } = server.receive() {
            before += !answered as usize;
            lost += packet.seq.saturating_sub(next);
            next = packet.seq + 1;
            // When the sound arrived against its place in the stream: must stay the same.
            let lag = now() - packet.position as f64 / 48_000.0;
            late = (late.0.min(lag), late.1.max(lag));
            heard.resize(packet.position as usize, 0.0);
            heard.extend(packet.audio.iter().step_by(2).map(|s| *s as f32 / 32768.0));
        }
    }
    let ok = child.0.try_wait()?.is_some_and(|s| s.success());
    sending.join().expect("sender panicked")?;
    let played = recorder.join().expect("recorder panicked")?;

    let loud = sounding(&played);
    let tone = loud.first().map_or(-200.0, |(from, to)| {
        steady_level(&played[from + 9600..to - 9600], win::OWN_HZ)
    });
    let gaps = loud.first().map(|(from, to)| dropouts(&played[*from..*to]));
    let gaps = gaps.unwrap_or_default();
    let load = win::cpu_secs(&child.0)? / SECS * 100.0;
    println!("processor load {load:.2}% of one core, both ways");
    println!(
        "Aria played the other computer's tone at {tone:.1} dB, {} gaps",
        gaps.len()
    );
    let mut pass = ok
        && before == 0
        && lost == 0
        && loud.len() == 1
        && gaps.is_empty()
        && (tone + 40.0).abs() < 0.5;
    println!(
        "shared: {before} packets before the yes, {lost} lost, place in time held within {:.0} ms",
        (late.1 - late.0) * 1e3
    );
    pass &= late.1 - late.0 < 0.1;
    let own = sounding(&heard);
    pass &= own.len() == 2;
    for (from, to) in own {
        let x = &heard[from..to];
        let echo = win::level(x, win::OWN_HZ);
        println!(
            "  own sound {:.2} to {:.2} s, the tone in it {echo:.1} dB",
            from as f64 / 48e3,
            to as f64 / 48e3
        );
        for f in roles::compare(x)? {
            pass &= f.is_windows_gap();
            println!("    {f}");
        }
    }
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

/// Calls a listener and sends a 1 kHz tone until it has had enough.
fn send_tone(to: std::net::SocketAddr, me: Arc<Identity>) -> Result<(), String> {
    let link = Transmitter::start(to, me, |_| true).map_err(|e| e.to_string())?;
    let (mut sender, begin) = (Sender::new(link), Instant::now());
    let step = std::f64::consts::TAU * win::OWN_HZ / 48_000.0;
    for block in 0.. {
        let due = Duration::from_millis(5) * block as u32;
        thread::sleep(due.saturating_sub(begin.elapsed()));
        if let Some(Status::Ended(_)) = sender.link.status() {
            break;
        }
        let sample = |n: usize| (0.01 * (step * (block * FRAMES + n) as f64).sin()) as f32;
        let audio: Vec<f32> = (0..SAMPLES).map(|i| sample(i / 2)).collect();
        sender.push(&audio);
    }
    Ok(())
}

/// The other computer for `tests/window.mjs`, on port 47,805 of this one, with throwaway keys.
/// The app is on 47,804, so that the user's own copy can keep running.
/// Lets the app hear a tone, and obeys what is typed until the input ends:
/// "ask" to hear the app, "door" to be paired with, "call" to pair with the app, "match" or "no"
/// about the digits, "undecided" to let the app wait for Allow from now on, "peek" to hang up once the digits could be known.
pub fn peer() -> Outcome {
    let keys = TestKeys::new()?;
    let app = *keys.0[0].identity()?.public();
    let me = Arc::new(keys.0[1].identity()?);
    let here = std::net::Ipv4Addr::LOCALHOST;
    let (own, to) = (crate::PORT + 5, (here, crate::PORT + 4).into());
    let door = Door::new(TEST_KEYS[1]);
    let known = move |k: &aria_net::PublicKey| *k == app;
    let mut server = Server::with_door(here.into(), own, me.clone(), known, door.clone())?;
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (ending, asker) = (done.clone(), me.clone());
    let undecided = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wait = undecided.clone();
    let (compare, comparing) = std::sync::mpsc::channel::<Pending>();
    let called = compare.clone();
    thread::spawn(move || {
        let show = |p: Pending| {
            println!("digits {}", p.digits());
            let _ = called.send(p);
        };
        let dial = || std::net::TcpStream::connect(to).map_err(aria_net::Error::from);
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match line.as_str() {
                "ask" => println!("asked: {:?}", link::ask(to, &asker, |k| *k == app, own)),
                "door" => door.open(),
                "undecided" => wait.store(true, std::sync::atomic::Ordering::SeqCst),
                "call" => match dial().and_then(|s| request(s, &asker, TEST_KEYS[1], EXPIRY)) {
                    Ok(p) => show(p),
                    Err(e) => println!("called: {e:?}"),
                },
                "peek" => {
                    let saw = dial().and_then(|s| pairing::peek(s, &asker, true));
                    println!("peeked: {}", saw.unwrap_or(false));
                }
                "match" | "no" => {
                    if let Ok(p) = comparing.recv() {
                        let result = p.answer(line == "match").map(|k| k == app);
                        println!("paired: {result:?}");
                    }
                }
                _ => println!("what?"),
            }
        }
        ending.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    println!("ready");
    while !done.load(std::sync::atomic::Ordering::SeqCst) {
        match server.receive() {
            Heard::Asked { answer, .. } => {
                println!("the app wants to hear this");
                if undecided.load(std::sync::atomic::Ordering::SeqCst) {
                    answer.give(Reply::Waiting);
                    continue;
                }
                answer.give(Reply::Yes);
                let me = me.clone();
                thread::spawn(move || println!("tone ended: {:?}", send_tone(to, me)));
            }
            Heard::Joined { .. } => println!("hearing the app"),
            Heard::Left { .. } => println!("the app stopped"),
            Heard::Pairing(p) => {
                println!("digits {}", p.digits());
                let _ = compare.send(p);
            }
            _ => {}
        }
    }
    Ok(())
}

/// One of two copies of the app's engine, without a window.
struct Aria {
    child: Killed,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    last: String,
}

impl Aria {
    fn start(who: usize, port: u16, other: u16, name: &str) -> Result<Self, Box<dyn Error>> {
        // With a temporary folder of its own, since only one copy may normally run.
        let temp = std::env::temp_dir().join(format!("aria-test-{who}"));
        std::fs::create_dir_all(&temp)?;
        let place = format!("{name}=127.0.0.1:{other}");
        let mut child = win::me(&["run", "127.0.0.1", &port.to_string(), &place])
            .env(PROFILE, TEST_KEYS[who])
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (send, lines) = std::sync::mpsc::channel();
        let stdout = std::io::BufReader::new(stdout.ok_or("no output")?);
        thread::spawn(move || {
            for line in std::io::BufRead::lines(stdout).map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        Ok(Self {
            child: Killed(child),
            stdin: stdin.ok_or("no input")?,
            lines,
            last: String::new(),
        })
    }

    fn say(&mut self, line: &str) -> std::io::Result<()> {
        writeln!(self.stdin, "{line}")
    }

    /// Waits until the engine reports something that contains `words`, and returns it.
    fn until(&mut self, words: &str) -> Result<String, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !self.last.contains(words) {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left);
            self.last = line.map_err(|_| format!("no \"{words}\" after: {}", self.last))?;
        }
        Ok(self.last.clone())
    }
}

/// Between two computers sound goes one way: to the one that was switched on last. Both play at
/// volume 0, or this computer would hear itself.
fn one_way(keys: &TestKeys, both: &mut [Aria; 2], ports: [u16; 2]) -> Outcome {
    let on = || -> Result<Vec<bool>, Box<dyn Error>> {
        let all = keys.0[..2].iter().map(|s| Ok(s.paired()?[0].on));
        all.collect()
    };
    let settles = |wanted: &dyn Fn(&[bool]) -> bool| -> Result<bool, Box<dyn Error>> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if wanted(&on()?) {
                // It must stay that way, too.
                thread::sleep(Duration::from_secs(2));
                return Ok(wanted(&on()?));
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(false)
    };
    // Both switched on, as an earlier version allowed.
    for i in [0, 1] {
        both[i].say("quit")?;
        both[i].until("stopped")?;
        both[i].child.0.wait()?;
        let mut p = keys.0[i].paired()?.remove(0);
        (p.on, p.allowed, p.stopped, p.volume) = (true, true, false, 0);
        keys.0[i].change(&p)?;
    }
    for i in [0, 1] {
        // Once paired, they know each other by the name of this computer.
        let name = keys.0[i].paired()?.remove(0).name;
        both[i] = Aria::start(i, ports[i], ports[1 - i], &name)?;
        both[i].until("; 1 ")?;
    }
    if !settles(&|on| on[0] != on[1])? {
        for a in both.iter_mut() {
            println!("  it said: {:#?}", a.lines.try_iter().collect::<Vec<_>>());
        }
        return Err(format!("both were on, and it did not settle: {:?}", on()?).into());
    }
    println!("  both switched on: only one stays on");
    for i in [0, 1, 0] {
        if on()?[i] {
            continue;
        }
        both[i].say("hear 1")?;
        if !settles(&|on| on[i] && !on[1 - i])? {
            return Err(format!("switching on {i} did not win: {:?}", on()?).into());
        }
        println!("  switching on the other one turns the sound around");
    }
    Ok(())
}

/// Both users pick each other's computer at the same moment, which must still give one pairing.
/// Nothing is played or shared.
fn pair_test() -> Outcome {
    println!("[11] pair: two copies of the app call each other at the same moment");
    let keys = TestKeys::new()?;
    for i in [0, 1] {
        for p in keys.0[i].paired()? {
            keys.0[i].forget(&p.key)?;
        }
    }
    let ports = [crate::PORT + 2, crate::PORT + 3]; // the user's own copy may be running
    let mut both = [
        Aria::start(0, ports[0], ports[1], "other")?,
        Aria::start(1, ports[1], ports[0], "other")?,
    ];
    for round in 1..=5 {
        for a in &mut both {
            a.until("not playing")?;
            a.say("pair")?;
        }
        for a in &mut both {
            a.until("found [\"other\"]")?;
        }
        let start = Instant::now();
        for a in &mut both {
            a.say("connect other")?;
        }
        let mut digits = Vec::new();
        for a in &mut both {
            let line = a.until("Compare")?;
            digits.extend(line.split_whitespace().last().map(String::from));
        }
        let took = start.elapsed().as_secs_f64();
        let same = digits[0] == digits[1] && digits[0].len() == 6;
        println!("  round {round}: same digits: {same}, after {took:.1} s");
        if !same {
            return Err("the digits differ".into());
        }
        for a in &mut both {
            a.say("match")?;
        }
        for a in &mut both {
            a.until("; 1 ")?; // the computer is now listed
        }
        for (i, store) in keys.0[..2].iter().enumerate() {
            let all = store.paired()?;
            let right = all.len() == 1 && all[0].key == *keys.0[1 - i].identity()?.public();
            if !right || all[0].allowed == all[0].on {
                return Err(format!("computer {i} remembered the wrong thing").into());
            }
        }
        // Exactly the one whose call got through hears the other, which has allowed that.
        let on = keys.0[..2].iter().map(|s| Ok(s.paired()?[0].on));
        let on = on.collect::<Result<Vec<bool>, Box<dyn Error>>>()?;
        if on[0] == on[1] {
            return Err(format!("switched on: {on:?}").into());
        }
        if round == 5 {
            // Stopping lasts, also when the one that is heard starts again.
            let heard = on.iter().position(|on| !on).unwrap_or_default();
            both[heard].say("stop 1")?;
            both[heard].say("quit")?;
            both[heard].until("stopped")?;
            both[heard].child.0.wait()?;
            let p = keys.0[heard].paired()?.remove(0);
            if p.allowed || !p.stopped {
                return Err("the stop was not saved".into());
            }
            both[heard] = Aria::start(heard, ports[heard], ports[1 - heard], "other")?;
            both[1 - heard].until("Refused")?;
            println!("  stopping still holds after a restart");
        }
        if round == 5 {
            one_way(&keys, &mut both, ports)?;
        }
        for a in &mut both {
            a.say("forget 1")?;
            a.last.clear();
        }
    }
    for a in &mut both {
        a.say("quit")?;
        a.until("stopped")?;
        a.child.0.wait()?;
    }
    println!("=> PASS\n");
    Ok(())
}

/// Runs the app's engine without a window. This test is the other computer.
fn app_test() -> Outcome {
    println!("[10] app: asking, allowing while its sound plays, stopping, switching off, quitting");
    println!("    (sound from your other apps makes this test fail)");
    let keys = TestKeys::new()?;
    let aria = *keys.0[0].identity()?.public();
    let me = Arc::new(keys.0[1].identity()?);
    // It hears one computer and is heard by another.
    let mut peer = keys.0[0].paired()?.remove(1);
    peer.on = true;
    keys.0[0].change(&peer)?;
    let here = std::net::Ipv4Addr::LOCALHOST;
    let (own, app) = (crate::PORT + 7, (here, crate::PORT + 6).into());
    let mut server = Server::open(here.into(), own, me.clone(), move |k| *k == aria)?;
    let singer = Arc::new(keys.0[2].identity()?);
    let stage = own + 1;
    let mut other = Server::open(here.into(), stage, singer.clone(), move |k| *k == aria)?;
    // The user's own copy may be running.
    let temp = std::env::temp_dir().join("aria-test-app");
    std::fs::create_dir_all(&temp)?;
    let place = format!("{}={here}:{stage}", TEST_KEYS[2]);
    let mut child = win::me(&["run", "127.0.0.1", &(crate::PORT + 6).to_string(), &place])
        .env(PROFILE, TEST_KEYS[0])
        .env("TMP", &temp)
        .env("TEMP", &temp)
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("no input")?;
    let mut child = Killed(child);
    let pid = child.0.id();
    let start = Instant::now();
    let now = move || start.elapsed().as_secs_f64();
    let until = move |t: f64| thread::sleep(Duration::from_secs_f64((t - now()).max(0.0)));

    let recorder = thread::spawn(move || -> Result<Vec<f32>, String> {
        win::init_com().map_err(|e| e.to_string())?;
        until(0.7);
        win::activate(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
            .map_err(|e| e.to_string())
            .and_then(|c| left(&c, 13.0).map_err(|e| e.to_string()))
    });
    // Asks to be allowed to hear it, at these times.
    let asker = me.clone();
    let asking = thread::spawn(move || {
        [3.0, 4.0, 5.0, 10.0].map(|t| {
            until(t);
            link::ask(app, &asker, |k| *k == aria, own).ok()
        })
    });
    // It wants to hear the singer: call it and send a tone until it has had enough.
    let tone = thread::spawn(move || {
        while now() < 10.0 {
            if let Heard::Asked { answer, .. } = other.receive() {
                answer.give(Reply::Yes);
                return Some(send_tone(app, singer).map(|()| now()));
            }
        }
        None
    });
    let mut noise = None;
    let mut typed = [
        (4.5, "allow 1"),
        (9.0, "stop 1"),
        (12.0, "mute 2"),
        (13.5, "quit"),
    ]
    .into_iter()
    .peekable();
    let (mut heard, mut first, mut last) = (Vec::<f32>::new(), None, 0.0);
    while child.0.try_wait()?.is_none() && now() < 25.0 {
        if noise.is_none() && now() > 2.5 {
            noise = Some(Killed(win::me(&["tone", "noise", "9"]).spawn()?));
        }
        if let Some((_, words)) = typed.next_if(|(at, _)| now() >= *at) {
            writeln!(stdin, "{words}")?;
        }
        if let Heard::Audio { packet, .. } = server.receive() {
            first.get_or_insert(now());
            last = now();
            heard.resize(packet.position as usize, 0.0);
            heard.extend(packet.audio.iter().step_by(2).map(|s| *s as f32 / 32768.0));
        }
    }
    let quit = now();
    let ok = child.0.try_wait()?.is_some_and(|s| s.success());
    let load = win::cpu_secs(&child.0)? / quit * 100.0;
    let answers = asking.join().expect("asking panicked");
    let told = tone.join().expect("tone panicked");
    let told = told.ok_or("it never asked to hear the other computer")??;
    let played = recorder.join().expect("recorder panicked")?;
    let loud = sounding(&played);
    let (from, to) = *loud.first().ok_or("it played nothing")?;
    let level = steady_level(&played[from + 9600..to - 9600], win::OWN_HZ);
    let gaps = dropouts(&played[from..to]).len();
    println!("answers to asking: {answers:?}");
    println!(
        "it played the tone at {level:.1} dB for {:.1} s, {gaps} gaps",
        (to - from) as f64 / 48e3
    );
    println!(
        "its sound came from {:.1} to {last:.1} s; switched off at 12.0 s, told so at {told:.1} s; \
         quit at 13.5 s, gone at {quit:.1} s; processor load {load:.2}% of one core",
        first.unwrap_or(0.0)
    );
    let faults = roles::compare(&heard)?;
    let begin = win::level(&heard[..4800], win::OWN_HZ);
    let whole = win::level(&heard, win::OWN_HZ);
    println!(
        "the tone in its sound: {whole:.1} dB, in the first 0.1 s {begin:.1} dB; {} faults",
        faults.len()
    );
    let waiting = Some(Reply::Waiting);
    let mut pass = ok && answers == [waiting, waiting, Some(Reply::Yes), Some(Reply::No)];
    pass &= loud.len() == 1 && gaps == 0 && (level - TONE_DBFS).abs() < 0.5;
    pass &= first.is_some_and(|t| t > 4.5) && last < 9.5 && told < 13.0 && quit < 14.5;
    pass &= begin < -60.0 && faults.iter().all(|f| f.is_windows_gap());
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

/// Shares while nothing plays, for longer than a silent link would be given up.
fn idle_test() -> Outcome {
    const SECS: f64 = 25.0;
    println!("[8] share: {SECS} s with nothing playing (keep other apps silent)");
    let keys = TestKeys::new()?;
    let sender = *keys.0[1].identity()?.public();
    let here = std::net::Ipv4Addr::LOCALHOST.into();
    let identity = Arc::new(keys.0[0].identity()?);
    let mut server = Server::open(here, crate::PORT, identity, move |k| *k == sender)?;
    let mut share = win::me(&["share", "127.0.0.1", &SECS.to_string()])
        .env(PROFILE, TEST_KEYS[1])
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    writeln!(share.stdin.take().ok_or("no input")?, "yes")?;
    let mut share = Killed(share);
    let (mut packets, mut left_at) = (0, None);
    let start = Instant::now();
    while share.0.try_wait()?.is_none() {
        match server.receive() {
            Heard::Audio { .. } => packets += 1,
            Heard::Left { .. } => left_at = left_at.or(Some(start.elapsed().as_secs_f64())),
            _ => {}
        }
    }
    let ok = share.0.wait()?.success();
    let load = win::cpu_secs(&share.0)? / SECS * 100.0;
    println!("{packets} packets, processor load {load:.2}% of one core, start included");
    let stayed = left_at.is_none_or(|t| t > SECS - 1.0);
    let pass = ok && stayed && packets <= 110;
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

fn share_test() -> Outcome {
    println!("[7] share: nothing without a yes, then all sound exactly, but no long silence");
    println!("    (sound from your other apps makes this test fail)");
    let keys = TestKeys::new()?;
    let sender = *keys.0[1].identity()?.public();
    let here = std::net::Ipv4Addr::LOCALHOST.into();
    let identity = Arc::new(keys.0[0].identity()?);
    // Receives without playing: playing it on this same PC would echo.
    let mut server = Server::open(here, crate::PORT, identity, move |k| *k == sender)?;
    let mut share = |answer: &str, secs: f64, noise: bool| -> Result<_, Box<dyn Error>> {
        let mut child = win::me(&["share", "127.0.0.1", &secs.to_string()])
            .env(PROFILE, TEST_KEYS[1])
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("no input")?;
        let mut child = Killed(child);
        let start = Instant::now();
        let (mut before, mut heard, mut answered) = (0, Vec::<f32>::new(), false);
        let mut packets = 0;
        let (mut source, mut next, mut lost) = (None, 0, 0);
        while start.elapsed().as_secs_f64() < secs + 2.0 {
            if !answered && start.elapsed().as_secs_f64() > 1.0 {
                writeln!(stdin, "{answer}")?;
                answered = true;
            }
            if noise && source.is_none() && start.elapsed().as_secs_f64() > 3.0 {
                source = Some(Killed(win::me(&["tone", "noise", "3"]).spawn()?));
            }
            if let Heard::Audio { packet, .. } = server.receive() {
                before += !answered as usize;
                lost += packet.seq.saturating_sub(next);
                next = packet.seq + 1;
                packets += 1;
                // Leaves silence where nothing was sent.
                heard.resize(packet.position as usize, 0.0);
                heard.extend(packet.audio.iter().step_by(2).map(|s| *s as f32 / 32768.0));
            }
        }
        let ok = child.0.wait()?.success();
        Ok((before, heard, lost, packets, ok))
    };
    let (_, refused, _, _, ok) = share("no", 1.0, false)?;
    println!("answered no: {} samples sent", refused.len());
    let mut pass = ok && refused.is_empty();
    let (before, x, lost, packets, ok) = share("yes", 6.0, true)?;
    let secs = x.len() as f64 / 48_000.0;
    let begin = x.iter().position(|s| *s != 0.0).unwrap_or(0);
    let end = x.iter().rposition(|s| *s != 0.0).unwrap_or(0);
    println!(
        "answered yes: {before} packets before the answer, {secs:.1} s received in {packets} packets, {lost} lost, \
         noise from {:.1} to {:.1} s",
        begin as f64 / 48_000.0,
        end as f64 / 48_000.0
    );
    let faults = roles::compare(&x[begin..=end])?;
    for f in &faults {
        println!("  fault {f}");
    }
    // The noise starts at full strength, so a late start would show.
    let whole = (0..240).all(|i| (x[begin + i] - win::noise(i as u64)).abs() < 1e-4);
    println!(
        "start of the noise after silence: {}",
        if whole { "complete" } else { "CUT" }
    );
    // 3 s of noise, and 0.5 s of silence before and after it.
    pass &= ok && before == 0 && lost == 0 && faults.is_empty() && whole;
    pass &= (780..=840).contains(&packets);
    pass &= end - begin > 48_000 * 5 / 2;
    println!("=> {}\n", if pass { "PASS" } else { "FAIL" });
    Ok(())
}

/// Measures the delay over the last 8.5 s of `secs`.
fn burst_test(secs: f64) -> Outcome {
    println!("[2] noise bursts: delay of the copy, and does it echo?");
    let bursts = Killed(win::me(&["tone", "bursts", &(secs + 4.5).to_string()]).spawn()?);
    let mut aria = Killed(win::me(&["loop", &(secs + 2.5).to_string()]).spawn()?);
    thread::sleep(Duration::from_secs_f64(secs - 7.0));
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
