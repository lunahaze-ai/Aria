//! Hears the computers that are switched on here, and lets approved ones hear this computer.
//!
//! The listener asks each computer it wants to hear. An approved listener is then called back,
//! so sound starts only when both sides want it.

mod pairing;

use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aria_net::PublicKey;
use aria_net::connection::Identity;
use aria_net::link::{self, Heard, Reply, STREAMS, Server, Status, Transmitter};
use aria_net::pairing::Door;
use aria_platform::capture::{self, Role, Speaker};
use aria_platform::discover::{self, Announcement, same_name};
use aria_platform::player::{First, Health, Received};
use aria_platform::store::{Paired, Store};
use serde::Serialize;

pub use self::pairing::{Pairing, Stage};
use crate::lock::claim;
use crate::sender::Sender;

const FRAMES: u64 = aria_core::FRAMES as u64;
/// How long to stay ready to play after the last computer has left, since it may come back.
const LINGER: Duration = Duration::from_secs(10);
/// How long a request stays on screen after the other computer last asked.
const ASKING: Duration = Duration::from_secs(20);
/// How long "not now" lasts.
const NOT_NOW: Duration = Duration::from_secs(600);
/// How long sound may stop before a computer counts as playing nothing.
const QUIET: Duration = Duration::from_secs(1);
/// Interruptions shorter than this are not mentioned,
const BRIEF: Duration = Duration::from_secs(5);
/// and after this long the computer is probably off.
const AWAY: Duration = Duration::from_secs(30);
/// An approved call that has not come after this long is probably blocked.
const BLOCKED: Duration = Duration::from_secs(10);
/// How long one side insists if both were switched on to hear each other, see `insists`.
const INSIST: Duration = Duration::from_secs(10);
/// Sound fades out for 80 ms before a computer is told to stop.
const FADE: Duration = Duration::from_millis(150);

pub struct Options {
    /// Whose keys to use; empty for the user's own.
    pub profile: String,
    pub ip: IpAddr,
    pub port: u16,
    /// Fixed addresses by name, for tests within one computer.
    pub places: HashMap<String, SocketAddr>,
}

/// What the user sees about one computer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Off,
    Playing,
    /// Connected, but it plays nothing.
    Silent,
    /// On its way, or interrupted so briefly that it is not worth mentioning.
    Connecting,
    Reconnecting,
    /// Cannot be reached.
    Away,
    /// Someone there has to allow it.
    NeedsYes,
    Refused,
    /// It no longer knows this computer.
    Unpaired,
    /// It agreed, but cannot connect to this computer.
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub name: String,
    pub on: bool,
    pub volume: u8,
    pub state: State,
    pub delay_ms: f32,
    pub buffer_ms: f32,
    /// 2 good, 1 fair, 0 poor.
    pub quality: u8,
    /// It may hear this computer.
    pub allowed: bool,
    /// The user has stopped it, until they allow it again.
    pub stopped: bool,
    /// It was told no, and still asks.
    pub wants: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Who {
    pub id: String,
    pub name: String,
}

/// Never log this: while pairing, it holds the digits.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    /// Where remote sound plays now.
    pub output: Option<String>,
    /// That output has gone, and nothing plays until the user decides.
    pub paused: bool,
    pub computers: Vec<Row>,
    pub heard_by: Option<Who>,
    pub asking: Vec<Who>,
    pub pairing: Option<Pairing>,
    pub problem: Option<String>,
}

struct Computer {
    paired: Paired,
    channel: Option<usize>,
    /// Since when it is switched on or off.
    switched: Instant,
    /// When it was last connected since it was switched on, and last made a sound.
    seen: Option<Instant>,
    loud: Option<Instant>,
    reply: Option<Reply>,
    replied: Instant,
    unknown_there: bool,
    asking: bool,
    next_try: Instant,
    failures: u32,
    address: Option<SocketAddr>,
    health: Health,
    /// Faults a minute ago, and when that was.
    before: (Instant, u64),
    recent: u64,
}

