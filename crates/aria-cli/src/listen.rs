//! Listener: up to four paired computers, mixed to the default output.

use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use aria_core::jitter;
use aria_core::mixer::{CHANNELS, Mixer};
use aria_core::realtime::real_time;
use aria_core::{FRAMES, SAMPLES};
use aria_net::PublicKey;
use aria_net::link::{Heard, Server};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

const _: () = assert!(CHANNELS == aria_net::link::STREAMS);

/// What the audio callback and the rest of the program tell each other.
#[derive(Default)]
struct Shared {
    channels: [Channel; CHANNELS],
    lowest_gain: AtomicU32,
    stop: AtomicBool,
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

/// Plays 48 kHz stereo on the default output until dropped.
pub struct Player {
    tx: rtrb::Producer<Arrived>,
    shared: Arc<Shared>,
    epoch: Instant,
    _stream: cpal::Stream,
}

impl Player {
    pub fn start() -> Result<Self, Box<dyn Error>> {
        let (tx, mut rx) = rtrb::RingBuffer::<Arrived>::new(200 * CHANNELS); // 1 s
        let shared = Arc::new(Shared::default());
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no output device")?;
        let config = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SAMPLE_RATE_48K,
            buffer_size: cpal::BufferSize::Default,
        };
        let epoch = Instant::now();
        let (state, mut mixer) = (shared.clone(), Mixer::new());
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
            |e| eprintln!("output: {e}"),
            None,
        )?;
        stream.play()?;
        Ok(Self {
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

/// Plays saved arrival times through the buffer, much faster than real time, to see how it
/// would have done on that network.
pub fn replay(path: &str) -> Result<(), Box<dyn Error>> {
    let mut packets = Vec::new();
    let text = std::fs::read_to_string(path)?;
    // The last line is cut off if listening was stopped early.
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    for line in whole.lines() {
        let n: Vec<i64> = line.split(' ').map(str::parse).collect::<Result<_, _>>()?;
        let [channel, first, seq, at] = n[..] else {
            return Err("not a file of arrival times".into());
        };
        packets.push((channel as usize, first, seq as u64, at));
    }
    for channel in 0..CHANNELS {
        let mut mine = packets.iter().filter(|p| p.0 == channel).peekable();
        let (Some(begin), Some(end)) = (mine.peek().map(|p| p.3), packets.last().map(|p| p.3))
        else {
            continue;
        };
        let (audio, mut out) = ([0.1; SAMPLES], [0.0; 960]);
        let mut buffer = jitter::JitterBuffer::new();
        // Earlier connections, whose counts were reset.
        let (mut faults, mut before, mut seen) = (0, 0, 0);
        let (mut delays, mut minutes) = (Vec::new(), Vec::new());
        let mut now = begin;
        while now < end {
            while let Some(&&(_, first, seq, at)) = mine.peek().filter(|p| p.3 <= now) {
                match first {
                    0 => {}
                    1 => buffer.reset(),
                    _ => buffer.rejoin(),
                }
                if first != 0 {
                    before = faults;
                }
                buffer.push(seq, &audio, at);
                mine.next();
            }
            buffer.pull(&mut out, now);
            let s = buffer.stats();
            faults = before + s.underruns + s.concealed + s.skips;
            if buffer.is_playing() {
                delays.push(s.delay_ms);
            }
            now += 10_000;
            if (now - begin) / 60_000_000 > minutes.len() as i64 || now >= end {
                minutes.push(faults - seen);
                seen = faults;
            }
        }
        delays.sort_by(f32::total_cmp);
        let at = |share: f64| delays.get((delays.len() as f64 * share) as usize);
        println!(
            "sender {}: {:.1} min, {faults} faults, delay median {:.1} ms, p95 {:.1} ms",
            channel + 1,
            (end - begin) as f64 / 6e7,
            at(0.5).unwrap_or(&0.0),
            at(0.95).unwrap_or(&0.0),
        );
        println!("  faults in each minute: {minutes:?}");
    }
    Ok(())
}

/// Receives and plays for `secs`. `times`: a file for the arrival time of every packet.
pub fn run(
    mut server: Server,
    secs: f64,
    times: Option<&str>,
    name_of: impl Fn(&PublicKey) -> String,
) -> Result<(), Box<dyn Error>> {
    let mut player = Player::start()?;
    let mut times = match times {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };
    let start = Instant::now();
    let (mut seen, mut next_report) = ([0; 3], 5.0);
    let running = || start.elapsed().as_secs_f64() < secs;
    let got = receive(&mut server, running, name_of, |_, packet| {
        if let Some(p) = packet {
            player.push(&p);
            if let Some(file) = &mut times {
                // Only when packets came, nothing about who sent them or what they held.
                let at = p.at.saturating_duration_since(start).as_micros();
                writeln!(file, "{} {} {} {at}", p.channel, p.first as u8, p.block)?;
            }
        }
        let now = start.elapsed().as_secs_f64();
        if player.faults() != seen || now >= next_report {
            seen = player.faults();
            next_report = now + 10.0;
            println!("  {now:.2} s: {}", player.report());
        }
        Ok(())
    })?;
    println!("player: {}", player.report());
    player.stop();
    if got == 0 {
        return Err(NOTHING.into());
    }
    Ok(())
}

pub struct Received<'a> {
    /// Which sender, below `CHANNELS`.
    pub channel: usize,
    pub first: First,
    /// Place in the sender's time, in 5 ms blocks, counting silence that was not sent.
    pub block: u64,
    pub at: Instant,
    pub audio: &'a [f32; SAMPLES],
}

/// What arrived from one sender.
struct Source {
    peer: PublicKey,
    again: bool,
    name: String,
    next: u64,
    got: u64,
    lost: u64,
    late: u64,
    last: Option<Instant>,
    longest: Duration,
}

impl Source {
    fn new(peer: PublicKey, name: String, again: bool) -> Self {
        Self {
            peer,
            again,
            name,
            next: 0,
            got: 0,
            lost: 0,
            late: 0,
            last: None,
            longest: Duration::ZERO,
        }
    }

    fn report(&self, channel: usize) {
        println!(
            "listener: sender {} ({}) packets={} ({:.1} s) lost={} reordered={} longest wait={:.1} ms",
            channel + 1,
            self.name,
            self.got,
            self.got as f64 * FRAMES as f64 / 48_000.0,
            // Whatever turned up late, out of order, was first counted as lost.
            self.lost.saturating_sub(self.late),
            self.late,
            self.longest.as_secs_f64() * 1e3
        );
    }
}

pub const NOTHING: &str = "no audio arrived: check pairing, the address, firewall and VPN";

/// Receives while `running`. Calls `on_packet` for each packet as it arrives, and with None at
/// least every 200 ms while nothing does. It also hears whether any computer is connected.
/// Returns how many packets came.
pub fn receive(
    server: &mut Server,
    running: impl Fn() -> bool,
    name_of: impl Fn(&PublicKey) -> String,
    mut on_packet: impl FnMut(bool, Option<Received>) -> Result<(), Box<dyn Error>>,
) -> Result<u64, Box<dyn Error>> {
    let mut connected = [false; CHANNELS];
    let mut sources = [const { None::<Source> }; CHANNELS];
    while running() {
        let (channel, first, at, p) = match server.receive() {
            Heard::Audio {
                channel,
                first,
                at,
                packet,
            } => (channel, first, at, packet),
            Heard::Joined { channel, peer } => {
                connected[channel] = true;
                let name = name_of(&peer);
                println!("hearing {name} as sender {}", channel + 1);
                let again = sources[channel].as_ref().is_some_and(|s| s.peer == peer);
                if let Some(old) = sources[channel].replace(Source::new(peer, name, again)) {
                    old.report(channel);
                }
                continue;
            }
            Heard::Left { channel } => {
                connected[channel] = false;
                println!("sender {} left", channel + 1);
                continue;
            }
            Heard::Nothing => {
                on_packet(connected.contains(&true), None)?;
                continue;
            }
        };
        let Some(s) = &mut sources[channel] else {
            continue;
        };
        if p.seq < s.next {
            s.late += 1;
        } else {
            s.lost += p.seq - s.next;
            s.next = p.seq + 1;
        }
        s.got += 1;
        if let Some(last) = s.last.replace(at) {
            s.longest = s.longest.max(at - last);
        }
        let first = match (first, s.again) {
            (false, _) => First::No,
            (true, false) => First::New,
            (true, true) => First::Again,
        };
        let received = Received {
            channel,
            first,
            block: p.position / FRAMES as u64,
            at,
            audio: &p.audio.map(|s| s as f32 / 32768.0),
        };
        on_packet(true, Some(received))?;
    }
    for (i, s) in sources.iter().enumerate() {
        if let Some(s) = s {
            s.report(i);
        }
    }
    if server.refused > 0 {
        println!("listener: refused={}", server.refused);
    }
    Ok(sources.iter().flatten().map(|s| s.got).sum())
}
