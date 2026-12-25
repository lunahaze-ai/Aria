//! Pairing from the window: both users choose to pair, one of them picks the other computer, and
//! both compare six digits. The one who picked wants to listen, so the other one's yes to the digits
//! also allows being heard, and the window says so.
//!
//! Each time the user starts it, one attempt gets as far as the digits, whether it came in or
//! went out. `Door` sees to that. Everything here ends when the user cancels.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use aria_net::pairing::{EXPIRY, Pending, request};
use aria_net::{Error, PublicKey};
use aria_platform::discover;
use aria_platform::store::Paired;
use serde::Serialize;

use super::{Computer, Engine, Inside, Shared, own_name};

/// How long this computer can be paired after the user has asked for it.
const OPEN: Duration = Duration::from_secs(120);
/// How long a computer stays listed after it was last found.
const LISTED: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    /// The user can pick a computer, or wait to be picked.
    Looking,
    /// Until pairing is started there too.
    Calling,
    Unreachable,
    /// Do both screens show the same digits?
    Compare,
    /// Yes here; the other side has not answered yet.
    Waiting,
    /// Cancelled there.
    Declined,
    Expired,
    Interrupted,
}

/// What the user sees of it. Never log this: it holds the digits.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub stage: Stage,
    /// The other computer, by the name it claims.
    pub name: String,
    pub digits: Option<String>,
    /// With the digits: the other computer asks to hear this one.
    pub asked: bool,
    pub found: Vec<String>,
    /// Found too, but already paired.
    pub known: Vec<String>,
}

/// From the user starting to pair until it has worked or is closed.
pub(super) struct Session {
    /// Tells it apart from earlier ones, whose threads may still be running.
    number: u64,
    until: Instant,
    /// By name, with when each was last found.
    found: BTreeMap<String, (Vec<SocketAddr>, Instant)>,
    known: Vec<String>,
    asked: bool,
    stage: Stage,
    name: String,
    digits: Option<String>,
    /// The user says that the digits match.
    matches: bool,
}

impl Session {
    pub(super) fn view(&self) -> Pairing {
        Pairing {
            stage: self.stage,
            name: self.name.clone(),
            digits: self.digits.clone(),
            asked: self.asked,
            found: self.found.keys().cloned().collect(),
            known: self.known.clone(),
        }
    }

    fn is_open(&self) -> bool {
        matches!(
            self.stage,
            Stage::Looking | Stage::Calling | Stage::Unreachable
        )
    }

    fn fail(&mut self, stage: Stage) {
        self.stage = stage;
        self.digits = None;
    }
}

impl Inside {
    fn session(&mut self, number: u64) -> Option<&mut Session> {
        self.pairing.as_mut().filter(|s| s.number == number)
    }
}

impl Engine {
    /// Lets this computer be paired for two minutes, and looks for others.
    pub fn pair(&self) {
        let mut inside = self.shared.lock();
        if inside.pairing.as_ref().is_some_and(|s| s.digits.is_some()) {
            return; // the digits on screen are still good
        }
        inside.sessions += 1;
        let number = inside.sessions;
        inside.pairing = Some(Session {
            number,
            until: Instant::now() + OPEN,
            found: BTreeMap::new(),
            known: Vec::new(),
            asked: false,
            stage: Stage::Looking,
            name: String::new(),
            digits: None,
            matches: false,
        });
        self.shared.door.open();
        let shared = self.shared.clone();
        thread::spawn(move || look(&shared, number));
    }

    /// Calls a computer from the list.
    pub fn pair_with(&self, name: &str) {
        let mut inside = self.shared.lock();
        let Some(s) = &mut inside.pairing else { return };
        let Some((addresses, _)) = s.found.get(name) else {
            return;
        };
        if s.stage != Stage::Looking {
            return;
        }
        let (number, addresses) = (s.number, addresses.clone());
        (s.stage, s.name) = (Stage::Calling, name.into());
        let shared = self.shared.clone();
        thread::spawn(move || call(&shared, number, &addresses));
    }

    /// The user has compared the digits.
    pub fn digits_match(&self) {
        if let Some(s) = &mut self.shared.lock().pairing
            && s.stage == Stage::Compare
        {
            (s.matches, s.stage) = (true, Stage::Waiting);
        }
    }

    /// Cancels pairing, or closes the message about how it ended.
    pub fn stop_pairing(&self) {
        let mut inside = self.shared.lock();
        self.shared.door.close();
        inside.pairing = None; // the threads notice, and tell the other computer
    }
}

/// Keeps the list up to date and ends pairing when the time is up.
fn look(shared: &Shared, number: u64) {
    // Tests stay within this computer, so they name the others themselves.
    let everywhere = shared.options.ip.is_unspecified();
    loop {
        let found: Vec<_> = if everywhere {
            let patience = Duration::from_millis(1500);
            let all = discover::find(patience, |_| false).unwrap_or_default();
            let others = all.into_iter().filter(|f| !is_this_computer(&f.addresses));
            others.map(|f| (f.name, f.addresses)).collect()
        } else {
            thread::sleep(TICK);
            let places = shared.options.places.iter();
            places.map(|(n, a)| (n.clone(), vec![*a])).collect()
        };
        let mut inside = shared.lock();
        let known: Vec<String> = inside
            .computers
            .iter()
            .filter(|c| !c.unknown_there)
            .map(|c| c.paired.name.to_lowercase())
            .collect();
        let Some(s) = inside.session(number).filter(|s| s.is_open()) else {
            return;
        };
        if shared.quitting() || Instant::now() > s.until {
            shared.door.close();
            match s.stage {
                // Nobody was picked, so nothing has failed.
                Stage::Looking => inside.pairing = None,
                _ => s.fail(Stage::Expired),
            }
            return;
        }
        for (name, addresses) in found {
            if !known.contains(&name.to_lowercase()) {
                s.found.insert(name, (addresses, Instant::now()));
            } else if !s.known.contains(&name) {
                s.known.push(name);
            }
        }
        s.found.retain(|_, (_, at)| at.elapsed() < LISTED);
    }
}

