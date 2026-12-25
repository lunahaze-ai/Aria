//! The control connection: TCP carrying the Noise XX handshake, then encrypted messages.
//!
//! XX proves to each side which permanent key the other holds. It does not say whose key that
//! is: pairing or the remembered keys must decide that before anything else happens.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use snow::{Builder, HandshakeState, TransportState};
use zeroize::Zeroizing;

use crate::media::Sealer;
use crate::message::{self, Message};
use crate::{Error, PublicKey, random};

const SUITE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Both sides must use the same protocol version, or the handshake fails.
const PROLOGUE: &[u8] = b"aria control 1";
/// More than any handshake or control message needs.
const MAX_FRAME: usize = 256;
/// To complete a handshake, or to send or answer one message.
pub const PATIENCE: Duration = Duration::from_secs(5);

fn builder<'a>() -> Result<Builder<'a>, Error> {
    let suite = SUITE.parse().map_err(|_| Error::BadMessage)?;
    Ok(Builder::new(suite))
}

/// This computer's permanent key pair.
pub struct Identity {
    private: Zeroizing<[u8; 32]>,
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> Result<Self, Error> {
        let pair = builder()?.generate_keypair().map_err(|_| Error::NoRandom)?;
        let private = Zeroizing::new(pair.private);
        Self::from_keys(&private, &pair.public).ok_or(Error::NoRandom)
    }

    /// From stored keys. None if either has the wrong length.
    pub fn from_keys(private: &[u8], public: &[u8]) -> Option<Self> {
        Some(Self {
            private: Zeroizing::new(private.try_into().ok()?),
            public: public.try_into().ok()?,
        })
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    /// For the operating system's credential store only.
    pub fn private(&self) -> &Zeroizing<[u8; 32]> {
        &self.private
    }
}

/// Length-prefixed frames over TCP. Keeps partial frames across timeouts.
struct Frames {
    stream: TcpStream,
    partial: Vec<u8>,
}

impl Frames {
    fn send(&mut self, frame: &[u8]) -> Result<(), Error> {
        let mut out = Vec::with_capacity(frame.len() + 2);
        out.extend((frame.len() as u16).to_be_bytes());
        out.extend(frame);
        self.stream.set_write_timeout(Some(PATIENCE))?;
        Ok(self.stream.write_all(&out)?)
    }

