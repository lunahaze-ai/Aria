//! Capturing what a Windows computer plays, with or without Aria's own sound.
//!
//! Only sending: ordinary loopback, which has no gaps when other apps start or stop.
//! Also listening: exclude mode, so Aria never captures the remote sound it plays.
//!
//! A new capture overlaps the old one and is joined where the sound itself matches. Windows'
//! timestamps are only a fallback: between the two modes they disagree by a varying 14-18 ms.
//! Matching picks the join only. Keeping Aria's own sound out relies on exclude mode alone.

use std::error::Error;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{Interface, Ref, Result, implement};

use crate::player::Output;

const RATE: u32 = 48_000;
/// A new capture's first stretch is ignored: exclude mode starts with 31 ms of silence, and
/// ordinary loopback could still contain the tail of Aria's own playback.
const WARM_UP: i64 = 100 * MS;
/// Frames compared when lining up the two captures (20 ms).
const MATCH: usize = 960;
/// How much already-delivered sound is kept for lining up (200 ms, interleaved stereo).
const HISTORY: usize = 9600 * 2;
/// Give up matching and use timestamps once this much new sound is waiting (150 ms).
const GIVE_UP: usize = 7200 * 2;
/// Pause before looking for an output again.
const RETRY: Duration = Duration::from_millis(300);
const MS: i64 = 10_000; // Windows audio timestamps count 100 ns units

#[derive(Default)]
pub struct Role {
    /// Set before playing remote sound; clear after playback has stopped.
    pub listening: AtomicBool,
    /// While capturing, remote sound may be played only if this is true.
    pub may_play: AtomicBool,
    capturing: AtomicBool,
}

/// Plays remote sound only while nothing captures it.
#[derive(Default)]
pub struct Speaker {
    pub output: Output,
}

impl Speaker {
    /// Call often. `wanted`: whether there is, or soon will be, something to hear. Returns the
    /// player's report when it has stopped.
    pub fn update(
        &mut self,
        role: &Role,
        wanted: bool,
    ) -> std::result::Result<Option<String>, Box<dyn Error>> {
        if wanted {
            // First this, then look whether anything captures: `capture` does it the other way
            // round, so at least one of the two notices the other.
            role.listening.store(true, SeqCst);
        }
        let allowed = role.may_play.load(SeqCst) || !role.capturing.load(SeqCst);
        // Stop playing first: only then may capture go back to ordinary loopback.
        let report = self.output.update(wanted && allowed);
        if !wanted {
            role.listening.store(false, SeqCst);
        }
        report
    }
}

/// What `capture` tells its caller.
pub enum Event {
    /// `matched`: joined by the sound itself, not only by time.
    Switched { excluding: bool, matched: bool },
    /// Whether there is an output to capture.
    Output(bool),
}

struct Next {
    tap: Tap,
    excluding: bool,
    ready_at: Option<i64>,
    /// Sound since `ready_at`, with the time of its first sample.
    held: Vec<f32>,
    held_from: i64,
}

/// Finds the last `MATCH` frames of `recent` inside `within`; returns the index just after them.
/// Repeating sound can match in several places, and the latest one is used.
fn find_end(recent: &[f32], within: &[f32]) -> Option<usize> {
    let needle = &recent[recent.len().checked_sub(MATCH * 2)?..];
    let needle_energy = dot(needle, needle);
    if needle_energy < 1e-9 || within.len() < needle.len() {
        return None;
    }
    // Running energy totals, so each position costs only one multiplication pass.
    let mut total = 0.0f64;
    let totals: Vec<f64> = std::iter::once(0.0)
        .chain(within.iter().map(|s| {
            total += (*s as f64).powi(2);
            total
        }))
        .collect();
    let mut best = (0.95, None);
    for i in (0..=within.len() - needle.len()).step_by(2) {
        let end = i + needle.len();
        let energy = totals[end] - totals[i];
        let likeness = dot(&within[i..end], needle) / (needle_energy * energy).sqrt().max(1e-12);
        if likeness > best.0 - 1e-6 {
            best = (likeness.max(best.0), Some(end));
        }
    }
    best.1
}

