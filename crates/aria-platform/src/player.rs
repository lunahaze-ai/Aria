//! Plays the sound of up to four computers, mixed, on the default output.

use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aria_core::SAMPLES;
use aria_core::jitter;
use aria_core::mixer::{CHANNELS, Mixer};
use aria_core::realtime::real_time;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// What the audio callback and the rest of the program tell each other.
#[derive(Default)]
struct Shared {
    channels: [Channel; CHANNELS],
    lowest_gain: AtomicU32,
    volumes: [AtomicU32; CHANNELS],
    stop: AtomicBool,
    broken: AtomicBool,
    silent: AtomicBool,
}

/// The latest `jitter::Stats` of one sender.
#[derive(Default)]
struct Channel {
    open: AtomicBool,
    counts: [AtomicU64; 6],
    levels: [AtomicU32; 5],
}

impl Channel {
    fn store(&self, s: &jitter::Stats) {
        self.open.store(true, Relaxed);
        let counts = [
            s.underruns,
            s.concealed,
            s.skips,
            s.late,
            s.duplicates,
            s.trimmed,
        ];
        for (to, from) in self.counts.iter().zip(counts) {
            to.store(from, Relaxed);
        }
        for (to, from) in self.levels.iter().zip([
            s.delay_ms,
            s.target_ms,
            s.speed_ppm,
            s.jitter_ms,
            s.block_ms,
        ]) {
            to.store(from.to_bits(), Relaxed);
        }
    }
}

/// Whether a packet is the first of a connection.
#[derive(Clone, Copy, PartialEq)]
pub enum First {
    No,
    /// From a different computer than this channel had before.
    New,
    /// From the same one, back after a lost connection.
    Again,
}

struct Arrived {
    channel: usize,
    first: First,
    block: u64,
    at: i64,
    audio: [f32; SAMPLES],
}

/// The output Windows or Linux would play to now.
pub fn default_output() -> Option<String> {
    let device = cpal::default_host().default_output_device()?;
    Some(device.id().ok()?.to_string())
}

fn find(id: &str) -> Option<cpal::Device> {
    let id = id.parse().ok()?;
    cpal::default_host().device_by_id(&id)
}

/// Whether an output is still there. Asked often, and going through all devices is slow.
fn is_there(id: &str) -> bool {
    #[cfg(windows)]
    if let Ok(id) = id.parse::<cpal::DeviceId>() {
        return crate::capture::is_active(id.id());
    }
    find(id).is_some()
}

/// How far a sender's sound is behind, and what went wrong with it so far.
#[derive(Clone, Copy, Debug, Default)]
pub struct Health {
    pub delay_ms: f32,
    pub target_ms: f32,
    pub faults: u64,
}

/// Plays 48 kHz stereo on one output until dropped. It never moves to another output by itself:
/// that could turn headphones into speakers.
pub struct Player {
    pub output: String,
    pub output_name: String,
    tx: rtrb::Producer<Arrived>,
    shared: Arc<Shared>,
    epoch: Instant,
    _stream: cpal::Stream,
}

