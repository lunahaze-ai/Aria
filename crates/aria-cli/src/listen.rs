//! Phase 0 listener: UDP to the default output through a small fixed buffer.
//! The adaptive jitter buffer and drift correction are Phase 1.

use std::error::Error;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::packet::{self, FRAMES, SAMPLES};

/// Sound held back before playback starts, to ride out uneven arrival.
const TARGET_MS: usize = 30;
const TARGET: usize = TARGET_MS * 48 * 2;
/// Above this, skip back to the target so delay cannot creep up.
const MAX: usize = TARGET * 3;

#[derive(Default)]
struct Stats {
    underruns: AtomicU64,
    skips: AtomicU64,
}

/// Plays 48 kHz stereo on the default output until dropped.
pub struct Player {
    tx: rtrb::Producer<f32>,
    stats: Arc<Stats>,
    _stream: cpal::Stream,
}

impl Player {
    pub fn start() -> Result<Self, Box<dyn Error>> {
        let (tx, mut rx) = rtrb::RingBuffer::<f32>::new(48_000 * 2);
        let stats = Arc::new(Stats::default());
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no output device")?;
        let config = cpal::StreamConfig {
            channels: 2,
            sample_rate: cpal::SAMPLE_RATE_48K,
            buffer_size: cpal::BufferSize::Default,
        };
        let (shared, mut playing) = (stats.clone(), false);
        let stream = device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let ready = rx.slots();
                if ready > MAX {
                    if let Ok(chunk) = rx.read_chunk(ready - TARGET) {
                        chunk.commit_all();
                    }
                    shared.skips.fetch_add(1, Relaxed);
                }
                playing |= ready >= TARGET;
                if playing && rx.slots() < out.len() {
                    playing = false;
                    shared.underruns.fetch_add(1, Relaxed);
                }
                if !playing || rx.pop_entire_slice(out).is_err() {
                    out.fill(0.0);
                }
            },
            |e| eprintln!("output: {e}"),
            None,
        )?;
        stream.play()?;

        Ok(Self {
            tx,
            stats,
            _stream: stream,
        })
    }

    /// Queues a packet, after silence for any packets missing just before it.
    pub fn push(&mut self, audio: &[f32; SAMPLES], missing: u64) {
        // Keep timing right across short gaps; a long gap just refills the buffer.
        if missing <= 20 {
            for _ in 0..missing {
                let _ = self.tx.push_entire_slice(&[0.0; SAMPLES]);
            }
        }
        let _ = self.tx.push_entire_slice(audio);
    }

    pub fn underruns(&self) -> u64 {
        self.stats.underruns.load(Relaxed)
    }
}

/// Receives and plays for `secs`.
pub fn run(socket: UdpSocket, secs: f64) -> Result<(), Box<dyn Error>> {
    let mut player = Player::start()?;
    let start = Instant::now();
    let mut seen = 0;
    receive(socket, secs, |packet| {
        if let Some((audio, missing)) = packet {
            player.push(audio, missing);
        }
        if player.underruns() != seen {
            seen = player.underruns();
            println!(
                "  underrun #{seen} at {:.2} s",
                start.elapsed().as_secs_f64()
            );
        }
        Ok(())
    })?;
    println!(
        "player: underruns={} skips={}",
        player.underruns(),
        player.stats.skips.load(Relaxed)
    );
    Ok(())
}

/// One received packet's sound, and how many packets were missing just before it.
type Received<'a> = Option<(&'a [f32; SAMPLES], u64)>;

/// Receives for `secs`. Calls `on_packet` for each packet in order, and with None at least
/// every 200 ms while nothing arrives.
pub fn receive(
    socket: UdpSocket,
    secs: f64,
    mut on_packet: impl FnMut(Received) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let start = Instant::now();
    let mut buf = [0; 1500];
    let mut source: Option<(SocketAddr, u32)> = None;
    let mut next = 0u64;
    let (mut got, mut lost, mut late, mut bad) = (0u64, 0u64, 0u64, 0u64);
    let mut last: Option<Instant> = None;
    let mut max_wait = Duration::ZERO;
    while start.elapsed().as_secs_f64() < secs {
        // A Windows UDP socket can also report an earlier send's failure here; both just retry.
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            on_packet(None)?;
            continue;
        };
        let Some(p) = packet::decode(&buf[..n]) else {
            bad += 1;
            continue;
        };
        // The first valid sender wins for the whole run.
        if *source.get_or_insert_with(|| {
            println!("receiving from {from}");
            next = p.seq;
            (from, p.stream)
        }) != (from, p.stream)
        {
            bad += 1;
            continue;
        }
        if p.seq < next {
            late += 1;
            continue;
        }
        let missing = p.seq - next;
        lost += missing;
        if missing > 0 {
            println!(
                "  lost {missing} packets at {:.2} s",
                start.elapsed().as_secs_f64()
            );
        }
        on_packet(Some((&p.audio.map(|s| s as f32 / 32768.0), missing)))?;
        next = p.seq + 1;
        got += 1;
        let now = Instant::now();
        if let Some(l) = last {
            max_wait = max_wait.max(now - l);
        }
        last = Some(now);
    }
    println!(
        "listener: packets={got} ({:.1} s) lost={lost} late={late} rejected={bad} longest wait={:.1} ms",
        got as f64 * FRAMES as f64 / 48_000.0,
        max_wait.as_secs_f64() * 1e3
    );
    if got == 0 {
        return Err("no audio arrived: check the address, firewall and VPN".into());
    }
    Ok(())
}
