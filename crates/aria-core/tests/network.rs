//! Simulated networks and clocks, much faster than real time.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use aria_core::jitter::{JitterBuffer, Stats};
use aria_core::realtime::{Guard, real_time};
use aria_core::{Block, FRAMES, SAMPLES};

#[global_allocator]
static GUARD: Guard = Guard;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[derive(Clone)]
struct Net {
    /// Length of the resampling filter; None for the real one.
    filter: Option<usize>,
    secs: f64,
    skew_ppm: f64,
    /// Extra delay per packet, uniformly 0 to this. Packets overtake each other.
    jitter_ms: f64,
    loss: f64,
    duplicate: f64,
    /// The network delivers nothing during these spans (s), then everything at once.
    stalls: Vec<(f64, f64)>,
    /// How long a queue takes to empty after a stall, as a share of the time it took to fill.
    drain: f64,
    /// From this time (s), every packet takes this much longer (ms).
    slower: Option<(f64, f64)>,
    /// The sender has nothing to send during these spans (s).
    pauses: Vec<(f64, f64)>,
    /// Digital silence (s). Unless `saving`, all of it is sent.
    silence: Vec<(f64, f64)>,
    /// Send only the first 0.5 s of each silence, like the real sender.
    saving: bool,
    /// Make the first quarter of a millisecond after each silence louder than anything else.
    marks: bool,
    seed: u64,
}

impl Default for Net {
    fn default() -> Self {
        Self {
            filter: None,
            secs: 60.0,
            skew_ppm: 0.0,
            jitter_ms: 3.0,
            loss: 0.0,
            duplicate: 0.0,
            stalls: vec![],
            drain: 0.0,
            slower: None,
            pauses: vec![],
            silence: vec![],
            saving: false,
            marks: false,
            seed: 0x1234_5678_9ABC,
        }
    }
}

struct Outcome {
    stats: Stats,
    /// (time, delay ms, target ms, ppm, underruns), every second.
    log: Vec<(f64, f64, f64, f64, u64)>,
    /// Largest jump between neighbouring samples. The 440 Hz test tone alone reaches 0.029.
    steepest: f32,
    silent_ms: f64,
    /// How many `marks` came out.
    marks: u32,
}

fn inside(spans: &[(f64, f64)], t: f64) -> Option<f64> {
    spans.iter().find(|s| t >= s.0 && t < s.1).map(|s| s.1)
}