/// Sum of products, in lanes the compiler can run in parallel.
fn dot(a: &[f32], b: &[f32]) -> f64 {
    let mut lanes = [0f32; 16];
    for (x, y) in a.as_chunks::<16>().0.iter().zip(b.as_chunks::<16>().0) {
        for k in 0..16 {
            lanes[k] += x[k] * y[k];
        }
    }
    lanes.iter().map(|s| *s as f64).sum()
}

/// How to continue from the old capture into the new one without a break.
#[derive(Debug, PartialEq)]
enum Join {
    /// The new capture is behind: ignore this many of its next samples.
    Skip(usize),
    /// The new capture is ahead: its waiting sound from this index has not been delivered yet.
    From(usize),
}

fn find_join(delivered: &[f32], held: &[f32]) -> Option<Join> {
    find_end(held, delivered)
        .map(|i| Join::Skip(delivered.len() - i))
        .or_else(|| find_end(delivered, held).map(Join::From))
}

/// Captures while `running`, sending interleaved stereo to `sink`. Follows the user to another
/// output, and waits for one if there is none.
pub fn capture(
    role: &Role,
    running: impl FnMut() -> bool,
    sink: impl FnMut(&[f32]),
    on_event: impl FnMut(Event),
) -> Result<()> {
    // Sound that is playing already may go on, because it is left out from the first sample.
    if role.listening.load(SeqCst) {
        role.may_play.store(true, SeqCst);
    }
    role.capturing.store(true, SeqCst);
    let excluding = role.listening.load(SeqCst);
    role.may_play.store(excluding, SeqCst);
    let result = capture_by_role(role, excluding, running, sink, on_event);
    role.capturing.store(false, SeqCst);
    role.may_play.store(false, SeqCst);
    result
}

fn capture_by_role(
    role: &Role,
    mut excluding: bool,
    mut running: impl FnMut() -> bool,
    mut sink: impl FnMut(&[f32]),
    mut on_event: impl FnMut(Event),
) -> Result<()> {
    let _priority = AudioPriority::new()?;
    let mut current: Option<Tap> = None;
    let mut end = 0i64; // time just after the last sample passed to `sink`
    let mut delivered: Vec<f32> = Vec::new(); // the last sound passed to `sink`
    let mut skip = 0; // samples of `current` to ignore, already delivered by the old capture
    let mut next: Option<Next> = None;
    let mut checked = Instant::now();
    while running() {
        // The user may switch to another output, or unplug this one.
        if checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            if current.as_ref().is_some_and(|t| !t.is_default()) {
                current = None;
            }
        }
        let Some(tap) = &mut current else {
            // In the same mode as before, so what `may_play` promises stays true.
            next = None;
            skip = 0;
            current = Tap::open(excluding).ok();
            on_event(Event::Output(current.is_some()));
            if current.is_none() {
                thread::sleep(RETRY);
            }
            continue;
        };
        tap.wait();
        let read = tap.drain(|at, samples| {
            let ignored = skip.min(samples.len());
            skip -= ignored;
            sink(&samples[ignored..]);
            end = at + duration(samples);
            delivered.extend(&samples[ignored..]);
            // Moving what is kept takes time, so not on every read.
            if delivered.len() > 8 * HISTORY {
                delivered.drain(..delivered.len() - HISTORY);
            }
        });
        if read.is_err() {
            current = None; // the output has gone; find the new one
            continue;
        }

        let wanted = role.listening.load(SeqCst);
        if !wanted {
            role.may_play.store(false, SeqCst);
        }
        if wanted == excluding {
            next = None;
            continue;
        }
        if next.is_none() {
            let Ok(tap) = Tap::open(wanted) else {
                current = None; // most likely the output has just gone
                thread::sleep(RETRY);
                continue;
            };
            next = Some(Next {
                tap,
                excluding: wanted,
                ready_at: None,
                held: Vec::new(),
                held_from: 0,
            });
        }
        let Some(n) = next.as_mut() else { continue };
        let read = n.tap.drain(|at, samples| {
            let ready = *n.ready_at.get_or_insert(at + WARM_UP);
            if at >= ready {
                if n.held.is_empty() {
                    n.held_from = at;
                }
                n.held.extend(samples);
            }
        });
        if read.is_err() {
            next = None;
            continue;
        }
        if n.held.len() < MATCH * 2 {
            continue;
        }
        let recent = &delivered[delivered.len().saturating_sub(HISTORY)..];
        let found = find_join(recent, &n.held);
        if found.is_none() && n.held.len() < GIVE_UP {
            continue;
        }
        let matched = found.is_some();
        // Silence cannot be matched, and ordinary loopback delivers nothing at all while the
        // PC is silent. There is nothing audible to break then, so timestamps are good enough.
        let new_end = n.held_from + duration(&n.held);
        let apart = ((new_end - end).abs() as f64 * 0.0048).round() as usize * 2;
        let join = found.unwrap_or(if new_end > end {
            Join::From(n.held.len().saturating_sub(apart))
        } else {
            Join::Skip(apart)
        });
        skip = 0;
        match join {
            Join::Skip(samples) => skip = samples,
            Join::From(i) => {
                sink(&n.held[i..]);
                delivered.extend(&n.held[i..]);
            }
        }
        end = new_end;
        if let Some(n) = next.take() {
            current = Some(n.tap);
            excluding = n.excluding;
            role.may_play.store(excluding, SeqCst);
            on_event(Event::Switched { excluding, matched });
        }
    }
    Ok(())
}

