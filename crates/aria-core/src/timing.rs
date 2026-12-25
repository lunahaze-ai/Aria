//! Decides how much delay the network currently needs, and how fast to play to hold it.
//!
//! Times are in microseconds on the listener's clock.

const PACKET_US: i64 = 5_000;
const WINDOW: usize = 2_000; // 10 s of packets
const OBSERVE_US: i64 = 10_000_000;
const CATCHING_UP_US: i64 = 4_000;
/// A bigger change than this at once is a new reference, not two clocks drifting apart.
const STEP_MS: f64 = 1.0;
const BLOCK_PERIOD_MS: f64 = 5_000.0;
const EVERY: usize = 20; // refresh the statistics every 100 ms

pub const MIN_MS: f64 = 15.0;
/// Only an uneven network gets this far. Real Wi-Fi needed it; see DECISIONS.md.
pub const MAX_MS: f64 = 200.0;
/// Until the network has been observed.
const START_MS: f64 = 40.0;
const MARGIN_MS: f64 = 3.0;
/// After a late packet, keep the larger delay this long, then let it fade.
const HOLD_S: f64 = 30.0;
const FADE_S: f64 = 20.0;
/// Wi-Fi holds packets back only every few minutes, so also remember the latest packet of each
/// 10 s for 10 minutes. The second-worst of these counts: a single bad moment adds no lasting
/// delay, but repeated ones do.
const PEAKS: usize = 60;
const PEAK_US: i64 = 10_000_000;

/// Tracks how unevenly packets arrive.
pub struct Arrivals {
    /// Arrival time minus media time of recent packets. Only differences between them matter.
    recent: Box<[i64; WINDOW]>,
    scratch: Box<[i64; WINDOW]>,
    count: usize,
    fastest: i64,
    jitter_ms: f64,
    held_ms: f64,
    /// Lateness of the latest packet in each recent period of `PEAK_US`.
    peaks_ms: [f64; PEAKS],
    peak: usize,
    peak_started: i64,
    second_worst_ms: f64,
    /// Reference changes not yet passed on to the speed controller.
    moved_ms: f64,
    held_until: i64,
    updated: i64,
    /// Longest stretch the output asked for at once, in this period and the previous one.
    /// Not for ever: the first request fills the device's whole empty buffer.
    blocks_ms: [f64; 2],
    period_ms: f64,
}

impl Arrivals {
    pub fn new() -> Self {
        Self {
            recent: Box::new([0; WINDOW]),
            scratch: Box::new([0; WINDOW]),
            count: 0,
            fastest: 0,
            jitter_ms: 0.0,
            held_ms: START_MS,
            peaks_ms: [0.0; PEAKS],
            peak: 0,
            peak_started: 0,
            second_worst_ms: 0.0,
            moved_ms: 0.0,
            held_until: 0,
            updated: 0,
            blocks_ms: [0.0; 2],
            period_ms: 0.0,
        }
    }

    /// Forget everything. Does not allocate.
    pub fn reset(&mut self) {
        self.count = 0;
        self.fastest = 0;
        self.jitter_ms = 0.0;
        self.held_ms = START_MS;
        self.peaks_ms = [0.0; PEAKS];
        self.second_worst_ms = 0.0;
        self.moved_ms = 0.0;
        self.held_until = 0;
        self.updated = 0;
    }

    /// Start observing again, for example after a silence. Keeps the delay learned so far
    /// until there is a full window of new observations.
    pub fn restart(&mut self) {
        if self.count > 0 {
            self.held_ms = self.target_ms();
        }
        self.count = 0;
        self.jitter_ms = 0.0;
    }

    pub fn packet(&mut self, seq: u64, arrival: i64) {
        let transit = arrival - seq as i64 * PACKET_US;
        // A backlog arriving after an outage: each packet is less late than the one before.
        // That says nothing about normal jitter, so do not learn from it.
        if self.count > 0 && transit < self.fastest - CATCHING_UP_US {
            self.restart();
        }
        if self.count == 0 {
            self.fastest = transit;
            self.held_until = self.held_until.max(arrival + OBSERVE_US);
            self.updated = arrival;
        }
        self.recent[self.count % WINDOW] = transit;
        self.count += 1;
        self.set_reference(self.fastest.min(transit));

        let lateness = (transit - self.fastest) as f64 / 1e3;
        if arrival - self.peak_started > PEAK_US {
            self.peak_started = arrival;
            self.peak = (self.peak + 1) % PEAKS;
            self.peaks_ms[self.peak] = 0.0;
        }
        self.peaks_ms[self.peak] = self.peaks_ms[self.peak].max(lateness);
        let needed = lateness + self.block_ms() + MARGIN_MS;
        if needed > self.target_ms() {
            self.held_ms = needed.min(MAX_MS);
            self.held_until = arrival + (HOLD_S * 1e6) as i64;
        }
        if self.count.is_multiple_of(EVERY) {
            self.refresh(arrival);
        }
    }

