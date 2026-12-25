//! Pairing by comparing six digits.
//!
//! The connection is already encrypted, but perhaps to someone in the middle. The digits depend
//! on the handshake, so the two screens differ if there is such a person. Six digits are few
//! enough to try them all, so, as in Bluetooth's numeric comparison:
//!
//! 1. the caller sends a commitment to a secret random number,
//! 2. the other side sends its own random number,
//! 3. the caller reveals the number it committed to.
//!
//! Everyone is bound to a choice before learning the other half, which leaves an attacker one
//! blind guess in a million, visible to the user as differing digits.
//!
//! One guess per time the user starts pairing, that is. An attacker who could start over by
//! themselves would soon hit equal digits, so once the random numbers are out, any failure is
//! `Error::Interrupted`, and pairing must stay off until the user starts it again. `Door` and
//! `wait` see to that for calls that come in. Whoever uses `request` must do so for its own.

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::connection::{Connection, Identity, PATIENCE};
use crate::message::{Message, clean_name};
use crate::{Error, PublicKey, random};

/// How long the digits stay valid.
pub const EXPIRY: Duration = Duration::from_secs(60);

fn mac(key: &[u8], label: &[u8], fingerprint: &[u8; 32]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(label);
    mac.update(fingerprint);
    mac
}

fn commitment(secret: &[u8; 32], fingerprint: &[u8; 32]) -> Hmac<Sha256> {
    mac(secret, b"aria pairing commitment 1", fingerprint)
}

fn digits(caller: &[u8; 32], other: &[u8; 32], fingerprint: &[u8; 32]) -> String {
    let key = [*caller, *other].concat();
    let out = mac(&key, b"aria pairing digits 1", fingerprint)
        .finalize()
        .into_bytes();
    let mut first = [0; 8];
    first.copy_from_slice(&out[..8]);
    format!("{:06}", u64::from_be_bytes(first) % 1_000_000)
}

/// Lets a single pairing attempt through each time it is opened, whoever starts it.
#[derive(Clone, Default)]
pub struct Door {
    open: Arc<AtomicBool>,
    /// What to call this computer.
    name: Arc<str>,
}

