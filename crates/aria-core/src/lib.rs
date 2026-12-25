//! Aria's audio logic. No operating system calls, so everything here can be simulated.
pub mod jitter;
pub mod limiter;
pub mod mixer;
pub mod realtime;
mod timing;

pub const RATE: usize = 48_000;
/// One packet: 5 ms of stereo.
pub const FRAMES: usize = 240;
pub const SAMPLES: usize = FRAMES * 2;
pub type Block = [f32; SAMPLES];

/// After this many blocks of digital silence (500 ms), a sender stops sending until there is
/// sound again.
pub const SILENT_BLOCKS: u32 = 100;
