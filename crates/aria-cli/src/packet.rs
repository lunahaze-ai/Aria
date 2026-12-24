//! Phase 0 packet: the final header layout, but with NO encryption or authentication tag.
//! Phase 2 replaces this and removes the plain mode.

pub const FRAMES: usize = 240; // 5 ms at 48 kHz
pub const SAMPLES: usize = FRAMES * 2;
pub const HEADER: usize = 22;
pub const LEN: usize = HEADER + SAMPLES * 2;
const VERSION: u8 = 0; // 0 = plaintext spike, never a shipped version
const AUDIO: u8 = 1;

#[derive(Debug, PartialEq)]
pub struct Packet {
    pub stream: u32,
    pub seq: u64,
    pub position: u64,
    pub audio: [i16; SAMPLES],
}

pub fn encode(p: &Packet) -> [u8; LEN] {
    let mut b = [0; LEN];
    b[0] = VERSION;
    b[1] = AUDIO;
    b[2..6].copy_from_slice(&p.stream.to_be_bytes());
    b[6..14].copy_from_slice(&p.seq.to_be_bytes());
    b[14..22].copy_from_slice(&p.position.to_be_bytes());
    for (out, s) in b[HEADER..].as_chunks_mut::<2>().0.iter_mut().zip(p.audio) {
        out.copy_from_slice(&s.to_be_bytes());
    }
    b
}

pub fn decode(b: &[u8]) -> Option<Packet> {
    if b.len() != LEN || b[0] != VERSION || b[1] != AUDIO {
        return None;
    }
    let mut audio = [0; SAMPLES];
    for (s, raw) in audio.iter_mut().zip(b[HEADER..].as_chunks::<2>().0) {
        *s = i16::from_be_bytes(*raw);
    }
    Some(Packet {
        stream: u32::from_be_bytes(b[2..6].try_into().ok()?),
        seq: u64::from_be_bytes(b[6..14].try_into().ok()?),
        position: u64::from_be_bytes(b[14..22].try_into().ok()?),
        audio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects_malformed() {
        let mut p = Packet {
            stream: 7,
            seq: 1 << 40,
            position: 99,
            audio: [0; SAMPLES],
        };
        p.audio[0] = i16::MIN;
        p.audio[SAMPLES - 1] = 1234;
        let b = encode(&p);
        assert_eq!(b.len(), 982); // 998 once the 16-byte tag exists
        assert_eq!(decode(&b), Some(p));
        assert_eq!(decode(&b[..LEN - 1]), None);
        assert_eq!(decode(&[0; 1200]), None);
        assert_eq!(decode(&[]), None);
        let mut wrong = b;
        wrong[0] = 9;
        assert_eq!(decode(&wrong), None);
    }
}
