//! Aria's network protocol: pairing, the encrypted control connection and encrypted audio.
//!
//! Nothing here trusts what arrives: every length is checked and every failure ends the
//! connection or drops the packet.

pub mod connection;
pub mod link;
pub mod media;
pub mod message;
pub mod pairing;

use std::fmt;

/// A computer's permanent public key. This is what pairing remembers.
pub type PublicKey = [u8; 32];

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    TimedOut,
    Closed,
    /// Malformed, tampered with, or out of order.
    BadMessage,
    /// The other computer is not the one that was paired, or does not accept this one.
    NotTrusted,
    /// Someone said the numbers do not match, or cancelled.
    Declined,
    /// Pairing broke off after it had begun. It must not start again without the user.
    Interrupted,
    /// The listener already hears as many computers as it can, or does not want this one.
    Full,
    /// The system's secure random numbers are unavailable.
    NoRandom,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "network error: {e}"),
            Error::TimedOut => f.write_str("the other computer took too long"),
            Error::Closed => f.write_str("the other computer closed the connection"),
            Error::BadMessage => f.write_str("the connection was damaged or tampered with"),
            Error::NotTrusted => f.write_str("the computers are not paired"),
            Error::Declined => f.write_str("pairing was declined"),
            Error::Interrupted => f.write_str("pairing was interrupted; start it again"),
            Error::Full => f.write_str(
                "the other computer does not want this sound, or already hears four others",
            ),
            Error::NoRandom => f.write_str("secure random numbers are unavailable"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Anything but running out of time.
    pub(crate) fn is_final(&self) -> bool {
        !matches!(self, Error::TimedOut)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind::*;
        match e.kind() {
            TimedOut | WouldBlock => Error::TimedOut,
            UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe => Error::Closed,
            _ => Error::Io(e),
        }
    }
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::NoRandom)?;
    Ok(bytes)
}
