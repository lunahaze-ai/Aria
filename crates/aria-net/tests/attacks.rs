//! Pairing, the control connection and audio packets, used honestly and under attack.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use aria_net::connection::{Connection, Identity};
use aria_net::media::{LEN, Opener, Refused, SAMPLES, Sealer, stream_id};
use aria_net::message::Message;
use aria_net::pairing::{EXPIRY, Incoming, Pending, accept, request};
use aria_net::{Error, PublicKey};
use zeroize::Zeroizing;

const SOON: Duration = Duration::from_secs(5);

fn wire() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    (a, l.accept().unwrap().0)
}

fn new() -> Identity {
    Identity::generate().unwrap()
}

/// Small deterministic generator, so a failure can be repeated.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 24) as u8).collect()
    }
}

/// Starts pairing over `a` and `b` and returns what both screens would show.
fn start(caller: &Identity, other: &Identity, expiry: Duration) -> (Pending, Pending) {
    let (a, b) = wire();
    thread::scope(|s| {
        let other = s.spawn(|| accept(b, other, "Other", |_| false, || Some(expiry)).unwrap());
        let p = request(a, caller, "Caller\u{202e}\n", expiry).unwrap();
        let Incoming::Pairing(q) = other.join().unwrap() else {
            panic!("not pairing")
        };
        (p, q)
    })
}

fn both(p: Pending, q: Pending, yes: [bool; 2]) -> [Result<PublicKey, Error>; 2] {
    let other = thread::spawn(move || q.answer(yes[1]));
    [p.answer(yes[0]), other.join().unwrap()]
}

fn connected(a: &Identity, b: &Identity) -> (Connection, Connection) {
    let (x, y) = wire();
    thread::scope(|s| {
        let other = s.spawn(|| accept(y, b, "", |k| k == a.public(), || None).unwrap());
        let c = Connection::open(x, a, |k| k == b.public()).unwrap();
        let Incoming::Connected(d) = other.join().unwrap() else {
            panic!("not connected")
        };
        (c, d)
    })
}

#[test]
fn pair_then_reconnect_then_stream() {
    let (a, b) = (new(), new());
    let (p, q) = start(&a, &b, EXPIRY);
    assert_eq!(p.digits(), q.digits());
    assert_eq!((p.name(), q.name()), ("Other", "Caller"));
    let [for_a, for_b] = both(p, q, [true, true]);
    assert_eq!((for_a.unwrap(), for_b.unwrap()), (*b.public(), *a.public()));

    let stream = |from: &mut Connection, to: &mut Connection| {
        thread::scope(|s| {
            let sealer = s.spawn(|| from.start_stream().unwrap());
            let Message::Stream { id, key } = to.receive(SOON).unwrap() else {
                panic!("no stream")
            };
            to.send(&Message::Welcome).unwrap();
            (sealer.join().unwrap(), id, Opener::new(id, &key))
        })
    };
    let (mut from, mut to) = connected(&a, &b);
    let (mut sealer, id, mut opener) = stream(&mut from, &mut to);
    let audio = std::array::from_fn(|i| i as i16 - 240);
    for position in [0, 240, 9_600] {
        let packet = sealer.seal(position, &audio).unwrap();
        assert_eq!(stream_id(&packet), Some(id));
        let got = opener.open(&packet).unwrap();
        assert_eq!((got.position, got.audio), (position, audio));
    }
    // A key never outlives its connection.
    let (mut from, mut to) = connected(&a, &b);
    let (mut second, ..) = stream(&mut from, &mut to);
    assert!(opener.open(&second.seal(0, &audio).unwrap()).is_err());
}

#[test]
fn pairing_needs_both_people_in_time() {
    for yes in [[true, false], [false, true], [false, false]] {
        let (p, q) = start(&new(), &new(), EXPIRY);
        assert!(both(p, q, yes).iter().all(|r| r.is_err()), "{yes:?}");
    }
    // Nobody answers on the other side.
    let (p, _q) = start(&new(), &new(), Duration::from_millis(200));
    assert!(matches!(p.answer(true), Err(Error::TimedOut)));
    // Both say yes, too late.
    let (p, q) = start(&new(), &new(), Duration::from_millis(50));
    thread::sleep(Duration::from_millis(100));
    assert!(both(p, q, [true, true]).iter().all(|r| r.is_err()));
}