impl Player {
    pub fn start() -> Result<Self, Box<dyn Error>> {
        let (tx, mut rx) = rtrb::RingBuffer::<Arrived>::new(200 * CHANNELS); // 1 s
        let shared = Arc::new(Shared::default());
        for v in &shared.volumes {
            v.store(1f32.to_bits(), Relaxed);
        }
        // By its id, because cpal's own default device follows Windows to any other output.
        let output = default_output().ok_or("no output device")?;
        let device = find(&output).ok_or("the output has just gone")?;
        let output_name = device.description()?.name().to_string();
        let config = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SAMPLE_RATE_48K,
            buffer_size: cpal::BufferSize::Default,
        };
        let epoch = Instant::now();
        let (state, mut mixer) = (shared.clone(), Mixer::new());
        let failing = shared.clone();
        let stream = device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                real_time(|| {
                    if state.stop.load(Relaxed) {
                        mixer.stop();
                    }
                    while let Ok(p) = rx.pop() {
                        match p.first {
                            First::New => mixer.open(p.channel),
                            First::Again => mixer.reopen(p.channel),
                            First::No => {}
                        }
                        mixer.push(p.channel, p.block, &p.audio, p.at);
                    }
                    for (i, v) in state.volumes.iter().enumerate() {
                        mixer.set_volume(i, f32::from_bits(v.load(Relaxed)));
                    }
                    let silent = mixer.is_silent();
                    mixer.pull(out, epoch.elapsed().as_micros() as i64);
                    for (i, c) in state.channels.iter().enumerate() {
                        if let Some(stats) = mixer.stats(i) {
                            c.store(&stats);
                        }
                    }
                    let gain = mixer.lowest_gain().to_bits();
                    state.lowest_gain.store(gain, Relaxed);
                    // Set one callback late, when the limiter's last 2 ms are out too.
                    state.silent.store(silent, Relaxed);
                })
            },
            move |e| {
                eprintln!("output: {e}");
                use cpal::ErrorKind::*;
                if matches!(e.kind(), DeviceNotAvailable | StreamInvalidated) {
                    failing.broken.store(true, Relaxed);
                }
            },
            None,
        )?;
        stream.play()?;
        Ok(Self {
            output,
            output_name,
            tx,
            shared,
            epoch,
            _stream: stream,
        })
    }

    pub fn push(&mut self, p: &Received) {
        let at = p.at.saturating_duration_since(self.epoch).as_micros() as i64;
        // Full only if the output has stopped; the buffer then treats these as lost.
        let _ = self.tx.push(Arrived {
            channel: p.channel,
            first: p.first,
            block: p.block,
            at,
            audio: *p.audio,
        });
    }

    /// 0 is silent, 1 leaves the sound as it was sent. Changes are smoothed.
    pub fn set_volume(&self, channel: usize, volume: f32) {
        self.shared.volumes[channel].store(volume.to_bits(), Relaxed);
    }

    pub fn health(&self, channel: usize) -> Health {
        let c = &self.shared.channels[channel];
        let level = |i: usize| f32::from_bits(c.levels[i].load(Relaxed));
        Health {
            delay_ms: level(0),
            target_ms: level(1),
            faults: (0..3).map(|i| c.counts[i].load(Relaxed)).sum(),
        }
    }

    /// Dropouts, covered 5 ms blocks and skips so far: anything that altered the sound.
    pub fn faults(&self) -> [u64; 3] {
        [0, 1, 2].map(|i| {
            let channels = self.shared.channels.iter();
            channels.map(|c| c.counts[i].load(Relaxed)).sum()
        })
    }

    /// Fades out over 80 ms, then stops.
    pub fn stop(self) {
        self.shared.silent.store(false, Relaxed);
        self.shared.stop.store(true, Relaxed);
        // Give up if the output device has gone.
        let deadline = Instant::now() + Duration::from_millis(300);
        while !self.shared.silent.load(Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // What is already in the device's own buffer.
        std::thread::sleep(Duration::from_millis(25));
    }

    /// One line per sender.
    pub fn report(&self) -> String {
        let mut lines = Vec::new();
        for (i, c) in self.shared.channels.iter().enumerate() {
            if !c.open.load(Relaxed) {
                continue;
            }
            let [underruns, concealed, skips, late, duplicates, trimmed] =
                [0, 1, 2, 3, 4, 5].map(|i| c.counts[i].load(Relaxed));
            let [delay, target, ppm, jitter, block] =
                [0, 1, 2, 3, 4].map(|i| f32::from_bits(c.levels[i].load(Relaxed)));
            lines.push(format!(
                "sender {}: delay={delay:.1} ms (aiming for {target:.1}; jitter {jitter:.1}, output {block:.1}) speed={ppm:+.0} ppm underruns={underruns} \
                 covered={concealed} skips={skips} late={late} duplicates={duplicates} trimmed={trimmed}",
                i + 1
            ));
        }
        let gain = f32::from_bits(self.shared.lowest_gain.load(Relaxed));
        if gain < 1.0 {
            lines.push(format!("limiter: up to {:.1} dB", -20.0 * gain.log10()));
        }
        lines.join("\n    ")
    }
}

/// What to do when the system's default output may have changed.
#[derive(Debug, PartialEq)]
enum Move {
    Stay,
    /// The output failed, but is still the one to use.
    Restart,
    /// The user picked another output.
    Follow,
    /// The output has gone, for example because the headphones were switched off.
    Pause,
}

fn decide(playing_on: &str, now: &Outputs, broken: bool) -> Move {
    let moved = now.default.as_deref() != Some(playing_on);
    match (now.there, moved) {
        (false, _) => Move::Pause,
        // Choosing another output does not break the old one, so this one is disappearing.
        (true, true) if broken => Move::Pause,
        // Only once it has stayed that way: a vanishing output can look like a choice at first.
        (true, true) if now.steady && now.default.is_some() => Move::Follow,
        (true, false) if broken => Move::Restart,
        _ => Move::Stay,
    }
}

/// Whether to go on after `old` has gone, when `then` became the default.
fn resume(old: &str, then: Option<&str>, now: Option<&str>) -> bool {
    // It is back, or the user has picked yet another one.
    now.is_some() && (now == Some(old) || now != then)
}

/// Looks once a second whether one output is still there, and which is the default. On its own
/// thread, because asking Windows can take longer than the sound can wait.
struct Watch(Arc<Mutex<Outputs>>);

#[derive(Clone)]
struct Outputs {
    there: bool,
    default: Option<String>,
    /// The default was the same at the look before.
    steady: bool,
}

impl Outputs {
    fn look(output: &str, before: Option<&str>) -> Self {
        // In this order: an output disappears before another one takes its place.
        let default = default_output();
        Self {
            there: is_there(output),
            steady: default.as_deref() == before,
            default,
        }
    }
}