fn run(net: &Net) -> Outcome {
    let mut rng = Rng(net.seed);
    let tone: Vec<f32> = (0..48_000)
        .map(|n| 0.5 * (std::f64::consts::TAU * 440.0 * n as f64 / 48_000.0).sin() as f32)
        .collect();
    let mut buffer = net
        .filter
        .map_or_else(JitterBuffer::new, JitterBuffer::with_filter);
    // (arrival in us, seq, seconds at which it was captured)
    let mut wire: BinaryHeap<Reverse<(i64, u64, u64)>> = BinaryHeap::new();
    let (mut seq, mut captured) = (0u64, 0u64);
    let mut out = [0.0f32; 960];
    let mut previous = 0.0f32;
    let mut result = Outcome {
        stats: Stats::default(),
        log: vec![],
        steepest: 0.0,
        silent_ms: 0.0,
        marks: 0,
    };
    let mut stall = 0;
    let mut since_mark = 48_000;
    let pulls = (net.secs * 100.0) as u64;
    for pull in 0..pulls {
        let now = pull as f64 / 100.0;
        // Windows delivers capture in pairs of packets, every 10 ms of the sender's clock.
        loop {
            let sent = (captured + 2) as f64 * 0.005 / (1.0 + net.skew_ppm * 1e-6);
            if sent > now {
                break;
            }
            for _ in 0..2 {
                let index = captured;
                captured += 1;
                if inside(&net.pauses, sent).is_some() {
                    continue;
                }
                let time = index as f64 * 0.005;
                let since = net.silence.iter().find(|s| time >= s.0 && time < s.1);
                if net.saving && since.is_some_and(|s| time >= s.0 + 0.5) {
                    seq += 1;
                    continue;
                }
                let this = seq;
                seq += 1;
                if rng.next() < net.loss {
                    continue;
                }
                let copies = 1 + (rng.next() < net.duplicate) as u32;
                for _ in 0..copies {
                    let mut at = sent + (3.0 + rng.next() * net.jitter_ms) / 1e3;
                    if let Some((_, ms)) = net.slower.filter(|s| sent >= s.0) {
                        at += ms / 1e3;
                    }
                    let queued =
                        |s: &&(f64, f64)| at >= s.0 && at < s.0 + (s.1 - s.0) / (1.0 - net.drain);
                    while stall < net.stalls.len() && net.stalls[stall].1 + 1.0 < sent {
                        stall += 1;
                    }
                    let near = net.stalls[stall..].iter().take(20);
                    if let Some(s) = near.rev().find(queued) {
                        // A queue keeps its order.
                        at = s.1 + (at - s.0) * net.drain + this as f64 * 1e-9;
                    }
                    wire.push(Reverse(((at * 1e6) as i64, this, index)));
                }
            }
        }
        let now_us = (now * 1e6) as i64 + (rng.next() * 800.0) as i64;
        while wire.peek().is_some_and(|Reverse(p)| p.0 <= now_us) {
            let Reverse((at, seq, index)) = wire.pop().unwrap();
            let mut audio: Block = [0.0; SAMPLES];
            if inside(&net.silence, index as f64 * 0.005).is_none() {
                for i in 0..FRAMES {
                    // The tone follows `seq`, so it is continuous across pauses.
                    let s = tone[(seq as usize * FRAMES + i) % tone.len()];
                    audio[i * 2] = s;
                    audio[i * 2 + 1] = s;
                }
            }
            let begins = |s: &(f64, f64)| (0.0..0.005).contains(&(index as f64 * 0.005 - s.1));
            if net.marks && net.silence.iter().any(begins) {
                audio[..24].fill(0.95);
            }
            real_time(|| buffer.push(seq, &audio, at));
        }
        real_time(|| buffer.pull(&mut out, now_us));
        for s in out.iter().step_by(2) {
            result.steepest = result.steepest.max((s - previous).abs());
            previous = *s;
        }
        for s in out.iter().step_by(2) {
            // Several samples in a row belong to one mark.
            if s.abs() > 0.7 && since_mark > 480 {
                result.marks += 1;
                since_mark = 0;
            }
            since_mark += 1;
        }
        if out.iter().all(|s| *s == 0.0) {
            result.silent_ms += 10.0;
        }
        if pull % 100 == 0 {
            let s = buffer.stats();
            result.log.push((
                now,
                s.delay_ms as f64,
                s.target_ms as f64,
                s.speed_ppm as f64,
                s.underruns,
            ));
        }
    }
    result.stats = buffer.stats();
    result
}

fn delay_range(o: &Outcome, from: f64) -> (f64, f64) {
    o.log
        .iter()
        .filter(|l| l.0 >= from)
        .fold((f64::MAX, f64::MIN), |r, l| (r.0.min(l.1), r.1.max(l.1)))
}

const CLICK: f32 = 0.06;

#[test]
fn good_network_settles_low_without_a_fault() {
    let o = run(&Net {
        secs: 300.0,
        ..Net::default()
    });
    println!("{:?}", o.stats);
    assert_eq!(
        (o.stats.underruns, o.stats.concealed, o.stats.late),
        (0, 0, 0)
    );
    assert!(
        delay_range(&o, 200.0).1 < 30.0,
        "{:?}",
        delay_range(&o, 200.0)
    );
    assert!(o.steepest < CLICK, "{}", o.steepest);
}

#[test]
fn eight_hours_fast_sender() {
    long_run(8.0, 200.0, Some(8));
}
#[test]
fn eight_hours_slow_sender() {
    long_run(8.0, -200.0, Some(8));
}
#[test]
fn half_hour_fast_sender_full_quality() {
    long_run(0.5, 200.0, None);
}
#[test]
fn half_hour_slow_sender_full_quality() {
    long_run(0.5, -200.0, None);
}
fn long_run(hours: f64, skew_ppm: f64, filter: Option<usize>) {
    let o = run(&Net {
        secs: hours * 3600.0,
        filter,
        skew_ppm,
        ..Net::default()
    });
    let (low, high) = delay_range(&o, 300.0);
    let speeds = o.log.iter().filter(|l| l.0 >= 300.0).map(|l| l.3);
    let (slow, fast) = speeds.fold((f64::MAX, f64::MIN), |r, p| (r.0.min(p), r.1.max(p)));
    println!("skew {skew_ppm}: speed {slow:.0} to {fast:.0} ppm");
    println!(
        "skew {skew_ppm}: delay {low:.1} to {high:.1} ms, {:?}",
        o.stats
    );
    for w in o.log.windows(2).filter(|w| w[0].4 != w[1].4) {
        println!("ran out: {:.1?} -> {:.1?}", w[0], w[1]);
    }
    assert_eq!(
        (o.stats.underruns, o.stats.concealed, o.stats.skips),
        (0, 0, 0)
    );
    assert!(high - low < 12.0 && high < 35.0);
    // Speed must follow the clocks without wandering, or the pitch would waver.
    assert!(slow > skew_ppm - 60.0 && fast < skew_ppm + 60.0);
    assert!(o.steepest < CLICK, "{}", o.steepest);
}

