//! Limiter and mixer behaviour.

use std::f64::consts::TAU;

use aria_core::limiter::{CEILING, DELAY, Limiter};
use aria_core::mixer::Mixer;
use aria_core::realtime::{Guard, real_time};
use aria_core::{Block, FRAMES, SAMPLES};

#[global_allocator]
static GUARD: Guard = Guard;

fn sine(hz: f64, amp: f64, n: u64) -> f32 {
    (amp * (TAU * hz * n as f64 / 48_000.0).sin()) as f32
}

fn stereo(frames: u64, f: impl Fn(u64) -> f32) -> Vec<f32> {
    (0..frames).flat_map(|n| [f(n), f(n)]).collect()
}

/// Amplitude of one tone in the left channel.
fn amplitude(x: &[f32], hz: f64) -> f64 {
    let n = x.len() / 2;
    let (mut a, mut b) = (0.0, 0.0);
    for (i, f) in x.chunks(2).enumerate() {
        let window = 1.0 - (TAU * i as f64 / n as f64).cos();
        let phase = TAU * hz * i as f64 / 48_000.0;
        a += f[0] as f64 * window * phase.sin();
        b += f[0] as f64 * window * phase.cos();
    }
    a.hypot(b) * 2.0 / n as f64
}

#[test]
fn sound_below_the_ceiling_is_unchanged() {
    let input = stereo(48_000, |n| sine(440.0, 0.979, n));
    let mut output = input.clone();
    assert_eq!(Limiter::default().process(&mut output), 1.0);
    let same = output[2 * DELAY..] == input[..input.len() - 2 * DELAY];
    assert!(same, "quiet sound was altered");
}

#[test]
fn peaks_never_pass_the_ceiling_and_the_level_comes_back() {
    // Quiet, then four times too loud from one sample to the next, then quiet again.
    let quiet = |n| sine(440.0, 0.5, n);
    let input = stereo(144_000, |n| match n {
        48_000..60_000 => sine(440.0, 4.0, n),
        _ => quiet(n),
    });
    let mut output = input.clone();
    let mut limiter = Limiter::default();
    let mut lowest = 1.0f32;
    for part in output.chunks_mut(960) {
        lowest = lowest.min(real_time(|| limiter.process(part)));
    }
    let peak = output.iter().fold(0.0f32, |p, s| p.max(s.abs()));
    println!("peak {peak}, lowest gain {lowest}");
    assert!(peak <= CEILING && peak > 0.9);
    assert!((0.23..0.26).contains(&lowest));
    // Unchanged again within a second and a half.
    let tail = 130_000 * 2;
    assert!(output[tail + 2 * DELAY..] == input[tail..input.len() - 2 * DELAY]);
}

#[test]
fn a_single_click_is_caught() {
    let mut x = stereo(2_000, |n| if n == 700 { 3.0 } else { 0.1 });
    Limiter::default().process(&mut x);
    assert!(x.iter().all(|s| s.abs() <= CEILING));
    assert!((x[2 * (700 + DELAY)] - CEILING).abs() < 0.01);
}

struct Source {
    hz: f64,
    amp: f64,
    from_s: f64,
    to_s: f64,
    lose_every: u64,
}

const STEADY: Source = Source {
    hz: 440.0,
    amp: 0.2,
    from_s: 0.0,
    to_s: 1e9,
    lose_every: u64::MAX,
};

/// Plays `sources` for `secs`; `each` runs before every 10 ms of output.
fn mix(
    mixer: &mut Mixer,
    sources: &[Source],
    secs: f64,
    each: impl Fn(&mut Mixer, u64),
) -> Vec<f32> {
    let mut all = Vec::new();
    let mut out = [0.0f32; 960];
    for pull in 0..(secs * 100.0) as u64 {
        let now = pull as i64 * 10_000;
        for (channel, s) in sources.iter().enumerate() {
            let t = pull as f64 / 100.0;
            if t < s.from_s || t >= s.to_s {
                continue;
            }
            for seq in [pull * 2, pull * 2 + 1] {
                if seq % s.lose_every == s.lose_every - 1 {
                    continue;
                }
                let mut audio: Block = [0.0; SAMPLES];
                for (i, frame) in audio.chunks_mut(2).enumerate() {
                    frame.fill(sine(s.hz, s.amp, seq * FRAMES as u64 + i as u64));
                }
                real_time(|| mixer.push(channel, seq, &audio, now));
            }
        }
        each(mixer, pull);
        real_time(|| mixer.pull(&mut out, now + 500));
        all.extend_from_slice(&out);
    }
    all
}

