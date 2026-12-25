//! Windows capture spike.
//!
//! A "tone" process stands in for the user's other apps (440 Hz). A separate "capture"
//! process stands in for Aria: it plays 1 kHz while capturing. They must be siblings,
//! because process loopback excludes the target's whole process *tree*.

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::GetProcessTimes;
use windows_core::Result;

use aria_platform::capture::{AudioPriority, Recorder, Signal, default_output, format};
pub use aria_platform::capture::{activate, endpoint_loopback, init_com};

const RATE: u32 = 48_000;
pub const OTHER_HZ: f64 = 440.0;
pub const OWN_HZ: f64 = 1000.0;
pub const TONE_DBFS: f64 = -40.0;
/// A tone is "present" above this and "absent" below `ABSENT_DBFS`; between is inconclusive.
const PRESENT_DBFS: f64 = -60.0;
pub const ABSENT_DBFS: f64 = -90.0;

/// Delay-test signal: 10 ms of noise every 500 ms.
pub const BURST_FRAMES: usize = 480;
pub const BURST_PERIOD_MS: usize = 500;

/// Fixed pseudo-random noise (xorshift), at most about -26 dBFS and never exactly zero.
pub fn burst() -> impl Iterator<Item = f32> {
    let mut state = 0x9E37_79B9u32;
    (0..BURST_FRAMES).map(move |_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let s = (state as f32 / u32::MAX as f32 - 0.5) * 0.1;
        if s.abs() < 0.001 { 0.001 } else { s }
    })
}

/// Endless known noise: sample `n` can be computed directly, so lost or added sound shows up.
pub fn noise(n: u64) -> f32 {
    let mut z = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.02
}

/// Aria's own playback, for the role-switching test.
pub fn play_own(secs: f64) -> Result<()> {
    play_tone(Sound::Sine(OWN_HZ), secs, false)
}

#[derive(Clone, Copy, PartialEq)]
enum Sound {
    Sine(f64),
    Bursts,
    Noise,
}

/// Play a test signal on the default output. `mute_session` mutes only this app in the Windows mixer.
fn play_tone(signal: Sound, secs: f64, mute_session: bool) -> Result<()> {
    unsafe {
        let client: IAudioClient = default_output()?.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format(), None)?;
        let event = Signal::new()?;
        client.SetEventHandle(event.handle())?;
        let render: IAudioRenderClient = client.GetService()?;
        let volume: ISimpleAudioVolume = client.GetService()?;
        volume.SetMute(mute_session, std::ptr::null())?;
        let size = client.GetBufferSize()?;
        let amp = 10f64.powf(TONE_DBFS / 20.0);
        let noise: Vec<f32> = burst().collect();
        let mut n = 0u64;
        let _priority = AudioPriority::new()?;
        client.Start()?;
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < secs {
            event.wait();
            let free = size - client.GetCurrentPadding()?;
            if free == 0 {
                continue;
            }
            let p = render.GetBuffer(free)?.cast::<f32>();
            for i in 0..free as usize {
                let t = n as f64 / RATE as f64;
                let fade = (t / 0.05).min(1.0);
                let s = match signal {
                    Sound::Sine(hz) => (fade * amp * (std::f64::consts::TAU * hz * t).sin()) as f32,
                    Sound::Noise => self::noise(n),
                    Sound::Bursts => {
                        let at = n as usize % (BURST_PERIOD_MS * 48);
                        noise.get(at).copied().unwrap_or(0.0)
                    }
                };
                p.add(i * 2).write(s);
                p.add(i * 2 + 1).write(s);
                n += 1;
            }
            render.ReleaseBuffer(free, 0)?;
        }
        client.Stop()?;
        // Windows remembers per-app mute, so leave it off.
        volume.SetMute(false, std::ptr::null())?;
    }
    Ok(())
}

/// Feeds interleaved 48 kHz stereo to `sink` for `secs`; returns the number of gaps.
pub fn capture(client: &IAudioClient, secs: f64, mut sink: impl FnMut(&[f32])) -> Result<u32> {
    capture_while(client, secs, |samples| {
        sink(samples);
        true
    })
}