/// Other computers may share some addresses with this one, those of virtual networks, but not
/// all of them.
fn is_this_computer(addresses: &[SocketAddr]) -> bool {
    let is_ours = |a: &SocketAddr| UdpSocket::bind((a.ip(), 0)).is_ok();
    addresses.iter().all(is_ours)
}

/// Calls until the other computer can be paired too, or the user or the time stops it.
fn call(shared: &Shared, number: u64, addresses: &[SocketAddr]) {
    loop {
        let dial = |a| TcpStream::connect_timeout(a, Duration::from_secs(2)).ok();
        let stream = addresses.iter().find_map(dial);
        {
            let mut inside = shared.lock();
            let Some(s) = inside.session(number).filter(|s| s.is_open()) else {
                return;
            };
            s.stage = match stream {
                Some(_) => Stage::Calling,
                None => Stage::Unreachable,
            };
        }
        // Not while someone else's call is getting through.
        if let Some(stream) = stream
            && shared.door.take()
        {
            let address = stream.peer_addr().ok();
            match request(stream, &shared.identity, &own_name(), EXPIRY) {
                Ok(pending) => return compare(shared, number, pending, true, address),
                Err(Error::Interrupted) => return interrupted(shared, number),
                Err(_) => {
                    // It ended before the digits could be known, so trying again is harmless.
                    let mut inside = shared.lock();
                    if inside.session(number).is_some_and(|s| s.is_open()) {
                        shared.door.open();
                    }
                }
            }
        }
        // If both users pick each other, uneven pauses let one of the calls through.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let uneven = now.map_or(0, |t| t.subsec_nanos() / 100 % 900);
        thread::sleep(Duration::from_millis(600 + uneven as u64));
    }
}

pub(super) fn interrupted(shared: &Shared, number: u64) {
    if let Some(s) = shared.lock().session(number) {
        s.fail(Stage::Interrupted);
    }
}

/// Someone has called to pair, while the user wanted that.
pub(super) fn called(shared: &Arc<Shared>, pending: Pending) {
    let number = shared.lock().pairing.as_ref().map(|s| s.number);
    if let Some(number) = number {
        let shared = shared.clone();
        thread::spawn(move || compare(&shared, number, pending, false, None));
    }
}

/// The call that was let through has failed.
pub(super) fn call_interrupted(shared: &Shared) {
    let mut inside = shared.lock();
    if let Some(s) = inside.pairing.as_mut().filter(|s| s.is_open()) {
        s.fail(Stage::Interrupted);
    }
}

/// Shows the digits and waits for both users.
fn compare(
    shared: &Shared,
    number: u64,
    mut pending: Pending,
    called: bool,
    address: Option<SocketAddr>,
) {
    let name = match pending.name() {
        "" => "Unnamed computer".to_string(),
        name => name.to_string(),
    };
    {
        let mut inside = shared.lock();
        // Only the first digits count, should a call from before a restart arrive now.
        let Some(s) = inside.session(number).filter(|s| s.is_open()) else {
            let _ = pending.say(false);
            return;
        };
        shared.door.close();
        (s.stage, s.name) = (Stage::Compare, name.clone());
        s.digits = Some(pending.digits().to_string());
        s.asked = !called;
    }
    let mut said = false;
    let result = loop {
        let matches = shared.lock().session(number).map(|s| s.matches);
        let Some(matches) = matches.filter(|_| !shared.quitting()) else {
            let _ = pending.say(false);
            return;
        };
        if matches && !said {
            said = true;
            if let Err(e) = pending.say(true) {
                break Err(e);
            }
        }
        match pending.outcome(TICK) {
            Ok(None) => {}
            Ok(Some(key)) => break Ok(key),
            Err(e) => break Err(e),
        }
    };
    let mut inside = shared.lock();
    match result {
        Ok(key) => {
            remember(shared, &mut inside, number, key, name, called);
            if let Some(c) = inside.computer(&key) {
                c.address = address.or(c.address);
            }
        }
        Err(e) => {
            if let Some(s) = inside.session(number) {
                s.fail(match e {
                    Error::Declined => Stage::Declined,
                    Error::TimedOut => Stage::Expired,
                    _ => Stage::Interrupted,
                });
            }
        }
    }
}

/// Whoever picked the other computer hears it. The user there has just been asked to allow that,
/// together with the digits.
fn remember(
    shared: &Shared,
    inside: &mut Inside,
    number: u64,
    key: PublicKey,
    name: String,
    called: bool,
) {
    let old = inside.computer(&key).map(|c| c.paired.clone());
    let mut paired = Paired {
        name: name.clone(),
        ..old.unwrap_or_else(|| Paired::new(key, name))
    };
    paired.on |= called;
    if !called {
        (paired.allowed, paired.stopped) = (true, false);
        inside.refused.remove(&key);
    }
    if inside.session(number).is_some() {
        inside.pairing = None;
    }
    if let Err(e) = shared.store.remember(paired.clone()) {
        inside.problem = Some(e.to_string());
        return;
    }
    let mut new = Computer::new(paired);
    // The other side may need a moment to remember this computer.
    new.next_try = Instant::now() + Duration::from_secs(1);
    match inside.computer(&key) {
        Some(c) => {
            new.channel = c.channel;
            *c = new;
        }
        None => inside.computers.push(new),
    }
}