#[test]
fn someone_in_the_middle_makes_the_digits_differ() {
    // By chance two sides agree once in a million tries.
    for _ in 0..100 {
        let mallory = new();
        let (victim, _m1) = start(&new(), &mallory, EXPIRY);
        let (_m2, other) = start(&mallory, &new(), EXPIRY);
        assert_ne!(victim.digits(), other.digits());
    }
}

#[test]
fn strangers_are_refused() {
    let (a, b, stranger) = (new(), new(), new());
    let try_open = |who: &Identity, expected: &PublicKey| {
        let (x, y) = wire();
        thread::scope(|s| {
            let other = s.spawn(|| accept(y, &b, "", |k| k == a.public(), || None).is_ok());
            let opened = Connection::open(x, who, |k| k == expected).err();
            (opened, other.join().unwrap())
        })
    };
    // Unknown caller.
    let (error, accepted) = try_open(&stranger, b.public());
    assert!(matches!(error, Some(Error::NotTrusted)) && !accepted);
    // The caller expected somebody else, and must not even say why it called.
    let (error, accepted) = try_open(&a, stranger.public());
    assert!(matches!(error, Some(Error::NotTrusted)) && !accepted);
    // Pairing while it is switched off, even by a paired computer.
    let (x, y) = wire();
    thread::scope(|s| {
        let other = s.spawn(|| accept(y, &b, "", |_| true, || None).is_err());
        assert!(matches!(request(x, &a, "", EXPIRY), Err(Error::NotTrusted)));
        assert!(other.join().unwrap());
    });
    // Calling oneself.
    let (x, y) = wire();
    thread::scope(|s| {
        s.spawn(|| accept(y, &a, "", |_| true, || None).is_err());
        assert!(Connection::open(x, &a, |_| true).is_err());
    });
}

/// Passes bytes both ways, flipping one bit of byte `at` of what the caller sends.
fn flip_one(at: usize) -> (TcpStream, TcpStream) {
    let ((a, mut m1), (mut m2, b)) = (wire(), wire());
    let (mut back_from, mut back_to) = (m2.try_clone().unwrap(), m1.try_clone().unwrap());
    thread::spawn(move || {
        let _ = std::io::copy(&mut back_from, &mut back_to);
        let _ = back_to.shutdown(Shutdown::Both);
    });
    thread::spawn(move || {
        let (mut seen, mut buffer) = (0, [0; 512]);
        while let Ok(n @ 1..) = m1.read(&mut buffer) {
            if (seen..seen + n).contains(&at) {
                buffer[at - seen] ^= 1;
            }
            seen += n;
            if m2.write_all(&buffer[..n]).is_err() {
                break;
            }
        }
        let _ = m2.shutdown(Shutdown::Both);
    });
    (a, b)
}

#[test]
fn any_changed_byte_on_the_control_connection_is_noticed() {
    let (a, b) = (new(), new());
    // The caller's handshake is 34 + 66 bytes, `Connect` 19 and `KeepAlive` 19.
    let accepted: Vec<usize> = thread::scope(|s| {
        let runs: Vec<_> = (0..139)
            .map(|at| {
                let (a, b) = (&a, &b);
                s.spawn(move || {
                    let (x, y) = flip_one(at);
                    let caller = s.spawn(move || {
                        let mut c = Connection::open(x, a, |k| k == b.public())?;
                        c.send(&Message::KeepAlive)?;
                        thread::sleep(Duration::from_millis(100));
                        Ok::<_, Error>(())
                    });
                    let heard = match accept(y, b, "", |k| k == a.public(), || None) {
                        Ok(Incoming::Connected(mut c)) => {
                            c.receive(Duration::from_millis(500)).is_ok()
                        }
                        _ => false,
                    };
                    let _ = caller.join().unwrap();
                    heard.then_some(at)
                })
            })
            .collect();
        runs.into_iter().filter_map(|r| r.join().unwrap()).collect()
    });
    // 138 is past the end: nothing was changed, which proves the test itself works.
    assert_eq!(accepted, [138]);
}