/// Like `capture`, but also ends when `sink` returns false.
pub fn capture_while(
    client: &IAudioClient,
    secs: f64,
    mut sink: impl FnMut(&[f32]) -> bool,
) -> Result<u32> {
    let mut wanted = true;
    let _priority = AudioPriority::new()?;
    let mut recorder = Recorder::start(client.clone())?;
    let start = Instant::now();
    while wanted && start.elapsed().as_secs_f64() < secs {
        recorder.wait();
        recorder.drain(|_, samples| wanted &= sink(samples))?;
    }
    Ok(recorder.gaps)
}

/// Level of one frequency in dBFS (Hann-windowed single-bin DFT).
pub fn level(x: &[f32], hz: f64) -> f64 {
    if x.is_empty() {
        return -200.0;
    }
    let (mut re, mut im, mut sum) = (0.0, 0.0, 0.0);
    for (i, &s) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / x.len() as f64).cos();
        let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / RATE as f64).sin_cos();
        re += w * s as f64 * cos;
        im += w * s as f64 * sin;
        sum += w;
    }
    20.0 * (2.0 * re.hypot(im) / sum).max(1e-10).log10()
}

/// The stand-in for Aria. `mode`: "self", "endpoint" (ordinary loopback) or a PID to exclude.
fn capture_role(mode: &str) -> Result<()> {
    let own = thread::spawn(|| {
        init_com()?;
        play_tone(Sound::Sine(OWN_HZ), 3.0, false)
    });
    thread::sleep(Duration::from_millis(300));
    let client = match mode {
        "endpoint" => endpoint_loopback()?,
        "self" => activate(
            std::process::id(),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        )?,
        pid => activate(
            pid.parse().expect("bad pid"),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        )?,
    };
    let mut x = Vec::new();
    let gaps = capture(&client, 2.3, |s| x.extend(s.iter().step_by(2)))?;
    own.join().unwrap()?;
    let settled = &x[x.len().min(RATE as usize / 2)..];
    let zero = settled.iter().all(|&s| s == 0.0);
    println!(
        "{:.1} {:.1} {} {gaps} {zero}",
        level(settled, OTHER_HZ),
        level(settled, OWN_HZ),
        settled.len()
    );
    Ok(())
}

/// Restores the output's mute and volume however the test ends.
struct Restore {
    volume: IAudioEndpointVolume,
    muted: bool,
    scalar: f32,
}
impl Restore {
    fn new() -> Result<Self> {
        unsafe {
            let volume: IAudioEndpointVolume = default_output()?.Activate(CLSCTX_ALL, None)?;
            let muted = volume.GetMute()?.as_bool();
            let scalar = volume.GetMasterVolumeLevelScalar()?;
            Ok(Self {
                volume,
                muted,
                scalar,
            })
        }
    }
    fn restore(&self) -> Result<()> {
        unsafe {
            self.volume
                .SetMasterVolumeLevelScalar(self.scalar, std::ptr::null())?;
            self.volume.SetMute(self.muted, std::ptr::null())
        }
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            eprintln!("COULD NOT RESTORE VOLUME: {e}");
        }
    }
}

