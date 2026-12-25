//! Adaptive jitter buffer with clock drift correction, for one remote laptop.
//!
//! `push` and `pull` never allocate, lock or block, so both may run in an audio callback.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

use crate::timing::{Arrivals, MAX_MS, Speed};
use crate::{Block, FRAMES, SAMPLES, SILENT_BLOCKS};

const SLOTS: u64 = 256; // 1.28 s of packets
const FADE_BLOCKS: u32 = 4; // a gap fades to silence within 20 ms
/// Far beyond any target: skip ahead instead of playing very late sound.
const TOO_LATE_MS: f64 = MAX_MS + 60.0;
/// With nothing arriving for this long, the next packet starts afresh.
const RESTART_US: i64 = 500_000;
/// After running out, resume only once this much sound is ready, or half the target if that is
/// less. The first packets after a stall come while the rest are still on their way.
const READY_MS: f64 = 30.0;
/// If that takes this long although packets arrive, the network has become slower for good.
const SLOWER_BLOCKS: u32 = 40; // 0.2 s
const ARRIVING_US: i64 = 25_000;
/// After this much digital silence, missing packets mean that the sender has paused. A little
/// less than it sends, in case one of them is lost.
const PAUSED: usize = (SILENT_BLOCKS as usize - 20) * FRAMES;
/// Far beyond any real stream, and small enough that no sum here can overflow.
const LAST_BLOCK: u64 = 1 << 40;
/// Resampling filter length. It delays the sound by half of this, 1.3 ms.
const FILTER: usize = 128;
/// After a gap the filter still holds old sound; wait for it to pass, then blend.
const SETTLE: usize = 112;
const FADE: usize = FRAMES - SETTLE;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub packets: u64,
    pub late: u64,
    pub duplicates: u64,
    /// Times the sound ran out while a stream was active.
    pub underruns: u64,
    /// 5 ms blocks replaced because a packet was missing.
    pub concealed: u64,
    /// Times playback skipped ahead after a long stall.
    pub skips: u64,
    /// Silent 5 ms blocks removed to reduce delay.
    pub trimmed: u64,
    pub delay_ms: f32,
    pub target_ms: f32,
    /// The parts of the target: uneven arrival, and the largest request from the output.
    pub jitter_ms: f32,
    pub block_ms: f32,
    pub speed_ppm: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// Nothing to play; the next packet starts a stream.
    Idle,
    /// Gathering the first packets of a stream; earlier ones may still turn up.
    Starting,
    /// Holding playback until enough delay has built up.
    Waiting,
    Playing,
}