impl Computer {
    fn new(paired: Paired) -> Self {
        let now = Instant::now();
        Self {
            paired,
            channel: None,
            switched: now,
            seen: None,
            loud: None,
            reply: None,
            replied: now,
            unknown_there: false,
            asking: false,
            next_try: now,
            failures: 0,
            address: None,
            health: Health::default(),
            before: (now, 0),
            recent: 0,
        }
    }

    /// Starts afresh, but keeps the connection until it has faded out.
    fn switch(&mut self, on: bool) {
        let mut paired = self.paired.clone();
        paired.on = on;
        *self = Self {
            channel: self.channel,
            address: self.address,
            ..Self::new(paired)
        };
    }

    fn state(&self) -> State {
        if !self.paired.on {
            return State::Off;
        }
        if self.channel.is_some() {
            return match self.loud {
                Some(t) if t.elapsed() < QUIET => State::Playing,
                _ => State::Silent,
            };
        }
        if self.unknown_there {
            return State::Unpaired;
        }
        match self.reply {
            Some(Reply::Waiting) => return State::NeedsYes,
            Some(Reply::No) => return State::Refused,
            Some(Reply::Yes) if self.replied.elapsed() > BLOCKED => return State::Blocked,
            _ => {}
        }
        let missing = self.seen.unwrap_or(self.switched).elapsed();
        match self.seen {
            _ if missing < BRIEF => State::Connecting,
            Some(_) if missing < AWAY => State::Reconnecting,
            _ => State::Away,
        }
    }