fn steepest(x: &[f32]) -> f32 {
    x.windows(3).fold(0.0, |m, w| m.max((w[2] - w[0]).abs()))
}

#[test]
fn four_computers_are_all_heard_at_their_own_level() {
    let tones = [(300.0, 0.2), (700.0, 0.1), (1_100.0, 0.05), (1_900.0, 0.2)];
    let sources = tones.map(|(hz, amp)| Source { hz, amp, ..STEADY });
    let mut mixer = Mixer::new();
    let start = std::time::Instant::now();
    let x = mix(&mut mixer, &sources, 10.0, |_, _| {});
    println!(
        "10 s of four computers took {:.3} s",
        start.elapsed().as_secs_f64()
    );
    for (hz, amp) in tones {
        // 0.1 s pieces: the tiny speed changes would smear a longer measurement.
        let level = amplitude(&x[x.len() - 9_600..], hz);
        println!("{hz} Hz: {level:.4} (sent {amp})");
        assert!((level / amp - 1.0).abs() < 0.02);
    }
    assert_eq!(mixer.lowest_gain(), 1.0);
}

#[test]
fn four_loud_computers_do_not_clip() {
    let sources = [300.0, 700.0, 1_100.0, 1_900.0].map(|hz| Source {
        hz,
        amp: 0.95,
        ..STEADY
    });
    let mut mixer = Mixer::new();
    let x = mix(&mut mixer, &sources, 5.0, |_, _| {});
    let peak = x.iter().fold(0.0f32, |p, s| p.max(s.abs()));
    println!("peak {peak}, lowest gain {}", mixer.lowest_gain());
    assert!(peak <= CEILING && peak > 0.9 && mixer.lowest_gain() < 0.4);
}

#[test]
fn one_bad_connection_does_not_disturb_the_others() {
    let bad = |lose_every, amp| Source {
        hz: 1_900.0,
        amp,
        from_s: 1.0,
        to_s: 3.0,
        lose_every,
    };
    // The second sender is silent but loses packets, starts late and stops: no trace allowed.
    let alone = mix(&mut Mixer::new(), &[STEADY], 5.0, |_, _| {});
    let both = mix(&mut Mixer::new(), &[STEADY, bad(7, 0.0)], 5.0, |_, _| {});
    assert!(alone == both);
}

#[test]
fn starting_changing_volume_and_stopping_are_smooth() {
    let mut mixer = Mixer::new();
    let x = mix(&mut mixer, &[STEADY], 3.0, |m, pull| match pull {
        100 => m.set_volume(0, 0.25),
        200 => m.stop(),
        _ => {}
    });
    // The tone alone moves by up to 0.0115 per sample.
    assert!(steepest(&x) < 0.013, "{}", steepest(&x));
    let level = |s: f64| {
        let i = (s * 48_000.0) as usize * 2;
        amplitude(&x[i..i + 4_800], 440.0)
    };
    assert!((level(0.9) - 0.2).abs() < 0.004);
    assert!((level(1.5) - 0.05).abs() < 0.001);
    assert!(mixer.is_silent());
    assert!(x[(2.2 * 96_000.0) as usize..].iter().all(|s| *s == 0.0));
    // Fading in takes 80 ms from the first sound.
    let first = x.iter().position(|s| *s != 0.0).unwrap() / 2;
    let at = |ms: usize| {
        let i = (first + ms * 48) * 2;
        x[i..i + 480].iter().fold(0.0f32, |p, s| p.max(s.abs()))
    };
    println!("fade in: {} {} {}", at(5), at(40), at(85));
    assert!(at(5) < 0.05 && (0.08..0.14).contains(&at(40)) && at(85) > 0.195);
}

#[test]
fn a_channel_can_be_given_to_another_sender() {
    let mut mixer = Mixer::new();
    mix(&mut mixer, &[STEADY], 2.0, |_, _| {});
    real_time(|| mixer.open(0));
    // The new sender starts again at packet 0, on a clock that also restarts here.
    let next = Source {
        hz: 1_100.0,
        ..STEADY
    };
    let x = mix(&mut mixer, &[next], 2.0, |_, _| {});
    let end = &x[x.len() - 9_600..];
    assert!((amplitude(end, 1_100.0) - 0.2).abs() < 0.004);
    assert!(amplitude(end, 440.0) < 0.0005);
    let s = mixer.stats(0).unwrap();
    assert_eq!((s.late, s.underruns, s.concealed), (0, 0, 0));
}