    fn receive(&mut self, deadline: Instant) -> Result<Vec<u8>, Error> {
        loop {
            if let Some((length, rest)) = self.partial.split_first_chunk::<2>() {
                let length = u16::from_be_bytes(*length) as usize;
                if length == 0 || length > MAX_FRAME {
                    return Err(Error::BadMessage);
                }
                if rest.len() >= length {
                    let frame = rest[..length].to_vec();
                    self.partial.drain(..2 + length);
                    return Ok(frame);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            // The system rounds very short timeouts down to none, which would wait for ever.
            if left < Duration::from_millis(1) {
                return Err(Error::TimedOut);
            }
            self.stream.set_read_timeout(Some(left))?;
            let mut chunk = [0; MAX_FRAME];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(Error::Closed),
                Ok(n) => self.partial.extend(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// An encrypted connection to the holder of `peer`.
pub struct Connection {
    frames: Frames,
    noise: TransportState,
    peer: PublicKey,
    /// Unique to this handshake and to both keys.
    pub(crate) fingerprint: [u8; 32],
    failed: bool,
}

impl Connection {
    fn handshake(stream: TcpStream, identity: &Identity, first: bool) -> Result<Self, Error> {
        let deadline = Instant::now() + PATIENCE;
        stream.set_nodelay(true)?;
        let mut frames = Frames {
            stream,
            partial: Vec::new(),
        };
        let bad = |_| Error::BadMessage;
        let builder = builder()?
            .local_private_key(&identity.private[..])
            .and_then(|b| b.prologue(PROLOGUE))
            .map_err(bad)?;
        let mut noise: HandshakeState = match first {
            true => builder.build_initiator(),
            false => builder.build_responder(),
        }
        .map_err(bad)?;
        let mut buffer = [0; MAX_FRAME];
        while !noise.is_handshake_finished() {
            if noise.is_my_turn() {
                let n = noise.write_message(&[], &mut buffer).map_err(bad)?;
                frames.send(&buffer[..n])?;
            } else {
                let frame = frames.receive(deadline)?;
                if noise.read_message(&frame, &mut buffer).map_err(bad)? != 0 {
                    return Err(Error::BadMessage);
                }
            }
        }
        let peer = noise
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or(Error::BadMessage)?;
        let fingerprint = noise
            .get_handshake_hash()
            .try_into()
            .map_err(|_| Error::BadMessage)?;
        // Someone connecting to themselves, or a copied key.
        if peer == identity.public {
            return Err(Error::NotTrusted);
        }
        Ok(Self {
            frames,
            noise: noise.into_transport_mode().map_err(bad)?,
            peer,
            fingerprint,
            failed: false,
        })
    }

    /// Calls a computer that may still be unknown. Only for pairing.
    pub(crate) fn to_unknown(stream: TcpStream, identity: &Identity) -> Result<Self, Error> {
        Self::handshake(stream, identity, true)
    }

    pub(crate) fn from_anyone(stream: TcpStream, identity: &Identity) -> Result<Self, Error> {
        Self::handshake(stream, identity, false)
    }

    /// Calls a paired computer. Fails unless `expected` accepts the key of whoever answers.
    pub fn open(
        stream: TcpStream,
        identity: &Identity,
        expected: impl Fn(&PublicKey) -> bool,
    ) -> Result<Self, Error> {
        let mut c = Self::handshake(stream, identity, true)?;
        if !expected(&c.peer) {
            return Err(Error::NotTrusted);
        }
        c.send(&Message::Connect)?;
        match c.receive(PATIENCE)? {
            Message::Welcome => Ok(c),
            Message::Refused => Err(Error::NotTrusted),
            _ => Err(Error::BadMessage),
        }
    }

    pub fn peer(&self) -> &PublicKey {
        &self.peer
    }

    pub(crate) fn address(&self) -> std::io::Result<std::net::SocketAddr> {
        self.frames.stream.peer_addr()
    }

    pub fn send(&mut self, message: &Message) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Closed);
        }
        let mut frame = [0; message::MAX + 16];
        let sent = self
            .noise
            .write_message(&message.encode(), &mut frame)
            .map_err(|_| Error::BadMessage)
            .and_then(|n| self.frames.send(&frame[..n]));
        self.failed = sent.is_err();
        sent
    }

    /// Waits up to `patience`. After `TimedOut` it may be called again; any other error is final.
    pub fn receive(&mut self, patience: Duration) -> Result<Message, Error> {
        if self.failed {
            return Err(Error::Closed);
        }
        let received = self
            .frames
            .receive(Instant::now() + patience)
            .and_then(|frame| {
                let mut plain = Zeroizing::new([0; MAX_FRAME]);
                let n = self.noise.read_message(&frame, &mut plain[..]);
                n.ok()
                    .and_then(|n| Message::decode(&plain[..n]))
                    .ok_or(Error::BadMessage)
            });
        self.failed = !matches!(received, Ok(_) | Err(Error::TimedOut));
        received
    }

    /// Makes a fresh audio key, offers the stream, and returns the sending half once the other
    /// computer is ready to hear it.
    pub fn start_stream(&mut self) -> Result<Sealer, Error> {
        let key = Zeroizing::new(random()?);
        let id = u32::from_be_bytes(random()?);
        let sealer = Sealer::new(id, &key);
        self.send(&Message::Stream { id, key })?;
        match self.receive(PATIENCE)? {
            Message::Welcome => Ok(sealer),
            Message::Refused => Err(Error::Full),
            _ => Err(Error::BadMessage),
        }
    }
}
