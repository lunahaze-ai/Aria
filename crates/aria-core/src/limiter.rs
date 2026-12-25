//! Look-ahead peak limiter. Sound below the ceiling passes through unchanged, bit for bit.

/// Just under full scale, so one computer playing alone is practically never touched.
pub const CEILING: f32 = 0.98;
/// Look-ahead, and how long the gain takes to come down: 2 ms.
const WINDOW: usize = 96;
/// Delay added to all sound, in frames.
pub const DELAY: usize = WINDOW - 1;
/// The gain recovers with a time constant of about 100 ms.
const RECOVERY: f32 = 1.0 / 4_800.0;

pub struct Limiter {
    sound: [[f32; 2]; WINDOW],
    /// Gain each recent frame needs to stay under the ceiling.
    needed: [f32; WINDOW],
    /// `needed`, held over the window and released slowly.
    held: [f32; WINDOW],
    at: usize,
    /// Frames for which nothing has needed limiting.
    quiet: usize,
    level: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            sound: [[0.0; 2]; WINDOW],
            needed: [1.0; WINDOW],
            held: [1.0; WINDOW],
            at: 0,
            quiet: 2 * WINDOW,
            level: 1.0,
        }
    }
}

impl Limiter {
    /// Limits interleaved stereo in place. Returns the lowest gain used.
    pub fn process(&mut self, audio: &mut [f32]) -> f32 {
        let mut lowest = 1.0f32;
        for frame in audio.as_chunks_mut::<2>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            let needed = if peak > CEILING { CEILING / peak } else { 1.0 };
            self.sound[self.at] = *frame;
            self.needed[self.at] = needed;
            self.quiet = if needed < 1.0 || self.level < 1.0 {
                0
            } else {
                self.quiet + 1
            };
            let oldest = (self.at + 1) % WINDOW;
            let mut gain = 1.0;
            if self.quiet < 2 * WINDOW {
                let floor = self.needed.iter().copied().fold(1.0, f32::min);
                self.level += (1.0 - self.level) * RECOVERY;
                // Steps this small round to nothing, so finish the last 0.01 dB at once.
                if self.level > 0.999 {
                    self.level = 1.0;
                }
                self.level = self.level.min(floor);
                self.held[self.at] = self.level;
                // Averaging turns the sudden drop into a ramp that is complete by the peak.
                gain = self.held.iter().sum::<f32>() / WINDOW as f32;
            }
            // The clamp only catches rounding.
            *frame = self.sound[oldest];
            if gain < 1.0 {
                *frame = frame.map(|s| (s * gain).clamp(-CEILING, CEILING));
            }
            lowest = lowest.min(gain);
            self.at = oldest;
        }
        lowest
    }
}