    fn quality(&self) -> u8 {
        match (self.recent, self.health.target_ms) {
            (0, t) if t <= 80.0 => 2,
            (0..=3, t) if t <= 150.0 => 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Target {
    peer: PublicKey,
    address: SocketAddr,
    /// Tells two calls to the same computer apart.
    call: u64,
}

#[derive(Default)]
struct Inside {
    computers: Vec<Computer>,
    output: Option<String>,
    paused: bool,
    play_anyway: bool,
    target: Option<Target>,
    calls: u64,
    sharing: Option<PublicKey>,
    /// Who asks to hear this computer, from where, and when it last did.
    asking: Vec<(PublicKey, SocketAddr, Instant)>,
    /// Who was told "not now", and until when.
    refused: HashMap<PublicKey, Instant>,
    /// When someone who was told no last asked again.
    knocked: HashMap<PublicKey, Instant>,
    pairing: Option<pairing::Session>,
    /// How often pairing was started.
    sessions: u64,
    problem: Option<String>,
}

impl Inside {
    fn computer(&mut self, key: &PublicKey) -> Option<&mut Computer> {
        self.computers.iter_mut().find(|c| c.paired.key == *key)
    }

    fn name(&self, key: &PublicKey) -> String {
        let found = self.computers.iter().find(|c| c.paired.key == *key);
        found.map_or_else(String::new, |c| c.paired.name.clone())
    }

    fn is_refused(&self, key: &PublicKey) -> bool {
        let stopped = |c: &Computer| c.paired.key == *key && c.paired.stopped;
        self.refused.get(key).is_some_and(|t| Instant::now() < *t)
            || self.computers.iter().any(stopped)
    }

    fn wants(&self, key: &PublicKey) -> bool {
        let last = self.knocked.get(key);
        self.is_refused(key) && last.is_some_and(|t| t.elapsed() < ASKING)
    }

    fn may_hear(&self, key: &PublicKey) -> bool {
        let known = self.computers.iter().find(|c| c.paired.key == *key);
        known.is_some_and(|c| c.paired.allowed) && !self.is_refused(key)
    }

    /// The newest listener wins. Between two computers sound goes one way only, so this one
    /// stops hearing that one. Save it afterwards.
    fn share_with(&mut self, peer: PublicKey, address: SocketAddr) {
        if let Some(c) = self.computer(&peer).filter(|c| c.paired.on) {
            c.switch(false);
        }
        self.calls += 1;
        self.target = Some(Target {
            peer,
            address,
            call: self.calls,
        });
    }

    /// If both have been switched on to hear each other, each would give way to the other. So for
    /// a moment the one with the lower key does not, unless it has to wait for a yes anyway.
    fn insists(&self, peer: &PublicKey, own: &PublicKey) -> bool {
        let c = self.computers.iter().find(|c| c.paired.key == *peer);
        c.is_some_and(|c| {
            c.paired.on
                && c.channel.is_none()
                && c.switched.elapsed() < INSIST
                && matches!(c.reply, None | Some(Reply::Yes))
                && own < peer
        })
    }

    fn stop_sharing_with(&mut self, peer: &PublicKey) {
        if self.target.is_some_and(|t| t.peer == *peer) {
            self.target = None;
        }
    }
}

struct Shared {
    inside: Mutex<Inside>,
    /// Someone new may hear this computer.
    call: Condvar,
    quit: AtomicBool,
    role: Role,
    door: Door,
    identity: Arc<Identity>,
    store: Store,
    options: Options,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inside> {
        self.inside.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn quitting(&self) -> bool {
        self.quit.load(SeqCst)
    }

    fn is_paired(&self, key: &PublicKey) -> bool {
        self.lock().computer(key).is_some()
    }

    /// Saves one computer's settings. Failing to save is shown, but changes nothing now.
    fn save(&self, inside: &mut Inside, key: &PublicKey) {
        let Some(c) = inside.computer(key) else {
            return;
        };
        let saved = self.store.change(&c.paired);
        inside.problem = saved.err().map(|e| e.to_string());
    }
}

/// Runs until dropped.
pub struct Engine {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    _claim: File,
}

impl Engine {
    /// Fails if another copy of Aria listens or shares on this computer.
    pub fn start(options: Options) -> Result<Self, Box<dyn Error>> {
        let claim = claim(true)?;
        let store = Store::open(&options.profile)?;
        let identity = Arc::new(store.identity()?);
        let computers = store.paired()?.into_iter().map(Computer::new).collect();
        let shared = Arc::new(Shared {
            inside: Mutex::new(Inside {
                computers,
                ..Inside::default()
            }),
            call: Condvar::new(),
            quit: AtomicBool::new(false),
            role: Role::default(),
            door: Door::new(&own_name()),
            identity: identity.clone(),
            store,
            options,
        });
        let known = shared.clone();
        let (ip, port) = (shared.options.ip, shared.options.port);
        let mut server = Server::with_door(
            ip,
            port,
            identity,
            move |k| known.is_paired(k),
            shared.door.clone(),
        )?;
        let known = shared.clone();
        server.hear_only(move |k| known.lock().computer(k).is_some_and(|c| c.paired.on));

        let run = |work: fn(&Arc<Shared>)| {
            let shared = shared.clone();
            thread::spawn(move || work(&shared))
        };
        let mut threads = vec![run(ask_around), run(share)];
        if ip.is_unspecified() {
            threads.push(run(announce));
        }
        let hearing = shared.clone();
        threads.push(thread::spawn(move || hear(&hearing, server)));
        Ok(Self {
            shared,
            threads,
            _claim: claim,
        })
    }

    pub fn view(&self) -> View {
        let inside = self.shared.lock();
        let who = |key: &PublicKey| Who {
            id: id(key),
            name: inside.name(key),
        };
        let row = |c: &Computer| Row {
            id: id(&c.paired.key),
            name: c.paired.name.clone(),
            on: c.paired.on,
            volume: c.paired.volume,
            state: c.state(),
            delay_ms: c.health.delay_ms,
            buffer_ms: c.health.target_ms,
            quality: c.quality(),
            allowed: c.paired.allowed,
            stopped: c.paired.stopped,
            wants: inside.wants(&c.paired.key),
        };
        View {
            output: inside.output.clone(),
            paused: inside.paused,
            computers: inside.computers.iter().map(row).collect(),
            heard_by: inside.sharing.as_ref().map(who),
            asking: inside.asking.iter().map(|(key, ..)| who(key)).collect(),
            pairing: inside.pairing.as_ref().map(|s| s.view()),
            problem: inside.problem.clone(),
        }
    }

    fn with(&self, id: &str, change: impl FnOnce(&mut Inside, PublicKey)) {
        let mut inside = self.shared.lock();
        let found = inside.computers.iter().map(|c| c.paired.key);
        if let Some(key) = found.into_iter().find(|k| self::id(k) == id) {
            change(&mut inside, key);
        }
        self.shared.call.notify_all();
    }

    /// Starts or stops hearing a computer here.
    pub fn hear(&self, id: &str, on: bool) {
        self.with(id, |inside, key| {
            let Some(c) = inside.computer(&key) else {
                return;
            };
            if c.paired.on != on {
                c.switch(on);
                self.shared.save(inside, &key);
            }
        });
    }

    /// `save` once the user has let go of the slider.
    pub fn set_volume(&self, id: &str, volume: u8, save: bool) {
        self.with(id, |inside, key| {
            if let Some(c) = inside.computer(&key) {
                c.paired.volume = volume.min(100);
            }
            if save {
                self.shared.save(inside, &key);
            }
        });
    }

    /// Lets a computer hear this one from now on.
    pub fn allow(&self, id: &str) {
        self.with(id, |inside, key| {
            if let Some(c) = inside.computer(&key) {
                (c.paired.allowed, c.paired.stopped) = (true, false);
            }
            inside.refused.remove(&key);
            inside.knocked.remove(&key);
            if let Some(i) = inside.asking.iter().position(|(k, ..)| *k == key) {
                let (_, address, _) = inside.asking.remove(i);
                inside.share_with(key, address);
            }
            self.shared.save(inside, &key);
        });
    }

    /// Ends hearing this one at once, and until `allow`, also after a restart.
    pub fn stop(&self, id: &str) {
        self.with(id, |inside, key| {
            if let Some(c) = inside.computer(&key) {
                (c.paired.allowed, c.paired.stopped) = (false, true);
            }
            inside.asking.retain(|(k, ..)| *k != key);
            inside.stop_sharing_with(&key);
            self.shared.save(inside, &key);
        });
    }

    pub fn not_now(&self, id: &str) {
        self.with(id, |inside, key| {
            inside.asking.retain(|(k, ..)| *k != key);
            let until = Instant::now() + NOT_NOW;
            inside.refused.insert(key, until);
        });
    }

    /// Plays on whatever output there is now, after the previous one has gone.
    pub fn play_here(&self) {
        self.shared.lock().play_anyway = true;
    }

    pub fn forget(&self, id: &str) {
        self.with(id, |inside, key| {
            if let Err(e) = self.shared.store.forget(&key) {
                inside.problem = Some(e.to_string());
                return;
            }
            inside.stop_sharing_with(&key);
            inside.asking.retain(|(k, ..)| *k != key);
            inside.computers.retain(|c| c.paired.key != key);
            // Paired again, it starts afresh, and not allowed to hear anything.
            inside.refused.remove(&key);
            inside.knocked.remove(&key);
        });
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.quit.store(true, SeqCst);
        self.shared.call.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// How the window names a computer.
fn id(key: &PublicKey) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn own_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Lets others find this computer. Everything also works without, by address.
fn announce(shared: &Arc<Shared>) {
    let _announcement = Announcement::new(&own_name(), shared.options.port);
    let mut inside = shared.lock();
    while !shared.quitting() {
        let waited = shared.call.wait_timeout(inside, Duration::from_secs(1));
        inside = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Plays the computers that are switched on, and answers those that want to hear this one.
fn hear(shared: &Arc<Shared>, mut server: Server) {
    let mut speaker = Speaker::default();
    let mut channels = [None::<PublicKey>; STREAMS];
    let mut before = [None::<PublicKey>; STREAMS];
    let mut again = [false; STREAMS];
    let mut connected: Option<Instant> = None;
    let mut looked: Option<Instant> = None;
    while !shared.quitting() {
        match server.receive() {
            Heard::Audio {
                channel,
                first,
                at,
                packet,
            } => {
                if packet.audio.iter().any(|s| *s != 0)
                    && let Some(key) = channels[channel]
                    && let Some(c) = shared.lock().computer(&key)
                {
                    c.loud = Some(at);
                }
                if let Some(player) = &mut speaker.output.player {
                    player.push(&Received {
                        channel,
                        first: match (first, again[channel]) {
                            (false, _) => First::No,
                            (true, false) => First::New,
                            (true, true) => First::Again,
                        },
                        block: packet.position / FRAMES,
                        at,
                        audio: &packet.audio.map(|s| s as f32 / 32768.0),
                    });
                }
            }
            Heard::Joined { channel, peer } => {
                again[channel] = before[channel] == Some(peer);
                before[channel] = Some(peer);
                channels[channel] = Some(peer);
                if let Some(c) = shared.lock().computer(&peer) {
                    c.channel = Some(channel);
                    (c.failures, c.reply, c.unknown_there) = (0, None, false);
                }
                looked = None;
            }
            Heard::Left { channel } => {
                if let Some(peer) = channels[channel].take()
                    && let Some(c) = shared.lock().computer(&peer)
                {
                    c.channel = None;
                    c.seen = Some(Instant::now());
                    c.next_try = Instant::now();
                }
            }
            Heard::Asked {
                peer,
                address,
                answer,
            } => {
                let mut inside = shared.lock();
                let reply = if inside.may_hear(&peer) {
                    if inside.insists(&peer, shared.identity.public()) {
                        answer.give(Reply::Yes); // but its own request is about to end this one
                        continue;
                    }
                    let was_on = inside.computer(&peer).is_some_and(|c| c.paired.on);
                    inside.share_with(peer, address);
                    if was_on {
                        shared.save(&mut inside, &peer);
                    }
                    shared.call.notify_all();
                    Reply::Yes
                } else if inside.is_refused(&peer) {
                    inside.knocked.insert(peer, Instant::now());
                    Reply::No
                } else {
                    inside.asking.retain(|(k, ..)| *k != peer);
                    inside.asking.push((peer, address, Instant::now()));
                    Reply::Waiting
                };
                answer.give(reply);
            }
            Heard::Pairing(pending) => pairing::called(shared, pending),
            Heard::PairingInterrupted => pairing::call_interrupted(shared),
            Heard::Nothing => {}
        }
        if looked.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            continue;
        }
        looked = Some(Instant::now());

        if channels.iter().any(Option::is_some) {
            connected = Some(Instant::now());
        }
        if std::mem::take(&mut shared.lock().play_anyway) {
            speaker.output.play_anyway();
        }
        // Without the lock: starting and stopping the output takes a while.
        let wanted = connected.is_some_and(|t| t.elapsed() < LINGER);
        let trouble = speaker.update(&shared.role, wanted).err();
        let mut inside = shared.lock();
        if let Some(e) = trouble {
            inside.problem = Some(e.to_string());
        }
        inside.paused = speaker.output.is_paused();
        let player = speaker.output.player.as_ref();
        inside.output = player.map(|p| p.output_name.clone());
        inside.asking.retain(|(.., at)| at.elapsed() < ASKING);
        for (channel, key) in channels.iter().enumerate() {
            let Some(key) = key else { continue };
            let Some(c) = inside.computer(key) else {
                server.dismiss(channel); // forgotten
                continue;
            };
            if !c.paired.on && c.switched.elapsed() > FADE {
                server.dismiss(channel);
            }
            let Some(player) = player else { continue };
            // The slider's middle should sound about half as loud, hence the square.
            let volume = (c.paired.volume as f32 / 100.0).powi(2);
            player.set_volume(channel, if c.paired.on { volume } else { 0.0 });
            c.health = player.health(channel);
            if c.health.faults < c.before.1 {
                c.before = (Instant::now(), c.health.faults); // a new player
            }
            c.recent = c.health.faults - c.before.1;
            if c.before.0.elapsed() > Duration::from_secs(60) {
                c.before = (Instant::now(), c.health.faults);
            }
        }
    }
    let _ = speaker.update(&shared.role, false);
}

/// Asks every computer that is switched on but not connected.
fn ask_around(shared: &Arc<Shared>) {
    let mut inside = shared.lock();
    while !shared.quitting() {
        let now = Instant::now();
        for c in &mut inside.computers {
            if c.paired.on && c.channel.is_none() && !c.asking && c.next_try <= now {
                c.asking = true;
                let (shared, paired, address) = (shared.clone(), c.paired.clone(), c.address);
                // On its own, so that a computer that is off does not hold up the others.
                thread::spawn(move || ask(&shared, &paired, address));
            }
        }
        let waited = shared.call.wait_timeout(inside, Duration::from_millis(300));
        inside = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn ask(shared: &Shared, paired: &Paired, known: Option<SocketAddr>) {
    let options = &shared.options;
    let place = options.places.get(&paired.name).copied().or(known);
    let mut result = Err(aria_net::Error::TimedOut);
    let mut found_at = None;
    let mut try_at = |address: SocketAddr| {
        let expected = |k: &PublicKey| *k == paired.key;
        result = link::ask(address, &shared.identity, expected, options.port);
        found_at = result.is_ok().then_some(address);
        !matches!(
            result,
            Err(aria_net::Error::Io(_) | aria_net::Error::TimedOut)
        )
    };
    if !place.is_some_and(&mut try_at) && options.ip.is_unspecified() {
        let is_it = |f: &discover::Found| same_name(&f.name, &paired.name);
        let found = discover::find(Duration::from_secs(3), is_it).unwrap_or_default();
        let mut places = found.into_iter().filter(is_it).flat_map(|f| f.addresses);
        places.any(try_at);
    }
    let mut inside = shared.lock();
    let Some(c) = inside.computer(&paired.key) else {
        return;
    };
    c.asking = false;
    c.address = found_at.or(c.address);
    c.unknown_there = matches!(result, Err(aria_net::Error::NotTrusted));
    let reply = result.ok();
    if reply != c.reply {
        (c.reply, c.replied) = (reply, Instant::now());
    }
    c.failures = if reply.is_some() { 0 } else { c.failures + 1 };
    let wait = match reply {
        Some(_) => Duration::from_secs(5),
        None => Duration::from_millis(500 << c.failures.min(5)).min(Duration::from_secs(10)),
    };
    c.next_try = Instant::now() + wait;
}

/// Sends this computer's sound to whoever may hear it, one listener at a time.
fn share(shared: &Arc<Shared>) {
    if let Err(e) = capture::init_com() {
        shared.lock().problem = Some(e.to_string());
        return;
    }
    while !shared.quitting() {
        let inside = shared.lock();
        let Some(target) = inside.target else {
            drop(shared.call.wait_timeout(inside, Duration::from_millis(500)));
            continue;
        };
        drop(inside);
        let known = shared.clone();
        let expected = move |k: &PublicKey| *k == target.peer && known.lock().may_hear(k);
        let link = Transmitter::start(target.address, shared.identity.clone(), expected);
        if let Ok(link) = link {
            shared.lock().sharing = Some(target.peer);
            let result = share_on(shared, link, target);
            let mut inside = shared.lock();
            inside.sharing = None;
            if let Err(e) = result {
                inside.problem = Some(e.to_string());
            }
        }
        let mut inside = shared.lock();
        // It asks again if it still wants to hear this computer.
        if inside.target == Some(target) {
            inside.target = None;
        }
    }
}

/// Returns when the link ends for good, or somebody else is to be served.
fn share_on(shared: &Shared, link: Transmitter, target: Target) -> windows_core::Result<()> {
    let sender = std::cell::RefCell::new(Sender::new(link));
    let running = || {
        let ended = matches!(sender.borrow().link.status(), Some(Status::Ended(_)));
        !ended && !shared.quitting() && shared.lock().target == Some(target)
    };
    let sink = |samples: &[f32]| sender.borrow_mut().push(samples);
    capture::capture(&shared.role, running, sink, |_| {})
}