#[test]
fn heavy_jitter_is_learned() {
    for jitter_ms in [20.0, 50.0, 100.0] {
        let o = run(&Net {
            secs: 120.0,
            jitter_ms,
            ..Net::default()
        });
        let early = o.log[20].4;
        println!("jitter {jitter_ms}: {:?}", o.stats);
        assert!(
            o.stats.underruns - early <= 1,
            "still running out after 20 s"
        );
        let share = o.stats.concealed as f64 / (120.0 * 200.0);
        assert!(share < 0.005, "{share}");
        assert!(o.stats.delay_ms <= 125.0);
        assert!(o.steepest < 0.2, "{}", o.steepest);
    }
}

#[test]
fn loss_and_duplicates_are_covered() {
    for loss in [0.01, 0.1] {
        let o = run(&Net {
            loss,
            duplicate: 0.05,
            jitter_ms: 8.0,
            ..Net::default()
        });
        println!("loss {loss}: {:?}", o.stats);
        let blocks = 60.0 * 200.0;
        // One lost packet can touch two playback blocks.
        assert!((o.stats.concealed as f64) < blocks * loss * 2.5);
        assert!(o.stats.duplicates > 0);
        assert!(o.stats.delay_ms < 50.0, "loss alone must not add delay");
        assert!(o.steepest < 0.3, "{}", o.steepest);
    }
}

#[test]
fn long_stall_recovers_close_to_live() {
    let o = run(&Net {
        secs: 60.0,
        stalls: vec![(20.0, 25.0)],
        ..Net::default()
    });
    println!("{:?} silent {} ms", o.stats, o.silent_ms);
    let after = o.log.iter().find(|l| l.0 >= 26.0).unwrap();
    assert!(
        after.1 < 60.0,
        "delay {} ms, one second after the network returned",
        after.1
    );
    assert!(o.silent_ms > 4_800.0 && o.silent_ms < 5_400.0);
    assert_eq!(
        o.log.last().unwrap().4,
        after.4,
        "no more underruns afterwards"
    );
}

#[test]
fn sound_after_a_pause_is_not_cut_off() {
    let net = Net {
        secs: 60.0,
        pauses: vec![(20.0, 25.0)],
        ..Net::default()
    };
    let o = run(&net);
    println!("{:?} silent {} ms", o.stats, o.silent_ms);
    assert_eq!((o.stats.skips, o.stats.concealed, o.stats.late), (0, 0, 0));
    assert!(o.steepest < 0.1, "{}", o.steepest);
}

#[test]
fn silence_lets_the_delay_drop_at_once() {
    let o = run(&Net {
        secs: 60.0,
        stalls: vec![(10.0, 10.1)],
        silence: vec![(50.0, 52.0)],
        ..Net::default()
    });
    println!("{:?}", o.stats);
    assert!(o.stats.trimmed > 0);
    assert!(o.steepest < 0.2, "{}", o.steepest);
}

#[test]
fn a_backlog_at_the_start_adds_no_delay() {
    // Packets pile up while the output device is still opening.
    let o = run(&Net {
        stalls: vec![(0.0, 0.15)],
        ..Net::default()
    });
    println!("{:?}", o.stats);
    assert!(o.log[2].1 < 60.0, "delay {} ms after 2 s", o.log[2].1);
    assert!(o.stats.underruns == 0, "{}", o.stats.underruns);
}

/// Correcting the clock difference must not change how high notes sound.
#[test]
fn drift_correction_keeps_high_notes_steady() {
    let mut buffer = JitterBuffer::new();
    let tone = |n: u64| 0.5 * (std::f64::consts::TAU * 10_000.0 * n as f64 / 48_000.0).sin();
    let (mut sent, mut out) = (0u64, [0.0f32; 960]);
    let (mut quiet, mut loud) = (f64::MAX, 0.0f64);
    for pull in 0..6_000u64 {
        let now = pull as i64 * 10_000;
        // 200 ppm fast, evenly delivered.
        while sent as f64 * 4_999.0 <= now as f64 {
            let mut audio: Block = [0.0; SAMPLES];
            for (i, frame) in audio.chunks_mut(2).enumerate() {
                frame.fill(tone(sent * FRAMES as u64 + i as u64) as f32);
            }
            buffer.push(sent, &audio, now.min((sent as f64 * 4_999.0) as i64));
            sent += 1;
        }
        real_time(|| buffer.pull(&mut out, now));
        if pull < 3_000 {
            continue;
        }
        // Strength of the tone in each millisecond.
        for ms in out.chunks(96) {
            let (mut a, mut b) = (0.0, 0.0);
            for (i, frame) in ms.chunks(2).enumerate() {
                let phase = std::f64::consts::TAU * 10_000.0 * i as f64 / 48_000.0;
                a += frame[0] as f64 * phase.sin();
                b += frame[0] as f64 * phase.cos();
            }
            let level = a.hypot(b) / 12.0;
            quiet = quiet.min(level);
            loud = loud.max(level);
        }
    }
    let ripple = 20.0 * (loud / quiet).log10();
    println!(
        "10 kHz level varies by {ripple:.3} dB; {:?}",
        buffer.stats()
    );
    assert!(ripple < 0.1);
}

