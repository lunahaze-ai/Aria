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
//! `Error::Interrupted`, and the caller of `accept` must switch pairing off. `wait` does.

use std::net::{TcpListener, TcpStream};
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

/// Both computers show `digits`; each person says whether they match.
pub struct Pending {
    connection: Connection,
    digits: String,
    name: String,
    expires: Instant,
}

impl Pending {
    pub fn digits(&self) -> &str {
        &self.digits
    }

    /// What the other computer calls itself. Anyone can claim any name; only the digits count.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Gives this side's answer and waits for the other's. Returns the key to remember, only if
    /// both said yes in time.
    pub fn answer(mut self, matches: bool) -> Result<PublicKey, Error> {
        let in_time = Instant::now() < self.expires;
        self.connection
            .send(&Message::Decision(matches && in_time))?;
        if !matches {
            return Err(Error::Declined);
        }
        if !in_time {
            return Err(Error::TimedOut);
        }
        let left = self.expires.saturating_duration_since(Instant::now());
        match self.connection.receive(left)? {
            Message::Decision(true) => Ok(*self.connection.peer()),
            Message::Decision(false) => Err(Error::Declined),
            _ => Err(Error::BadMessage),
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
    c.send(&Message::Reveal(secret))?;
    let name = swap_names(&mut c, name)?;
    Ok(Pending {
        name,
        digits: digits(&secret, &other, &c.fingerprint),
        connection: c,
        expires: Instant::now() + expiry,
    })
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
        match accept(stream, identity, name, |_| false, Some(EXPIRY)) {
            Ok(Incoming::Pairing(p)) => return Ok(p),
            Err(e @ (Error::Interrupted | Error::NoRandom)) => return Err(e),
            _ => {}
        }
    }
    Err(Error::TimedOut)
}

/// Answers a call. `pairing` holds the expiry time while the user has pairing switched on.
pub fn accept(
    stream: TcpStream,
    identity: &Identity,
    name: &str,
    is_paired: impl Fn(&PublicKey) -> bool,
    pairing: Option<Duration>,
) -> Result<Incoming, Error> {
    let mut c = Connection::from_anyone(stream, identity)?;
    match (c.receive(PATIENCE)?, pairing) {
        (Message::Connect, _) if is_paired(c.peer()) => {
            c.send(&Message::Welcome)?;
            Ok(Incoming::Connected(c))
        }
        (Message::Pair, Some(expiry)) => {
            let Message::Commit(commit) = c.receive(PATIENCE)? else {
                return Err(Error::BadMessage);
            };
            let own: [u8; 32] = random()?;
            // From here on the caller can work out the digits, so it gets no second try.
            finish_pairing(c, name, commit, own, expiry).map_err(|_| Error::Interrupted)
        }
        (Message::Connect | Message::Pair, _) => {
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
            accept(b, &me, "B", |_| false, Some(EXPIRY)).map(|_| ())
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