impl Door {
    /// Closed at first.
    pub fn new(name: &str) -> Self {
        Self {
            open: Arc::default(),
            name: name.into(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Only when the user starts pairing, or after an attempt that ended before the random
    /// numbers were exchanged.
    pub fn open(&self) {
        self.open.store(true, SeqCst);
    }

    pub fn close(&self) {
        self.open.store(false, SeqCst);
    }

    /// Whether this attempt may go on. If so, no other one may.
    pub fn take(&self) -> bool {
        self.open.swap(false, SeqCst)
    }
}

/// Both computers show `digits`; each person says whether they match.
pub struct Pending {
    connection: Connection,
    digits: String,
    name: String,
    expires: Instant,
    ours: bool,
    theirs: bool,
}

impl Pending {
    pub fn digits(&self) -> &str {
        &self.digits
    }

    /// What the other computer calls itself. Anyone can claim any name; only the digits count.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Gives this side's answer. `outcome` then tells what comes of it.
    pub fn say(&mut self, matches: bool) -> Result<(), Error> {
        let in_time = Instant::now() < self.expires;
        self.connection
            .send(&Message::Decision(matches && in_time))?;
        self.ours = matches && in_time;
        match (matches, in_time) {
            (false, _) => Err(Error::Declined),
            (true, false) => Err(Error::TimedOut),
            (true, true) => Ok(()),
        }
    }

    /// Waits up to `patience`. Returns the key to remember, only once both have said yes in
    /// time, and an error as soon as the other side says no or leaves.
    pub fn outcome(&mut self, patience: Duration) -> Result<Option<PublicKey>, Error> {
        if !(self.ours && self.theirs) {
            let left = self.expires.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::TimedOut);
            }
            match self.connection.receive(patience.min(left)) {
                Ok(Message::Decision(true)) => self.theirs = true,
                Ok(Message::Decision(false)) => return Err(Error::Declined),
                Ok(_) => return Err(Error::BadMessage),
                Err(Error::TimedOut) => {}
                Err(e) => return Err(e),
            }
        }
        Ok((self.ours && self.theirs).then(|| *self.connection.peer()))
    }

    /// Both of the above: answers, then waits for the other side.
    pub fn answer(mut self, matches: bool) -> Result<PublicKey, Error> {
        self.say(matches)?;
        loop {
            if let Some(key) = self.outcome(EXPIRY)? {
                return Ok(key);
            }
        }
    }
}

/// Starts pairing with whoever answers on `stream`.
pub fn request(
    stream: TcpStream,
    identity: &Identity,
    name: &str,
    expiry: Duration,
) -> Result<Pending, Error> {
    let mut c = Connection::to_unknown(stream, identity)?;
    c.send(&Message::Pair)?;
    let secret: [u8; 32] = random()?;
    let commit = commitment(&secret, &c.fingerprint).finalize().into_bytes();
    c.send(&Message::Commit(commit.into()))?;
    let other = match c.receive(PATIENCE)? {
        Message::Nonce(n) => n,
        Message::Refused => return Err(Error::NotTrusted),
        _ => return Err(Error::BadMessage),
    };
    // From here on the other side can work out the digits, so it gets no second try.
    let revealed = c.send(&Message::Reveal(secret));
    let name = revealed
        .and_then(|()| swap_names(&mut c, name))
        .map_err(|_| Error::Interrupted)?;
    Ok(Pending {
        name,
        digits: digits(&secret, &other, &c.fingerprint),
        connection: c,
        expires: Instant::now() + expiry,
        ours: false,
        theirs: false,
    })
}

/// What an attacker would do: ask to pair, perhaps go on until it could know the digits, then
/// hang up. Returns whether it got that far. Only for tests.
#[doc(hidden)]
pub fn peek(stream: TcpStream, identity: &Identity, commit: bool) -> Result<bool, Error> {
    let mut c = Connection::to_unknown(stream, identity)?;
    c.send(&Message::Pair)?;
    if commit {
        c.send(&Message::Commit([1; 32]))?;
        return Ok(matches!(c.receive(PATIENCE)?, Message::Nonce(_)));
    }
    Ok(false)
}

fn swap_names(c: &mut Connection, own: &str) -> Result<String, Error> {
    c.send(&Message::Name(clean_name(own)))?;
    match c.receive(PATIENCE)? {
        Message::Name(name) => Ok(name),
        _ => Err(Error::BadMessage),
    }
}

pub enum Incoming {
    /// A paired computer.
    Connected(Connection),
    /// Someone who wants to pair. Show the digits and ask.
    Pairing(Pending),
}

fn finish_pairing(
    mut c: Connection,
    name: &str,
    commit: [u8; 32],
    own: [u8; 32],
    expiry: Duration,
) -> Result<Incoming, Error> {
    c.send(&Message::Nonce(own))?;
    let Message::Reveal(secret) = c.receive(PATIENCE)? else {
        return Err(Error::BadMessage);
    };
    commitment(&secret, &c.fingerprint)
        .verify_slice(&commit)
        .map_err(|_| Error::BadMessage)?;
    let name = swap_names(&mut c, name)?;
    Ok(Incoming::Pairing(Pending {
        digits: digits(&secret, &own, &c.fingerprint),
        name,
        connection: c,
        expires: Instant::now() + expiry,
        ours: false,
        theirs: false,
    }))
}

/// Waits up to `patience` for one computer that wants to pair. Junk and strangers who give up
/// early are ignored, but the first real attempt is the only one.
pub fn wait(
    listener: &TcpListener,
    identity: &Identity,
    name: &str,
    patience: Duration,
) -> Result<Pending, Error> {
    let deadline = Instant::now() + patience;
    listener.set_nonblocking(true)?;
    while Instant::now() < deadline {
        let Ok((stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        stream.set_nonblocking(false)?;
        match accept(stream, identity, name, |_| false, || Some(EXPIRY)) {
            Ok(Incoming::Pairing(p)) => return Ok(p),
            Err(e @ (Error::Interrupted | Error::NoRandom)) => return Err(e),
            _ => {}
        }
    }
    Err(Error::TimedOut)
}

/// Answers a call. `pairing` is asked once, for a call that wants to pair and is about to learn
/// the digits. It returns how long they stay valid, or None if pairing is off.
pub fn accept(
    stream: TcpStream,
    identity: &Identity,
    name: &str,
    is_paired: impl Fn(&PublicKey) -> bool,
    pairing: impl FnOnce() -> Option<Duration>,
) -> Result<Incoming, Error> {
    let mut c = Connection::from_anyone(stream, identity)?;
    match c.receive(PATIENCE)? {
        Message::Connect if is_paired(c.peer()) => {
            c.send(&Message::Welcome)?;
            Ok(Incoming::Connected(c))
        }
        Message::Pair => {
            let Message::Commit(commit) = c.receive(PATIENCE)? else {
                return Err(Error::BadMessage);
            };
            let Some(expiry) = pairing() else {
                let _ = c.send(&Message::Refused);
                return Err(Error::NotTrusted);
            };
            let own: [u8; 32] = random()?;
            // From here on the caller can work out the digits, so it gets no second try.
            finish_pairing(c, name, commit, own, expiry).map_err(|_| Error::Interrupted)
        }
        Message::Connect => {
            let _ = c.send(&Message::Refused);
            Err(Error::NotTrusted)
        }
        _ => Err(Error::BadMessage),
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn wire() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    /// Someone in the middle passes the pairing messages on unchanged, hoping both screens will
    /// then show the same digits. The commitment must not fit the second connection.
    #[test]
    fn relayed_pairing_messages_are_rejected() {
        let ((a, m1), (m2, b)) = (wire(), wire());
        let caller = thread::spawn(move || request(a, &Identity::generate().unwrap(), "A", EXPIRY));
        let other = thread::spawn(move || {
            let me = Identity::generate().unwrap();
            accept(b, &me, "B", |_| false, || Some(EXPIRY)).map(|_| ())
        });
        let mallory = Identity::generate().unwrap();
        let mut to_caller = Connection::from_anyone(m1, &mallory).unwrap();
        let mut to_other = Connection::to_unknown(m2, &mallory).unwrap();
        for from_caller in [true, true, false, true] {
            let (from, to) = match from_caller {
                true => (&mut to_caller, &mut to_other),
                false => (&mut to_other, &mut to_caller),
            };
            to.send(&from.receive(PATIENCE).unwrap()).unwrap();
        }
        assert!(matches!(other.join().unwrap(), Err(Error::Interrupted)));
        drop((to_caller, to_other));
        assert!(caller.join().unwrap().is_err());
    }

    /// An attacker who works out the digits, dislikes them and hangs up must not get another go.
    #[test]
    fn hanging_up_to_try_other_digits_ends_pairing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let waiting = thread::spawn(move || {
            wait(&listener, &Identity::generate().unwrap(), "B", EXPIRY).map(|_| ())
        });
        let mallory = Identity::generate().unwrap();
        // Before the numbers are exchanged nothing is learned, so this only costs a retry.
        drop(TcpStream::connect(address).unwrap());
        let call = TcpStream::connect(address).unwrap();
        let mut c = Connection::to_unknown(call, &mallory).unwrap();
        c.send(&Message::Pair).unwrap();
        let commit = commitment(&[1; 32], &c.fingerprint).finalize().into_bytes();
        c.send(&Message::Commit(commit.into())).unwrap();
        assert!(matches!(c.receive(PATIENCE), Ok(Message::Nonce(_))));
        drop(c);
        assert!(matches!(waiting.join().unwrap(), Err(Error::Interrupted)));
    }

    /// The caller must not try again by itself either, once the other side could know the digits.
    #[test]
    fn hanging_up_after_the_reveal_interrupts_the_caller() {
        for reveal in [false, true] {
            let (a, b) = wire();
            let mallory = thread::spawn(move || {
                let mut c = Connection::from_anyone(b, &Identity::generate().unwrap()).unwrap();
                c.receive(PATIENCE).unwrap(); // Pair
                c.receive(PATIENCE).unwrap(); // Commit
                if reveal {
                    c.send(&Message::Nonce([2; 32])).unwrap();
                    assert!(matches!(c.receive(PATIENCE), Ok(Message::Reveal(_))));
                }
            });
            let e = request(a, &Identity::generate().unwrap(), "A", EXPIRY).err();
            assert_eq!(matches!(e, Some(Error::Interrupted)), reveal, "{e:?}");
            mallory.join().unwrap();
        }
    }

    #[test]
    fn digits_depend_on_everything_and_are_spread_evenly() {
        let base = digits(&[1; 32], &[2; 32], &[3; 32]);
        assert_eq!(base.len(), 6);
        assert_ne!(base, digits(&[9; 32], &[2; 32], &[3; 32]));
        assert_ne!(base, digits(&[1; 32], &[9; 32], &[3; 32]));
        assert_ne!(base, digits(&[1; 32], &[2; 32], &[9; 32]));
        let mut counts = [0; 10];
        for i in 0..20_000u32 {
            let mut n = [0; 32];
            n[..4].copy_from_slice(&i.to_be_bytes());
            let d = digits(&n, &[2; 32], &[3; 32]);
            assert_eq!(d.len(), 6);
            counts[(d.as_bytes()[0] - b'0') as usize] += 1;
        }
        assert!(
            counts.iter().all(|c| (1_800..2_200).contains(c)),
            "{counts:?}"
        );
    }
}
