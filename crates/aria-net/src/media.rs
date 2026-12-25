//! Encrypted audio packets: 5 ms of 16-bit stereo with ChaCha20-Poly1305.
//!
//! The sequence number is the nonce. That is safe because each key is random, used for one
//! stream in one direction, and never repeats a number. The header is authenticated too.

use chacha20poly1305::aead::inout::InOutBuf;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use zeroize::Zeroizing;

pub const SAMPLES: usize = 480;
const AUDIO: usize = SAMPLES * 2;
const HEADER: usize = 22;
const TAG: usize = 16;
/// 998 bytes, well below the 1,200 that fit everywhere.
pub const LEN: usize = HEADER + AUDIO + TAG;
const VERSION: u8 = 1;
const KIND_AUDIO: u8 = 1;
/// Packets more than this far behind the newest are refused: 5 s.
const WINDOW: u64 = 1024;

fn nonce(seq: u64) -> Nonce {
    let mut n = [0; 12];
    n[4..].copy_from_slice(&seq.to_be_bytes());
    n.into()
}

pub struct Sealer {
    cipher: ChaCha20Poly1305,
    id: u32,
    /// None once every number is used, which takes billions of years.
    next: Option<u64>,
}

impl Sealer {
    pub fn new(id: u32, key: &Zeroizing<[u8; 32]>) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new((&**key).into()),
            id,
            next: Some(0),
        }
    }

    /// `position`: the first frame's place in the sender's time, counting silence.
    pub fn seal(&mut self, position: u64, audio: &[i16; SAMPLES]) -> Option<[u8; LEN]> {
        let seq = self.next?;
        self.next = seq.checked_add(1);
        let mut out = [0; LEN];
        out[0] = VERSION;
        out[1] = KIND_AUDIO;
        out[2..6].copy_from_slice(&self.id.to_be_bytes());
        out[6..14].copy_from_slice(&seq.to_be_bytes());
        out[14..22].copy_from_slice(&position.to_be_bytes());
        let (header, rest) = out.split_at_mut(HEADER);
        let (body, tag) = rest.split_at_mut(AUDIO);
        for (to, s) in body.as_chunks_mut::<2>().0.iter_mut().zip(audio) {
            *to = s.to_be_bytes();
        }
        let made = self
            .cipher
            .encrypt_inout_detached(&nonce(seq), header, InOutBuf::from(body))
            .ok()?;
        tag.copy_from_slice(&made);
        Some(out)
    }
}

pub struct Packet {
    pub seq: u64,
    pub position: u64,
    pub audio: [i16; SAMPLES],
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Not an audio packet of this stream.
    Unknown,
    /// Wrong key, or changed on the way.
    Forged,
    /// Seen before, or too old to tell.
    Replayed,
}

/// The stream a packet claims to belong to, to find its `Opener`. Not yet authenticated.
pub fn stream_id(packet: &[u8]) -> Option<u32> {
    let known = packet.len() == LEN && packet[..2] == [VERSION, KIND_AUDIO];
    known.then(|| u32::from_be_bytes([packet[2], packet[3], packet[4], packet[5]]))
}

pub struct Opener {
    cipher: ChaCha20Poly1305,
    id: u32,
    /// One past the newest number accepted.
    end: u64,
    /// The number last accepted in each slot.
    seen: Box<[Option<u64>; WINDOW as usize]>,
}

impl Opener {
    pub fn new(id: u32, key: &Zeroizing<[u8; 32]>) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new((&**key).into()),
            id,
            end: 0,
            seen: Box::new([None; WINDOW as usize]),
        }
    }

    pub fn open(&mut self, packet: &[u8]) -> Result<Packet, Refused> {
        if stream_id(packet) != Some(self.id) {
            return Err(Refused::Unknown);
        }
        let mut packet: [u8; LEN] = packet.try_into().map_err(|_| Refused::Unknown)?;
        let (header, rest) = packet.split_at_mut(HEADER);
        let (body, tag) = rest.split_at_mut(AUDIO);
        let number = |at: usize| {
            let mut b = [0; 8];
            b.copy_from_slice(&header[at..at + 8]);
            u64::from_be_bytes(b)
        };
        let (seq, position) = (number(6), number(14));
        let slot = (seq % WINDOW) as usize;
        if seq < self.end.saturating_sub(WINDOW) || self.seen[slot] == Some(seq) {
            return Err(Refused::Replayed);
        }
        let mut claimed = Tag::default();
        claimed.copy_from_slice(tag);
        self.cipher
            .decrypt_inout_detached(&nonce(seq), header, InOutBuf::from(&mut *body), &claimed)
            .map_err(|_| Refused::Forged)?;
        // Only a genuine packet may move the window.
        self.seen[slot] = Some(seq);
        self.end = self.end.max(seq.saturating_add(1));
        let mut audio = [0; SAMPLES];
        for (to, b) in audio.iter_mut().zip(body.as_chunks::<2>().0) {
            *to = i16::from_be_bytes(*b);
        }
        Ok(Packet {
            seq,
            position,
            audio,
        })
    }
}
