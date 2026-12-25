//! Plays several computers at once: a buffer and a volume for each, then one limiter.
//!
//! Nothing here allocates after `new`, so all of it may run in an audio callback.

use crate::Block;
use crate::jitter::{JitterBuffer, Stats};
use crate::limiter::Limiter;

pub const CHANNELS: usize = 4;
/// A full fade, in or out: 80 ms. Volume changes move at the same rate.
const FADE_STEP: f32 = 1.0 / (0.08 * crate::RATE as f32);
const CHUNK: usize = 9_600; // samples mixed at a time; outputs ask for far less

struct Channel {
    buffer: JitterBuffer,
    open: bool,
    /// Becomes true at the first sound, so the fade-in is not spent on waiting.
    started: bool,
    volume: f32,
    gain: f32,
}

pub struct Mixer {
    channels: [Channel; CHANNELS],
    limiter: Limiter,
    scratch: Vec<f32>,
    stopping: bool,
    lowest_gain: f32,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            channels: std::array::from_fn(|_| Channel {
                buffer: JitterBuffer::new(),
                open: false,
                started: false,
                volume: 1.0,
                gain: 0.0,
            }),
            limiter: Limiter::default(),
            scratch: vec![0.0; CHUNK],
            stopping: false,
            lowest_gain: 1.0,
        }
    }

    /// Gives a channel to a new sender, forgetting the previous one.
    pub fn open(&mut self, channel: usize) {
        self.channels[channel].buffer.reset();
        self.reopen(channel);
    }

    /// Prepares a channel for the sender it had before, whose connection was lost.
    pub fn reopen(&mut self, channel: usize) {
        let c = &mut self.channels[channel];
        c.buffer.rejoin();
        (c.open, c.started, c.gain) = (true, false, 0.0);
    }

    /// Adds a packet, opening the channel if needed.
    pub fn push(&mut self, channel: usize, seq: u64, audio: &Block, now: i64) {
        if !self.channels[channel].open {
            self.open(channel);
        }
        self.channels[channel].buffer.push(seq, audio, now);
    }

    /// `volume`: 0 is silent, 1 leaves the sound as it was sent.
    pub fn set_volume(&mut self, channel: usize, volume: f32) {
        self.channels[channel].volume = volume.clamp(0.0, 1.0);
    }

    /// Fades everything out for good. `is_silent` tells when it is done.
    pub fn stop(&mut self) {
        self.stopping = true;
    }

    /// True once `stop` has finished fading, apart from the limiter's 2 ms.
    pub fn is_silent(&self) -> bool {
        self.channels.iter().all(|c| c.gain == 0.0)
    }

    pub fn stats(&self, channel: usize) -> Option<Stats> {
        let c = &self.channels[channel];
        c.open.then(|| c.buffer.stats())
    }

    /// The most the limiter has turned the sound down so far; 1 is not at all.
    pub fn lowest_gain(&self) -> f32 {
        self.lowest_gain
    }

    /// Fills `out` with interleaved stereo. `now` is the current time in microseconds.
    pub fn pull(&mut self, out: &mut [f32], now: i64) {
        out.fill(0.0);
        for part in out.chunks_mut(CHUNK) {
            for c in self.channels.iter_mut().filter(|c| c.open) {
                let sound = &mut self.scratch[..part.len()];
                c.buffer.pull(sound, now);
                c.started |= c.buffer.is_playing();
                let goal = match c.started && !self.stopping {
                    true => c.volume,
                    false => 0.0,
                };
                for (to, from) in part.chunks_mut(2).zip(sound.chunks(2)) {
                    c.gain += (goal - c.gain).clamp(-FADE_STEP, FADE_STEP);
                    for (t, f) in to.iter_mut().zip(from) {
                        *t += f * c.gain;
                    }
                }
            }
        }
        self.lowest_gain = self.lowest_gain.min(self.limiter.process(out));
    }
}