/// Length of interleaved 48 kHz stereo in 100 ns units.
fn duration(samples: &[f32]) -> i64 {
    (samples.len() as f64 / 2.0 / 0.0048).round() as i64
}

pub fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: 2,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

pub fn default_output() -> Result<IMMDevice> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

/// Windows' own scheduling class for audio threads, held until dropped.
pub struct AudioPriority(HANDLE);
impl AudioPriority {
    pub fn new() -> Result<Self> {
        let class = windows_core::w!("Pro Audio");
        Ok(Self(unsafe {
            AvSetMmThreadCharacteristicsW(class, &mut 0)?
        }))
    }
}
impl Drop for AudioPriority {
    fn drop(&mut self) {
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

pub struct Signal(HANDLE);
impl Signal {
    pub fn new() -> Result<Self> {
        Ok(Self(unsafe { CreateEventW(None, false, false, None)? }))
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }

    pub fn wait(&self) {
        unsafe { WaitForSingleObject(self.0, 100) };
    }
}
impl Drop for Signal {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// Capture everything except (or only) the process tree of `pid`.
pub fn activate(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // ManuallyDrop: PropVariantClear must not free the stack-allocated blob.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&params) as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(tx).into();
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )?;
        rx.recv_timeout(Duration::from_secs(5))
            .expect("audio activation timed out");
        let mut hr = windows_core::HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut hr, &mut unknown)?;
        hr.ok()?;
        unknown.expect("activation returned nothing").cast()
    }
}

/// Everything played on the default output, including Aria.
pub fn endpoint_loopback() -> Result<IAudioClient> {
    unsafe { default_output()?.Activate(CLSCTX_ALL, None) }
}

/// A running capture.
pub struct Recorder {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    event: Signal,
    silence: Vec<f32>,
    pub gaps: u32,
}

