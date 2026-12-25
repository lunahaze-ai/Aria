//! Messages on the control connection. They travel only inside its encryption.

use zeroize::Zeroizing;

pub enum Message {
    /// First message from the computer that connected: what it wants.
    Pair,
    Connect,
    /// Answers to `Connect`.
    Welcome,
    Refused,
    /// Pairing, in this order. See `pairing`.
    Commit([u8; 32]),
    Nonce([u8; 32]),
    Reveal([u8; 32]),
    Decision(bool),
    /// Audio with this id follows over UDP, encrypted with this key.
    Stream {
        id: u32,
        key: Zeroizing<[u8; 32]>,
    },
    KeepAlive,
    Goodbye,
    /// What to call this computer, sent while pairing.
    Name(String),
    /// "May I hear you?" If so, the other computer calls back on this port.
    Ask {
        port: u16,
    },
    /// Answer to `Ask`: someone there has to allow it first.
    Waiting,
}

/// The longest message.
pub const MAX: usize = 1 + 64;
const NAME: usize = 32;

/// Reduces a computer's name to what is safe to show: no control characters, nothing that
/// reorders or hides text, at most 32 characters and 64 bytes.
pub fn clean_name(name: &str) -> String {
    let mut out = String::new();
    let allowed = |c: &char| c.is_alphanumeric() || " -_.'()".contains(*c);
    for c in name.trim().chars().filter(allowed).take(NAME) {
        if out.len() + c.len_utf8() <= 2 * NAME {
            out.push(c);
        }
    }
    out.trim().into()
}

impl Message {
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        // Full size from the start, so growing cannot leave a copy of a key behind.
        let mut out = Zeroizing::new(Vec::with_capacity(MAX));
        let (kind, body): (u8, &[u8]) = match self {
            Message::Pair => (1, &[]),
            Message::Connect => (2, &[]),
            Message::Welcome => (3, &[]),
            Message::Refused => (4, &[]),
            Message::Commit(b) => (5, b),
            Message::Nonce(b) => (6, b),
            Message::Reveal(b) => (7, b),
            Message::Decision(yes) => (8, if *yes { &[1] } else { &[0] }),
            Message::Stream { key, .. } => (9, &key[..]),
            Message::KeepAlive => (10, &[]),
            Message::Goodbye => (11, &[]),
            Message::Name(name) => (12, name.as_bytes()),
            Message::Ask { .. } => (13, &[]),
            Message::Waiting => (14, &[]),
        };
        out.push(kind);
        if let Message::Stream { id, .. } = self {
            out.extend(id.to_be_bytes());
        }
        if let Message::Ask { port } = self {
            out.extend(port.to_be_bytes());
        }
        out.extend(body);
        out
    }

    /// None unless `bytes` is exactly one valid message.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (kind, body) = bytes.split_first()?;
        Some(match (kind, body) {
            (1, []) => Message::Pair,
            (2, []) => Message::Connect,
            (3, []) => Message::Welcome,
            (4, []) => Message::Refused,
            (5, b) => Message::Commit(b.try_into().ok()?),
            (6, b) => Message::Nonce(b.try_into().ok()?),
            (7, b) => Message::Reveal(b.try_into().ok()?),
            (8, [0]) => Message::Decision(false),
            (8, [1]) => Message::Decision(true),
            (9, b) => {
                let (id, key) = b.split_first_chunk::<4>()?;
                Message::Stream {
                    id: u32::from_be_bytes(*id),
                    key: Zeroizing::new(key.try_into().ok()?),
                }
            }
            (10, []) => Message::KeepAlive,
            (11, []) => Message::Goodbye,
            (12, b) => {
                let name = std::str::from_utf8(b).ok()?;
                if clean_name(name) != name {
                    return None;
                }
                Message::Name(name.into())
            }
            (13, b) => Message::Ask {
                port: u16::from_be_bytes(b.try_into().ok()?),
            },
            (14, []) => Message::Waiting,
            _ => return None,
        })
    }
}