pub struct JitterBuffer {
    slots: Box<[(Option<u64>, Block)]>,
    state: State,
    position: u64, // next frame to play
    end: u64,      // just after the newest frame received
    last_arrival: i64,
    arrivals: Arrivals,
    speed: Speed,
    resampler: Async<f32>,
    input: Vec<f32>,
    /// The last block played, used to cover gaps.
    last: Block,
    quiet: usize, // frames of digital silence just played
    waited: u32,  // blocks since playback ran out, while packets arrived
    gap: u32,     // blocks covered so far in this gap
    ready: Block,
    unread: usize, // samples of `ready` not handed out yet
    stats: Stats,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self::with_filter(FILTER)
    }

    /// For long simulations: a short filter sounds worse, but timing does not depend on it.
    #[doc(hidden)]
    pub fn with_filter(length: usize) -> Self {
        let filter = SincInterpolationParameters::new(length, WindowFunction::BlackmanHarris2)
            .oversampling_factor(512)
            .interpolation(SincInterpolationType::Linear);
        let resampler = Async::new_sinc(1.0, 1.001, &filter, FRAMES, 2, FixedAsync::Output)
            .expect("constant, valid settings");
        let input = vec![0.0; resampler.input_frames_max().max(2 * FRAMES) * 2];
        Self {
            slots: vec![(None, [0.0; SAMPLES]); SLOTS as usize].into_boxed_slice(),
            state: State::Idle,
            position: 0,
            end: 0,
            last_arrival: 0,
            arrivals: Arrivals::new(),
            speed: Speed::default(),
            resampler,
            input,
            last: [0.0; SAMPLES],
            quiet: 0,
            waited: 0,
            gap: FADE_BLOCKS,
            ready: [0.0; SAMPLES],
            unread: 0,
            stats: Stats::default(),
        }
    }

    /// Ready for a different sender. Does not allocate.
    pub fn reset(&mut self) {
        self.rejoin();
        self.arrivals.reset();
        self.speed = Speed::default();
    }

    /// Ready for the same sender after a lost connection. Keeps what was learned about its
    /// network and clock. Does not allocate.
    pub fn rejoin(&mut self) {
        self.state = State::Idle;
        self.quiet = 0;
        self.arrivals.restart();
        self.speed.settle();
        self.resampler.reset();
        self.last = [0.0; SAMPLES];
        self.gap = FADE_BLOCKS;
        self.unread = 0;
        self.stats = Stats::default();
    }

    pub fn is_playing(&self) -> bool {
        self.state == State::Playing
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Adds a received packet. `seq` is its place in the sender's time in blocks, counting any
    /// silence that was not sent. `now` is its arrival time in microseconds.
    pub fn push(&mut self, seq: u64, audio: &Block, now: i64) {
        if seq > LAST_BLOCK {
            return;
        }
        self.stats.packets += 1;
        let start = seq * FRAMES as u64;
        let jumped = start >= self.position + (SLOTS - 1) * FRAMES as u64;
        if self.state == State::Idle || jumped {
            self.slots.iter_mut().for_each(|s| s.0 = None);
            self.arrivals.restart();
            self.speed.settle();
            self.position = start;
            self.end = start;
            self.state = State::Starting;
        }
        if self.state == State::Starting {
            self.position = self.position.min(start);
        }
        self.last_arrival = now;
        self.arrivals.packet(seq, now);
        if start + (FRAMES as u64) <= self.position {
            self.stats.late += 1;
            return;
        }
        let slot = &mut self.slots[(seq % SLOTS) as usize];
        if slot.0 == Some(seq) {
            self.stats.duplicates += 1;
            return;
        }
        slot.0 = Some(seq);
        slot.1 = *audio;
        self.end = self.end.max(start + FRAMES as u64);
    }

    /// Fills `out` with interleaved stereo. `now` is the current time in microseconds.
    pub fn pull(&mut self, out: &mut [f32], now: i64) {
        self.arrivals.block(out.len() / 2);
        let mut filled = 0;
        while filled < out.len() {
            if self.unread == 0 {
                self.next_block(now);
                self.unread = SAMPLES;
            }
            let n = self.unread.min(out.len() - filled);
            let from = SAMPLES - self.unread;
            out[filled..filled + n].copy_from_slice(&self.ready[from..from + n]);
            filled += n;
            self.unread -= n;
        }
        if self.state != State::Idle {
            // Measured after taking a whole request, so add it back to compare with the target.
            let taken = out.len() as f64 / 96.0;
            let delay = self.arrivals.delay_ms(self.position, now) + taken;
            let target = self.arrivals.target_ms();
            self.stats.delay_ms = delay as f32;
            self.stats.target_ms = target as f32;
            (self.stats.jitter_ms, self.stats.block_ms) = {
                let (jitter, block) = self.arrivals.parts_ms();
                (jitter as f32, block as f32)
            };
            self.speed.reference_moved(self.arrivals.take_moved_ms());
            if self.state == State::Playing {
                let ppm = self.speed.update(delay, target, taken / 1e3);
                // Fewer output frames per input frame plays faster.
                let _ = self.resampler.set_resample_ratio(1.0 - ppm * 1e-6, true);
                self.stats.speed_ppm = ppm as f32;
            }
        }
    }

    fn next_block(&mut self, now: i64) {
        let mut delay = self.arrivals.delay_ms(self.position, now);
        let target = self.arrivals.target_ms();
        match self.state {
            State::Idle => return self.cover_gap(),
            State::Starting | State::Waiting if now - self.last_arrival > RESTART_US => {
                self.state = State::Idle;
                return self.cover_gap();
            }
            State::Waiting if !self.enough_ready(delay, target) => {
                self.waited += (now - self.last_arrival < ARRIVING_US) as u32;
                if self.waited > SLOWER_BLOCKS {
                    self.waited = 0;
                    self.arrivals.restart();
                }
                return self.cover_gap();
            }
            State::Starting | State::Waiting
                if delay < target || self.position + (FRAMES as u64) >= self.end =>
            {
                return self.cover_gap();
            }
            State::Starting | State::Waiting => {
                self.state = State::Playing;
                self.speed.settle();
                if self.paused() {
                    // Play the first sound in full: no blending from what came before, which
                    // was silence, and no skipping. Excess delay goes in a later silence.
                    self.gap = 0;
                } else if delay > target + 5.0 {
                    // Nothing is playing, so any excess delay can go at once.
                    self.skip(delay - target);
                    delay = target;
                }
            }
            State::Playing => {}
        }
        if delay > TOO_LATE_MS {
            self.skip(delay - target);
            self.stats.skips += 1;
        }
        let mut frames = self.resampler.input_frames_next();
        // Shorten the delay for free while nothing can be heard.
        let spare = delay - target > 5.0 + FRAMES as f64 / 48.0;
        if spare
            && self.last_is_silent()
            && self.read(2 * FRAMES)
            && self.input_is_silent(2 * FRAMES)
        {
            self.position += FRAMES as u64;
            self.quiet += FRAMES;
            self.speed.settle();
            self.stats.trimmed += 1;
            frames = self.resampler.input_frames_next();
        }
        if !self.read(frames) {
            let left = self.end.saturating_sub(self.position) as usize;
            if left < frames && self.paused() && self.read(left) && self.input_is_silent(left) {
                // The next packet starts afresh, however long the pause lasts.
                self.state = State::Idle;
                return self.cover_gap();
            }
            if self.position + frames as u64 > self.end {
                // Nothing newer either: wait, which also builds up more delay.
                self.stats.underruns += 1;
                self.wait();
            } else if delay < target - 3.0 {
                // Probably late rather than lost: wait for the larger delay now needed.
                self.stats.concealed += 1;
                self.wait();
            } else {
                self.stats.concealed += 1;
                self.position += frames as u64;
            }
            return self.cover_gap();
        }
        self.position += frames as u64;
        self.quiet = if self.input_is_silent(frames) {
            self.quiet + frames
        } else {
            0
        };
        let mut fresh = [0.0; SAMPLES];
        let done = InterleavedSlice::new(&self.input[..], 2, frames)
            .ok()
            .zip(InterleavedSlice::new_mut(&mut fresh[..], 2, FRAMES).ok());
        if let Some((input, mut output)) = done {
            let _ = self
                .resampler
                .process_into_buffer(&input, &mut output, None);
        }
        if self.gap > 0 {
            // Blend from the cover sound into the real one.
            self.cover_gap();
            for i in 0..FRAMES {
                let new = (i.saturating_sub(SETTLE) as f32 / FADE as f32).min(1.0);
                for c in 0..2 {
                    let k = i * 2 + c;
                    fresh[k] = fresh[k] * new + self.ready[k] * (1.0 - new);
                }
            }
            self.gap = 0;
        }
        self.ready = fresh;
        self.last = fresh;
    }

    /// Whether playback can resume, counting only what is left after skipping excess delay.
    fn enough_ready(&self, delay: f64, target: f64) -> bool {
        let ready = self.end.saturating_sub(self.position) as f64 / 48.0;
        ready - (delay - target).max(0.0) >= READY_MS.min(target / 2.0)
    }

    /// Stops playing until there is enough again.
    fn wait(&mut self) {
        self.state = State::Waiting;
        self.waited = 0;
    }

    fn skip(&mut self, ms: f64) {
        self.position = (self.position + (ms * 48.0) as u64).min(self.end);
        self.gap = self.gap.max(1); // blend into the new place
        self.speed.settle();
    }

    fn paused(&self) -> bool {
        self.quiet >= PAUSED
    }

    /// Copies the next `frames` frames into `input`; false if any packet is missing. During a
    /// pause, what was not sent is silence.
    fn read(&mut self, frames: usize) -> bool {
        if self.input.len() < frames * 2 {
            return false;
        }
        let paused = self.paused();
        let mut done = 0;
        while done < frames {
            let at = self.position + done as u64;
            let (seq, offset) = (at / FRAMES as u64, (at % FRAMES as u64) as usize);
            let slot = &self.slots[(seq % SLOTS) as usize];
            let n = (FRAMES - offset).min(frames - done);
            let to = &mut self.input[done * 2..(done + n) * 2];
            if slot.0 == Some(seq) {
                to.copy_from_slice(&slot.1[offset * 2..(offset + n) * 2]);
            } else if paused && at < self.end {
                to.fill(0.0);
            } else {
                return false;
            }
            done += n;
        }
        true
    }

    fn input_is_silent(&self, frames: usize) -> bool {
        self.input[..frames * 2].iter().all(|s| *s == 0.0)
    }

    fn last_is_silent(&self) -> bool {
        self.last.iter().all(|s| *s == 0.0)
    }

    /// Writes the last sound back and forth, fading out, so that nothing clicks.
    fn cover_gap(&mut self) {
        let from = 1.0 - self.gap.min(FADE_BLOCKS) as f32 / FADE_BLOCKS as f32;
        let step = 1.0 / (FADE_BLOCKS as usize * FRAMES) as f32;
        for i in 0..FRAMES {
            let source = if self.gap.is_multiple_of(2) {
                FRAMES - 1 - i
            } else {
                i
            };
            let gain = (from - i as f32 * step).max(0.0);
            self.ready[i * 2] = self.last[source * 2] * gain;
            self.ready[i * 2 + 1] = self.last[source * 2 + 1] * gain;
        }
        self.gap = (self.gap + 1).min(FADE_BLOCKS);
    }
}