/// Only one bad moment in ten minutes must not add lasting delay, but a second one must.
#[test]
fn repeated_bad_moments_are_remembered() {
    let bad = |at: f64| (at, at + 0.07);
    let delay_at = |stalls: Vec<_>, t: usize| {
        let o = run(&Net {
            secs: 500.0,
            stalls,
            drain: 0.15,
            ..Net::default()
        });
        println!("{:?}", o.stats);
        (o.log[t].1, o.stats.underruns)
    };
    let (once, _) = delay_at(vec![bad(60.0)], 350);
    assert!(once < 30.0, "{once}");
    let (twice, faults) = delay_at(vec![bad(60.0), bad(100.0), bad(400.0)], 350);
    assert!(twice > 80.0, "{twice}");
    assert!(faults <= 2, "the third moment was heard: {faults}");
}

/// Resuming on the first packets of a rush, before the rest are there, caused two dropouts.
#[test]
fn one_stall_is_one_dropout() {
    for ms in [60.0, 100.0, 150.0, 200.0, 300.0] {
        let o = run(&Net {
            stalls: vec![(30.0, 30.0 + ms / 1e3)],
            drain: 0.3,
            ..Net::default()
        });
        println!("{ms}: {:?} silent {}", o.stats, o.silent_ms);
        let faults = (o.stats.underruns, o.stats.concealed, o.stats.skips);
        assert_eq!(faults, (1, 0, 0), "stall of {ms} ms");
    }
}

/// For example after moving to another access point.
#[test]
fn a_network_that_becomes_slower_for_good_is_accepted() {
    for ms in [50.0, 110.0, 250.0] {
        let o = run(&Net {
            secs: 700.0,
            slower: Some((30.0, ms)),
            ..Net::default()
        });
        println!("{ms}: {:?} silent {}", o.stats, o.silent_ms);
        assert!(o.stats.underruns + o.stats.skips <= 3);
        assert!(o.silent_ms < 330.0 + ms, "{}", o.silent_ms);
        // The extra delay goes away slowly, because faster could be heard: 200 ms takes
        // about ten minutes.
        assert!(delay_range(&o, 680.0).1 < 40.0);
    }
}

/// The sender stops during silence. The listener must not take that for network trouble, and
/// must play the first sound afterwards in full.
#[test]
fn pauses_in_sending_go_unnoticed() {
    let pauses = [0.505, 0.51, 0.55, 0.6, 0.7, 0.8, 1.0, 1.7, 3.0, 12.0, 40.0];
    std::thread::scope(|s| {
        for pause in pauses {
            s.spawn(move || {
                pause_goes_unnoticed(pause, 0.0);
                pause_goes_unnoticed(pause, 0.12);
            });
        }
    });
}

fn pause_goes_unnoticed(pause: f64, stall: f64) {
    let starts = (0..5).map(|i| 29.9975 + i as f64 * (pause + 7.0));
    let silence: Vec<_> = starts.map(|s| (s, s + pause)).collect();
    // Ends early in the last one, so four sounds follow a silence.
    let secs = silence[4].0 + 0.5;
    // With and without a delay raised by earlier trouble.
    let net = Net {
        secs,
        silence,
        saving: true,
        marks: true,
        stalls: vec![(10.0, 10.0 + stall), (21.0, 21.0 + stall)],
        skew_ppm: 100.0,
        jitter_ms: 6.0,
        ..Net::default()
    };
    let o = run(&net);
    let kept = run(&Net {
        saving: false,
        ..net.clone()
    });
    let what = format!("stall {stall} pause {pause}: {:?}", o.stats);
    let faults = |s: &Stats| (s.underruns, s.concealed, s.skips);
    assert_eq!(faults(&o.stats), faults(&kept.stats), "{what}");
    assert!(o.stats.target_ms < kept.stats.target_ms + 5.0, "{what}");
    assert_eq!((o.marks, kept.marks), (4, 4), "a start was cut off; {what}");
}