impl Recorder {
    pub fn start(client: IAudioClient) -> Result<Self> {
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
        unsafe {
            // Room for 200 ms, so a short delay on our side loses nothing. Adds no latency.
            let room = 2_000_000;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, room, 0, &format(), None)?;
            let event = Signal::new()?;
            client.SetEventHandle(event.0)?;
            let cap = client.GetService()?;
            client.Start()?;
            let silence = vec![0.0; RATE as usize * 2];
            Ok(Self {
                client,
                cap,
                event,
                silence,
                gaps: 0,
            })
        }
    }

    pub fn wait(&self) {
        self.event.wait();
    }

    /// Hands over everything waiting: capture time in 100 ns units, then interleaved stereo.
    pub fn drain(&mut self, mut sink: impl FnMut(i64, &[f32])) -> Result<()> {
        unsafe {
            while self.cap.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                let mut time = 0u64;
                self.cap
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut time))?;
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    self.gaps += 1;
                }
                let samples = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    sink(time as i64, &self.silence[..samples]);
                } else {
                    sink(
                        time as i64,
                        std::slice::from_raw_parts(data.cast::<f32>(), samples),
                    );
                }
                self.cap.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Captures what the default output plays, also while nothing plays.
///
/// Ordinary loopback delivers nothing then, which the listener would take for network trouble. So
/// this plays silence of its own, which keeps the output running.
pub struct Tap {
    device: String,
    recorder: Recorder,
    quiet: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
}

impl Tap {
    /// `excluding`: leave out everything that Aria itself plays.
    pub fn open(excluding: bool) -> Result<Self> {
        unsafe {
            let output = default_output()?;
            let source = if excluding {
                activate(
                    std::process::id(),
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                )?
            } else {
                output.Activate(CLSCTX_ALL, None)?
            };
            let quiet: IAudioClient = output.Activate(CLSCTX_ALL, None)?;
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
            let room = 5_000_000; // 0.5 s
            quiet.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, room, 0, &format(), None)?;
            let this = Self {
                device: id(&output)?,
                recorder: Recorder::start(source)?,
                render: quiet.GetService()?,
                size: quiet.GetBufferSize()?,
                quiet,
            };
            this.refill()?;
            this.quiet.Start()?;
            Ok(this)
        }
    }

    fn refill(&self) -> Result<()> {
        unsafe {
            let free = self.size - self.quiet.GetCurrentPadding()?;
            if free > self.size / 2 {
                self.render.GetBuffer(free)?;
                let silent = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;
                self.render.ReleaseBuffer(free, silent)?;
            }
        }
        Ok(())
    }

    pub fn wait(&self) {
        self.recorder.wait();
    }

    /// Like `Recorder::drain`. Fails once the output is gone.
    pub fn drain(&mut self, sink: impl FnMut(i64, &[f32])) -> Result<()> {
        self.refill()?;
        self.recorder.drain(sink)
    }

    /// Whether this is still the output that Windows plays to.
    pub fn is_default(&self) -> bool {
        default_output()
            .and_then(|d| id(&d))
            .is_ok_and(|now| now == self.device)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        let _ = unsafe { self.quiet.Stop() };
    }
}

/// Whether an output is there and usable, by Windows' own id for it.
pub fn is_active(id: &str) -> bool {
    let id = windows_core::HSTRING::from(id);
    let state = || unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDevice(&id)?.GetState()
    };
    state().is_ok_and(|s| s == DEVICE_STATE_ACTIVE)
}

fn id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let text = device.GetId()?;
        let id = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        Ok(id)
    }
}

pub fn init_com() -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise in which every stretch is different.
    fn noise(n: u64) -> f32 {
        let z = (n + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let z = (z ^ (z >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        ((z >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.02
    }

    #[test]
    fn join_handles_a_capture_that_is_behind_or_ahead() {
        let x: Vec<f32> = (0..40_000).map(noise).collect();
        // New capture is 2000 samples behind, then 2000 ahead.
        assert_eq!(
            find_join(&x[10_000..30_000], &x[20_000..28_000]),
            Some(Join::Skip(2000))
        );
        assert_eq!(
            find_join(&x[10_000..30_000], &x[20_000..32_000]),
            Some(Join::From(10_000))
        );
        // Silence and unrelated sound must not match.
        assert_eq!(find_join(&x[..20_000], &[0.0; 4000]), None);
        assert_eq!(find_join(&x[..10_000], &x[20_000..30_000]), None);
    }
}