impl Watch {
    fn new(output: String) -> Self {
        let seen = Arc::new(Mutex::new(Outputs {
            there: true,
            default: Some(output.clone()),
            steady: true,
        }));
        let shared = Arc::downgrade(&seen);
        std::thread::spawn(move || {
            let mut before = Some(output.clone());
            // Until the watch is dropped.
            while let Some(seen) = shared.upgrade() {
                let now = Outputs::look(&output, before.as_deref());
                before = now.default.clone();
                *seen.lock().unwrap_or_else(|e| e.into_inner()) = now;
                drop(seen);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        Self(seen)
    }

    fn look(&self) -> Outputs {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A player that follows the user to another output, but pauses when its output disappears.
#[derive(Default)]
pub struct Output {
    pub player: Option<Player>,
    /// Whether playback was ever disturbed.
    pub interrupted: bool,
    /// For the output of `player`, or the one that has gone.
    watch: Option<Watch>,
    /// Its output has gone, and this was the default then.
    gone: Option<(String, Option<String>)>,
    failed: Option<Instant>,
}

impl Output {
    /// Call often. Returns the player's report when one has stopped. After an error it tries
    /// again by itself, once a second.
    pub fn update(&mut self, play: bool) -> Result<Option<String>, Box<dyn Error>> {
        if !play {
            self.gone = None;
            return Ok(self.stop());
        }
        let mut report = None;
        if let (Some((old, then)), Some(watch)) = (&self.gone, &self.watch) {
            if !resume(old, then.as_deref(), watch.look().default.as_deref()) {
                return Ok(None);
            }
            self.gone = None;
        } else if let (Some(p), Some(watch)) = (&self.player, &self.watch) {
            let broken = p.shared.broken.load(Relaxed);
            let now = match broken {
                // Nothing plays any more, so there is time to look again.
                true => Outputs::look(&p.output, None),
                false => watch.look(),
            };
            match decide(&p.output, &now, broken) {
                Move::Stay => return Ok(None),
                Move::Restart | Move::Follow => {}
                Move::Pause => self.gone = Some((p.output.clone(), now.default)),
            }
            report = self.stop();
            if self.gone.is_some() {
                return Ok(report);
            }
        }
        if self
            .failed
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return Ok(report);
        }
        self.failed = Some(Instant::now());
        let player = Player::start()?;
        self.failed = None;
        self.watch = Some(Watch::new(player.output.clone()));
        self.player = Some(player);
        Ok(report)
    }

    pub fn is_paused(&self) -> bool {
        self.gone.is_some()
    }

    /// The user wants to hear it on whatever output there is now.
    pub fn play_anyway(&mut self) {
        self.gone = None;
    }

    fn stop(&mut self) -> Option<String> {
        let p = self.player.take()?;
        let report = p.report();
        self.interrupted |= p.faults() != [0; 3];
        p.stop();
        Some(report)
    }
}

/// A packet of sound, ready to play.
pub struct Received<'a> {
    /// Which sender, below `CHANNELS`.
    pub channel: usize,
    pub first: First,
    /// Place in the sender's time, in 5 ms blocks, counting silence that was not sent.
    pub block: u64,
    pub at: Instant,
    pub audio: &'a [f32; SAMPLES],
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test -p aria-platform -- --ignored --nocapture looking`
    #[test]
    #[ignore = "needs an output device"]
    fn looking_at_outputs_is_quick() {
        let id = default_output().expect("no output");
        let time = |what: &str, f: &dyn Fn()| {
            f();
            let start = Instant::now();
            (0..20).for_each(|_| f());
            println!("{what}: {:.2} ms", start.elapsed().as_secs_f64() * 50.0);
        };
        assert!(is_there(&id) && !is_there(&id.replace(['a', 'b', 'c', '1', '2'], "0")));
        time("default", &|| drop(default_output()));
        time("all devices", &|| drop(find(&id)));
        time("one device", &|| _ = is_there(&id));
    }

    #[test]
    fn sound_never_moves_to_another_output_by_itself() {
        let see = |there, default: Option<&str>, steady| Outputs {
            there,
            default: default.map(String::from),
            steady,
        };
        let on = |now: Outputs, broken| decide("headphones", &now, broken);
        // Headphones switched off, and Windows moves on to the speakers.
        for broken in [false, true] {
            assert_eq!(on(see(false, Some("speakers"), true), broken), Move::Pause);
            assert_eq!(on(see(false, None, true), broken), Move::Pause);
        }
        // The same, seen halfway.
        assert_eq!(on(see(true, Some("speakers"), false), false), Move::Stay);
        assert_eq!(on(see(true, Some("speakers"), false), true), Move::Pause);
        // The user picks the speakers while the headphones are still there.
        assert_eq!(on(see(true, Some("speakers"), true), false), Move::Follow);
        assert_eq!(on(see(true, Some("headphones"), true), false), Move::Stay);
        assert_eq!(on(see(true, Some("headphones"), true), true), Move::Restart);

        let back = |now| resume("headphones", Some("speakers"), now);
        assert!(!back(Some("speakers")) && !back(None));
        assert!(back(Some("headphones")) && back(Some("monitor")));
    }
}