/// Wi-Fi as seen between two real computers: usually even, but now and then it holds everything
/// back for a moment and then delivers it in a rush. Such moments come in groups.
/// `every_s`: average time between groups. `least_ms` and `more_ms`: the shortest moment, and
/// how much longer they are on average.
fn wifi(hours: f64, every_s: f64, least_ms: f64, more_ms: f64, seed: u64) -> Net {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed * 0x1_0001));
    for _ in 0..10 {
        rng.next();
    }
    let mut chance = |mean: f64| -mean * (1.0 - rng.next()).ln();
    let secs = hours * 3600.0;
    let (mut stalls, mut t) = (vec![], chance(every_s));
    while t < secs {
        let length = (least_ms + chance(more_ms)).min(180.0) / 1e3;
        stalls.push((t, t + length));
        // Half of them are soon followed by another.
        let wait = if chance(1.0) < 0.693 { 0.5 } else { every_s };
        t += length * 1.3 + chance(wait);
    }
    Net {
        filter: Some(8),
        secs,
        jitter_ms: 6.0,
        skew_ppm: 40.0,
        stalls,
        drain: 0.15,
        seed: seed + 1,
        ..Net::default()
    }
}

#[test]
fn uneven_wifi_is_mostly_covered() {
    let faults: u64 = (0..4)
        .map(|seed| std::thread::spawn(move || run(&wifi(0.5, 40.0, 20.0, 20.0, seed)).stats))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .map(|s| s.underruns + s.concealed + s.skips)
        .sum();
    println!("{faults} faults in two hours");
    // 36 an hour before late moments were remembered for minutes.
    assert!(faults < 50, "{faults}");
}

#[test]
fn a_returning_sender_keeps_the_learned_delay() {
    let mut buffer = JitterBuffer::new();
    let audio = [0.1; SAMPLES];
    let play = |buffer: &mut JitterBuffer, from: i64, late: &[u64]| {
        let mut out = [0.0; 960];
        for seq in 0..2_000u64 {
            let at = from + seq as i64 * 5_000;
            // 70 ms late, and everything behind it as well.
            let wait = late.iter().filter(|l| (**l..**l + 14).contains(&seq));
            let wait = wait.map(|l| 70_000 - (seq - l) as i64 * 5_000).sum::<i64>();
            buffer.push(seq, &audio, at + wait);
            if seq % 2 == 1 {
                buffer.pull(&mut out, at);
            }
        }
        buffer.stats().target_ms
    };
    let learned = play(&mut buffer, 0, &[500]);
    assert!(learned > 75.0, "{learned}");
    buffer.rejoin();
    assert!(play(&mut buffer, 20_000_000, &[]) > 75.0);
    buffer.reset();
    assert!(play(&mut buffer, 40_000_000, &[]) < 45.0);
}

#[test]
#[ignore = "prints a comparison"]
fn wifi_report() {
    for (name, every, least, more) in [
        ("good", 60.0, 10.0, 12.0),
        ("typical", 40.0, 20.0, 20.0),
        ("rough", 12.0, 30.0, 35.0),
    ] {
        let runs: Vec<_> = (0..8)
            .map(|seed| {
                std::thread::spawn(move || {
                    let net = wifi(0.5, every, least, more, seed);
                    // Nothing can cover a moment longer than the limit allows.
                    let hopeless = net.stalls.iter().filter(|s| s.1 - s.0 > 0.185).count();
                    (run(&net), hopeless)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        let count =
            |f: &dyn Fn(&Outcome) -> u64| runs.iter().map(|r| f(&r.0)).sum::<u64>() as f64 / 4.0;
        let hopeless = runs.iter().map(|r| r.1).sum::<usize>() as f64 / 4.0;
        let faults = count(&|o| o.stats.underruns + o.stats.concealed + o.stats.skips);
        let silent = count(&|o| o.silent_ms as u64);
        let mut d: Vec<f64> = runs
            .iter()
            .flat_map(|r| r.0.log[5..].iter().map(|l| l.1))
            .collect();
        d.sort_by(f64::total_cmp);
        println!(
            "{name:8} faults/hour {faults:6.1} (unavoidable {hopeless:5.1}) silent ms/hour {silent:6.0}  delay median {:5.1} p95 {:5.1}",
            d[d.len() / 2],
            d[d.len() * 95 / 100]
        );
    }
}