#[test]
fn junk_on_the_control_port_is_harmless() {
    let mut rng = Rng(0xA51A);
    let me = new();
    for round in 0..1_500 {
        let (mut x, y) = wire();
        let n = (rng.next() % 600) as usize;
        let mut junk = rng.bytes(n);
        // Often a believable length, so that the handshake itself sees the junk.
        if round % 2 == 0 && n > 40 {
            junk[..2].copy_from_slice(&32u16.to_be_bytes());
        }
        let _ = x.write_all(&junk);
        let _ = x.shutdown(Shutdown::Write);
        assert!(accept(y, &me, "", |_| true, || Some(EXPIRY)).is_err());
    }
}

#[test]
fn a_caller_that_says_nothing_is_dropped() {
    let (_x, y) = wire();
    let start = Instant::now();
    let result = accept(y, &new(), "", |_| true, || Some(EXPIRY));
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(start.elapsed() < Duration::from_secs(7));
}

#[test]
fn message_parser_survives_junk() {
    let mut rng = Rng(7);
    for _ in 0..500_000 {
        let n = (rng.next() % 75) as usize;
        let mut bytes = rng.bytes(n);
        if let Some(kind) = bytes.first_mut() {
            *kind %= 14;
        }
        // Whatever it accepts must be the one way to write that message.
        if let Some(m) = Message::decode(&bytes) {
            assert_eq!(m.encode()[..], bytes);
        }
    }
}

fn pair_of_ends() -> (Sealer, Opener) {
    let key = Zeroizing::new([42; 32]);
    (Sealer::new(5, &key), Opener::new(5, &key))
}

#[test]
fn changed_audio_packets_are_refused() {
    let (mut sealer, mut opener) = pair_of_ends();
    let packet = sealer.seal(0, &[1000; SAMPLES]).unwrap();
    assert_eq!(packet.len(), 998);
    for at in 0..LEN {
        for bit in 0..8 {
            let mut bad = packet;
            bad[at] ^= 1 << bit;
            assert!(opener.open(&bad).is_err(), "byte {at}, bit {bit}");
        }
    }
    for n in (0..1_500).filter(|n| *n != LEN) {
        let mut wrong = packet.to_vec();
        wrong.resize(n, 0);
        assert_eq!(opener.open(&wrong).err(), Some(Refused::Unknown));
    }
    let mut other = Opener::new(5, &Zeroizing::new([43; 32]));
    assert_eq!(other.open(&packet).err(), Some(Refused::Forged));
    // None of that moved the window: the real one still gets in.
    assert!(opener.open(&packet).is_ok());
}

#[test]
fn audio_packets_play_once_and_may_overtake_each_other() {
    let (mut sealer, mut opener) = pair_of_ends();
    let packets: Vec<_> = (0..3_000)
        .map(|n| sealer.seal(n * 240, &[0; SAMPLES]).unwrap())
        .collect();
    // The same silence never looks the same twice.
    assert_ne!(packets[0][22..], packets[1][22..]);
    for seq in [2, 0, 1, 500, 3, 499] {
        assert_eq!(opener.open(&packets[seq]).unwrap().seq, seq as u64);
        assert_eq!(opener.open(&packets[seq]).err(), Some(Refused::Replayed));
    }
    assert!(opener.open(&packets[2_000]).is_ok());
    assert_eq!(opener.open(&packets[976]).err(), Some(Refused::Replayed));
    assert!(opener.open(&packets[977]).is_ok());
    for seq in [0, 1, 2, 3, 499, 500, 977, 2_000] {
        assert_eq!(opener.open(&packets[seq]).err(), Some(Refused::Replayed));
    }
}

#[test]
fn junk_on_the_audio_port_is_harmless_and_cheap() {
    let (mut sealer, mut opener) = pair_of_ends();
    let mut rng = Rng(99);
    for _ in 0..50_000 {
        let mut junk = rng.bytes(LEN);
        junk[..6].copy_from_slice(&[1, 1, 0, 0, 0, 5]);
        assert!(opener.open(&junk).is_err());
    }
    let start = Instant::now();
    for n in 0..20_000 {
        let packet = sealer.seal(n, &[n as i16; SAMPLES]).unwrap();
        opener.open(&packet).unwrap();
    }
    // 200 packets make one second.
    let share = start.elapsed().as_secs_f64() / 100.0;
    println!(
        "encrypting and decrypting takes {:.3}% of a core",
        share * 100.0
    );
    assert!(share < 0.01);
}