    fn refresh(&mut self, now: i64) {
        let n = self.count.min(WINDOW);
        let sorted = &mut self.scratch[..n];
        sorted.copy_from_slice(&self.recent[..n]);
        let (_, late, _) = sorted.select_nth_unstable(n * 99 / 100);
        let late = *late;
        // A fresh minimum lets the reference follow the two computers' clocks as they drift.
        let before = self.fastest;
        self.set_reference(self.recent[..n].iter().copied().min().unwrap_or(0));
        // The held delay was measured from the old reference.
        let rose = ((self.fastest - before) as f64 / 1e3).max(0.0);
        self.held_ms -= rose;
        if rose > STEP_MS {
            // The whole network became slower, so packets since then were not really late.
            for i in [self.peak, (self.peak + PEAKS - 1) % PEAKS] {
                self.peaks_ms[i] = (self.peaks_ms[i] - rose).max(0.0);
            }
        }
        let mut worst = [0.0f64; 2];
        for p in self.peaks_ms {
            if p > worst[0] {
                worst = [p, worst[0]];
            } else {
                worst[1] = worst[1].max(p);
            }
        }
        self.second_worst_ms = worst[1];
        self.jitter_ms = (late - self.fastest) as f64 / 1e3;
        if now > self.held_until {
            let passed = (now - self.updated) as f64 / 1e6;
            self.held_ms -= self.held_ms * (passed / FADE_S).clamp(0.0, 1.0);
        }
        self.updated = now;
    }

    fn set_reference(&mut self, fastest: i64) {
        let moved = (fastest - self.fastest) as f64 / 1e3;
        if moved.abs() > STEP_MS {
            self.moved_ms += moved;
        }
        self.fastest = fastest;
    }

    /// How much `delay_ms` just dropped although the sound itself did not move.
    pub fn take_moved_ms(&mut self) -> f64 {
        std::mem::take(&mut self.moved_ms)
    }

    pub fn parts_ms(&self) -> (f64, f64) {
        (self.jitter_ms, self.block_ms())
    }

    pub fn block(&mut self, frames: usize) {
        let ms = frames as f64 / 48.0;
        self.period_ms += ms;
        if self.period_ms > BLOCK_PERIOD_MS {
            self.period_ms = 0.0;
            self.blocks_ms = [0.0, self.blocks_ms[0]];
        }
        self.blocks_ms[0] = self.blocks_ms[0].max(ms);
    }

    fn block_ms(&self) -> f64 {
        self.blocks_ms[0].max(self.blocks_ms[1])
    }

    /// The delay to aim for.
    pub fn target_ms(&self) -> f64 {
        (self.jitter_ms.max(self.second_worst_ms) + self.block_ms() + MARGIN_MS)
            .max(self.held_ms)
            .clamp(MIN_MS, MAX_MS)
    }

    /// How far playback at `position` (in frames) is behind the fastest packets, in ms.
    pub fn delay_ms(&self, position: u64, now: i64) -> f64 {
        (now - self.fastest) as f64 / 1e3 - position as f64 / 48.0
    }
}

/// Slow controller that holds the delay with tiny speed changes.
///
/// It lowers its own goal gradually and adds the speed that needs, so that shrinking the delay
/// on purpose is not mistaken for a difference between the two computers' clocks.
#[derive(Default)]
pub struct Speed {
    goal_ms: Option<f64>,
    error_ms: f64,
    clock_ppm: f64,
}

impl Speed {
    const LIMIT_PPM: f64 = 500.0;
    const SHRINK_PPM: f64 = 300.0;
    const EASE_MS: f64 = 3.0;
    const PER_MS: f64 = 60.0;
    const PER_MS_SECOND: f64 = 1.0;

    /// Returns ppm; positive plays faster.
    pub fn update(&mut self, delay_ms: f64, target_ms: f64, seconds: f64) -> f64 {
        let previous = self.goal_ms.unwrap_or(delay_ms);
        // Ease in and out: a sudden speed change is easier to hear than a gradual one.
        let excess = ((previous - target_ms) / Self::EASE_MS).clamp(0.0, 1.0);
        let shrinking = Self::SHRINK_PPM * excess;
        let goal = (previous - shrinking * 1e-3 * seconds).max(target_ms);
        self.goal_ms = Some(goal);

        self.error_ms += (delay_ms - goal - self.error_ms) * seconds.min(1.0);
        let wanted = shrinking + self.clock_ppm + Self::PER_MS * self.error_ms;
        // At the limit the error says nothing about the clocks.
        if wanted.abs() < Self::LIMIT_PPM {
            self.clock_ppm += Self::PER_MS_SECOND * self.error_ms * seconds;
        }
        wanted.clamp(-Self::LIMIT_PPM, Self::LIMIT_PPM)
    }

    /// The reference for measuring delay moved, but the sound did not.
    pub fn reference_moved(&mut self, ms: f64) {
        self.goal_ms = self.goal_ms.map(|g| g - ms);
    }

    /// The delay just changed abruptly. Keeps the learned clock difference.
    pub fn settle(&mut self) {
        self.goal_ms = None;
        self.error_ms = 0.0;
    }
}