pub struct Killed(pub Child);
impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Processor time a program has used, also after it ended.
pub fn cpu_secs(child: &Child) -> Result<f64> {
    use std::os::windows::io::AsRawHandle;
    let mut t = [FILETIME::default(); 4];
    let [created, ended, system, user] = &mut t;
    unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), created, ended, system, user)? };
    let secs =
        |t: &FILETIME| (((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) as f64 * 1e-7;
    Ok(secs(&t[2]) + secs(&t[3]))
}

pub fn me(args: &[&str]) -> Command {
    let mut c = Command::new(std::env::current_exe().expect("own path"));
    c.args(args);
    c
}

fn suite() -> Result<()> {
    let saved = Restore::new()?;
    unsafe {
        let name = default_output()?
            .OpenPropertyStore(STGM_READ)?
            .GetValue(&PKEY_Device_FriendlyName)?;
        println!(
            "output: {name} | muted={} volume={:.2} hardware-support mask={:#x}",
            saved.muted,
            saved.scalar,
            saved.volume.QueryHardwareSupport()?
        );
    }
    println!("other app = {OTHER_HZ} Hz, Aria = {OWN_HZ} Hz, both played at {TONE_DBFS} dBFS\n");
    println!(
        "{:<44}{:>9}{:>9}{:>9}{:>6}  all-zero",
        "case", "other dB", "own dB", "frames", "gaps"
    );
    // (name, what to exclude, other app plays, session mute, endpoint mute, volume 0)
    let cases = [
        (
            "1 no other app, exclude self",
            "self",
            false,
            false,
            false,
            false,
        ),
        ("2 exclude self", "self", true, false, false, false),
        (
            "3 control: exclude the other app",
            "other",
            true,
            false,
            false,
            false,
        ),
        (
            "4 exclude self, output muted",
            "self",
            true,
            false,
            true,
            false,
        ),
        (
            "5 exclude self, output volume 0",
            "self",
            true,
            false,
            false,
            true,
        ),
        (
            "6 exclude self, other app muted in mixer",
            "self",
            true,
            true,
            false,
            false,
        ),
        ("7 ordinary loopback", "endpoint", true, false, false, false),
        (
            "8 ordinary loopback, output muted",
            "endpoint",
            true,
            false,
            true,
            false,
        ),
    ];
    for (name, exclude, play, mute_app, mute_out, vol0) in cases {
        let tone = play
            .then(|| me(&["tone", if mute_app { "muted" } else { "on" }, "4"]).spawn())
            .transpose()
            .expect("start tone")
            .map(Killed);
        unsafe {
            if mute_out {
                saved.volume.SetMute(true, std::ptr::null())?;
            }
            if vol0 {
                saved
                    .volume
                    .SetMasterVolumeLevelScalar(0.0, std::ptr::null())?;
            }
        }
        thread::sleep(Duration::from_millis(400));
        let mode = match (&tone, exclude) {
            (Some(t), "other") => t.0.id().to_string(),
            _ => exclude.to_string(),
        };
        let out = me(&["capture", &mode]).stderr(Stdio::inherit()).output();
        // Let the tone finish by itself so it can clear its per-app mute.
        if let Some(mut t) = tone {
            let _ = t.0.wait();
        }
        saved.restore()?;
        let out = out.expect("run capture");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let f: Vec<&str> = text.split_whitespace().collect();
        if !out.status.success() || f.len() != 5 {
            println!("{name:<44}FAILED ({})", out.status);
            continue;
        }
        let word = |s: &str| match s.parse::<f64>().unwrap() {
            v if v > PRESENT_DBFS => "present",
            v if v < ABSENT_DBFS => "absent",
            _ => "UNCLEAR",
        };
        println!(
            "{name:<44}{:>9}{:>9}{:>9}{:>6}  {:<6} other {}, own {}",
            f[0],
            f[1],
            f[2],
            f[3],
            f[4],
            word(f[0]),
            word(f[1])
        );
        let _ = std::io::stdout().flush();
    }
    println!(
        "\nrestored: muted={} volume={:.2}",
        unsafe { saved.volume.GetMute()?.as_bool() },
        unsafe { saved.volume.GetMasterVolumeLevelScalar()? }
    );
    Ok(())
}

pub fn run(args: &[&str]) -> Result<()> {
    init_com()?;
    match args {
        ["tone", kind, secs] => {
            let signal = match *kind {
                "bursts" => Sound::Bursts,
                "noise" => Sound::Noise,
                "other" => Sound::Sine(OWN_HZ),
                _ => Sound::Sine(OTHER_HZ),
            };
            play_tone(signal, secs.parse().expect("bad seconds"), *kind == "muted")
        }
        ["idle", secs] => {
            thread::sleep(Duration::from_secs_f64(secs.parse().expect("bad seconds")));
            Ok(())
        }
        ["capture", mode] => capture_role(mode),
        ["suite"] => suite(),
        _ => {
            eprintln!("{}", crate::USAGE);
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_measures_only_the_requested_tone() {
        let x: Vec<f32> = (0..RATE)
            .map(|i| {
                (0.01 * (std::f64::consts::TAU * OTHER_HZ * i as f64 / RATE as f64).sin()) as f32
            })
            .collect();
        assert!((level(&x, OTHER_HZ) + 40.0).abs() < 0.1);
        assert!(level(&x, OWN_HZ) < ABSENT_DBFS);
    }
}
