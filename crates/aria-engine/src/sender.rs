//! Cuts sound into packets, and sends nothing while nothing plays.

use std::time::{Duration, Instant};

use aria_core::{FRAMES, SAMPLES, SILENT_BLOCKS};
use aria_net::link::Transmitter;

/// Cuts captured sound into packets and sends them over an encrypted link.
pub struct Sender {
    pub link: Transmitter,
    audio: [i16; SAMPLES],
    fill: usize,
    /// 5 ms blocks so far, sent or not.
    pub blocks: u64,
    /// Silent ones in a row, and how many were not sent because of that.
    quiet: u32,
    spared: u64,
    failed: u64,
    last: Option<Instant>,
    longest: Duration,
}

impl Sender {
    pub fn new(link: Transmitter) -> Self {
        Self {
            link,
            audio: [0; SAMPLES],
            fill: 0,
            blocks: 0,
            quiet: 0,
            spared: 0,
            failed: 0,
            last: None,
            longest: Duration::ZERO,
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.longest = self.longest.max(now - last);
        }
        for &s in samples {
            self.audio[self.fill] = (s * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            self.fill += 1;
            if self.fill == SAMPLES {
                let silent = self.audio.iter().all(|s| *s == 0);
                self.quiet = if silent { self.quiet + 1 } else { 0 };
                if self.quiet > SILENT_BLOCKS {
                    self.quiet = SILENT_BLOCKS + 1;
                    self.spared += 1;
                } else if !self.link.send(self.blocks * FRAMES as u64, &self.audio) {
                    self.failed += 1;
                }
                self.blocks += 1;
                self.fill = 0;
            }
        }
    }

    pub fn report(&self) {
        println!(
            "sender: packets={} silent, spared={} not sent={} longest pause={:.1} ms",
            self.blocks - self.spared,
            self.spared,
            self.failed,
            self.longest.as_secs_f64() * 1e3
        );
    }
}
