//! Lasting links over real sockets within this computer, without any sound hardware.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use aria_net::connection::{Identity, PATIENCE};
use aria_net::link::{Heard, Reply, STREAMS, Server, Status, Transmitter, ask};
use aria_net::media::SAMPLES;
use aria_net::pairing::{Door, EXPIRY, Pending, peek, request};
use aria_net::{Error, PublicKey};

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn new() -> Arc<Identity> {
    Arc::new(Identity::generate().unwrap())
}

fn serve(me: &Arc<Identity>, port: u16, paired: &[&Arc<Identity>]) -> Server {
    let keys: Vec<PublicKey> = paired.iter().map(|i| *i.public()).collect();
    Server::open(HERE, port, me.clone(), move |k| keys.contains(k)).unwrap()
}

/// Starts a transmitter while `server` keeps answering, as it does in the app.
fn call(server: &mut Server, me: &Arc<Identity>) -> (Result<Transmitter, Error>, Option<usize>) {
    let (address, me) = (server.address(), me.clone());
    let starting = thread::spawn(move || Transmitter::start(address, me, |_| true));
    let mut joined = None;
    while !starting.is_finished() {
        if let Heard::Joined { channel, .. } = server.receive() {
            joined = Some(channel);
        }
    }
    (starting.join().unwrap(), joined)
}

/// The next audio packet: channel, whether first, and its first sample.
fn next_audio(server: &mut Server) -> Option<(usize, bool, i16)> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if let Heard::Audio {
            channel,
            first,
            packet,
            ..
        } = server.receive()
        {
            return Some((channel, first, packet.audio[0]));
        }
    }
    None
}

#[test]
fn four_paired_computers_are_heard_and_a_fifth_is_turned_away() {
    let me = new();
    let them: Vec<_> = (0..=STREAMS).map(|_| new()).collect();
    let mut server = serve(&me, 0, &them.iter().collect::<Vec<_>>());
    let mut links = Vec::new();
    for (i, who) in them[..STREAMS].iter().enumerate() {
        let (link, joined) = call(&mut server, who);
        let mut link = link.unwrap();
        assert_eq!((joined, link.peer()), (Some(i), me.public()));
        for n in 0..3 {
            assert!(link.send(n * 240, &[i as i16 * 10 + n as i16; SAMPLES]));
            let expected = (i, n == 0, i as i16 * 10 + n as i16);
            assert_eq!(next_audio(&mut server), Some(expected));
        }
        links.push(link);
    }
    let (fifth, _) = call(&mut server, &them[STREAMS]);
    assert!(matches!(fifth.err(), Some(Error::Full)));

    // A computer that calls again gets its own place back, not a second one.
    let (again, joined) = call(&mut server, &them[2]);
    assert!(again.is_ok() && joined == Some(2));

    // When one leaves, its place is free.
    drop(links.remove(0));
    let start = Instant::now();
    while !matches!(server.receive(), Heard::Left { channel: 0 }) {
        assert!(start.elapsed() < Duration::from_secs(3), "nobody left");
    }
    let (fifth, joined) = call(&mut server, &them[STREAMS]);
    assert!(fifth.is_ok() && joined == Some(0));
}

#[test]
fn strangers_and_junk_do_not_get_through() {
    let (me, friend, stranger) = (new(), new(), new());
    let mut server = serve(&me, 0, &[&friend]);
    let (refused, joined) = call(&mut server, &stranger);
    assert!(matches!(refused.err(), Some(Error::NotTrusted)) && joined.is_none());

    let (link, _) = call(&mut server, &friend);
    let mut link = link.unwrap();
    let attacker = UdpSocket::bind((HERE, 0)).unwrap();
    // What the old unencrypted mode sent, and a wrong size.
    let mut plain = [0u8; 982];
    plain[1] = 1;
    for n in 0..50 {
        attacker.send_to(&plain, server.address()).unwrap();
        attacker.send_to(&[1, 1, 0], server.address()).unwrap();
        assert!(link.send(n * 240, &[n as i16; SAMPLES]));
        let heard = next_audio(&mut server);
        assert_eq!(heard, Some((0, n == 0, n as i16)));
    }
    assert_eq!(server.refused, 100);
}

#[test]
fn a_link_comes_back_when_the_listener_does() {
    let (me, friend) = (new(), new());
    let mut server = serve(&me, 0, &[&friend]);
    let port = server.address().port();
    let (link, _) = call(&mut server, &friend);
    let mut link = link.unwrap();

    // Cut off without a goodbye: the socket closes, as when a program is killed.
    server.vanish();
    drop(server);
    let mut lost = false;
    let start = Instant::now();
    while !lost && start.elapsed() < Duration::from_secs(5) {
        link.send(0, &[1; SAMPLES]);
        lost = matches!(link.status(), Some(Status::Lost));
        thread::sleep(Duration::from_millis(5));
    }
    assert!(lost && !link.send(0, &[1; SAMPLES]));

    thread::sleep(Duration::from_millis(700));
    let mut server = serve(&me, port, &[&friend]);
    let back = Instant::now();
    let sending = thread::spawn(move || {
        for n in 0..1_000 {
            link.send(n * 240, &[9; SAMPLES]);
            thread::sleep(Duration::from_millis(5));
        }
    });
    let mut heard = None;
    while heard.is_none() && back.elapsed() < Duration::from_secs(5) {
        heard = next_audio(&mut server);
    }
    println!(
        "heard again {:.2} s after the listener came back",
        back.elapsed().as_secs_f64()
    );
    assert_eq!(heard, Some((0, true, 9)));
    assert!(back.elapsed() < Duration::from_secs(3));
    sending.join().unwrap();
}

#[test]
fn stopping_the_listener_ends_sending() {
    let (me, friend) = (new(), new());
    let mut server = serve(&me, 0, &[&friend]);
    let (link, _) = call(&mut server, &friend);
    let link = link.unwrap();
    drop(server);
    let start = Instant::now();
    loop {
        match link.status() {
            Some(Status::Ended(Error::Closed)) => break,
            Some(_) => panic!("must not try to reconnect"),
            None => assert!(start.elapsed() < Duration::from_secs(3)),
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Hearing a computer needs its yes, and only the one that asked is told where to call.
#[test]
fn a_listener_asks_and_gets_the_answer() {
    let (me, friend, stranger) = (new(), new(), new());
    let mut asked = serve(&friend, 0, &[&me]);
    let (address, port) = (asked.address(), 40_123);
    let mut try_as = |who: &Arc<Identity>, reply: Option<Reply>| {
        let (who, expected) = (who.clone(), *friend.public());
        let asking = thread::spawn(move || ask(address, &who, |k| *k == expected, port));
        let mut seen = None;
        while !asking.is_finished() {
            if let Heard::Asked {
                peer,
                address,
                answer,
            } = asked.receive()
            {
                seen = Some((peer, address));
                if let Some(reply) = reply {
                    answer.give(reply);
                }
            }
        }
        (asking.join().unwrap(), seen)
    };
    let here = Some((*me.public(), (HERE, port).into()));
    for reply in [Reply::Yes, Reply::Waiting, Reply::No] {
        let (got, seen) = try_as(&me, Some(reply));
        assert_eq!((got.unwrap(), seen), (reply, here));
    }
    // No answer is a no.
    assert_eq!(try_as(&me, None).0.unwrap(), Reply::No);
    let (got, seen) = try_as(&stranger, Some(Reply::Yes));
    assert!(matches!(got, Err(Error::NotTrusted)) && seen.is_none());
}

/// A paired computer cannot push its sound on someone who did not ask for it.
#[test]
fn unwanted_sound_is_refused_and_a_dismissed_computer_leaves() {
    let (me, friend, other) = (new(), new(), new());
    let mut server = serve(&me, 0, &[&friend, &other]);
    let wanted = *friend.public();
    server.hear_only(move |k| *k == wanted);
    let (refused, joined) = call(&mut server, &other);
    assert!(matches!(refused.err(), Some(Error::Full)) && joined.is_none());

    let (link, joined) = call(&mut server, &friend);
    let (link, start) = (link.unwrap(), Instant::now());
    server.dismiss(joined.unwrap());
    while !matches!(server.receive(), Heard::Left { channel: 0 }) {
        assert!(start.elapsed() < Duration::from_secs(3), "still there");
    }
    while !matches!(link.status(), Some(Status::Ended(Error::Closed))) {
        assert!(start.elapsed() < Duration::from_secs(3), "was not told");
        thread::sleep(Duration::from_millis(20));
    }
}

/// What the server reports about pairing, if anything.
fn pairing(server: &mut Server) -> Option<Result<Pending, ()>> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        match server.receive() {
            Heard::Pairing(p) => return Some(Ok(p)),
            Heard::PairingInterrupted => return Some(Err(())),
            _ => {}
        }
    }
    None
}

fn start_pairing(to: SocketAddr, me: &Identity) -> Result<Pending, Error> {
    request(TcpStream::connect(to).unwrap(), me, "Caller", EXPIRY)
}

#[test]
fn each_opening_of_the_door_lets_one_attempt_through() {
    let (me, caller) = (new(), new());
    let door = Door::new("Listener");
    let mut server = Server::with_door(HERE, 0, me.clone(), |_| false, door.clone()).unwrap();
    let to = server.address();
    let peek_at_digits = || peek(TcpStream::connect(to).unwrap(), &caller, true).unwrap();
    let refused = || matches!(start_pairing(to, &caller), Err(Error::NotTrusted));

    // Closed until the user starts pairing.
    assert!(refused());
    door.open();
    // Someone who leaves before the random numbers has learned nothing and costs nothing.
    drop(TcpStream::connect(to).unwrap());
    peek(TcpStream::connect(to).unwrap(), &caller, false).unwrap();
    thread::sleep(Duration::from_millis(100));

    let mut p = start_pairing(to, &caller).unwrap();
    let mut q = pairing(&mut server).unwrap().unwrap();
    assert_eq!((p.digits(), p.name()), (q.digits(), "Listener"));
    assert!(refused(), "a second one while the digits are on screen");
    p.say(true).unwrap();
    assert!(p.outcome(Duration::from_millis(50)).unwrap().is_none());
    assert!(q.outcome(Duration::from_millis(50)).unwrap().is_none());
    q.say(true).unwrap();
    assert_eq!(q.outcome(PATIENCE).unwrap(), Some(*caller.public()));
    assert_eq!(p.outcome(PATIENCE).unwrap(), Some(*me.public()));
    assert!(refused(), "once paired");

    // One look at the digits is all anyone gets.
    door.open();
    assert!(peek_at_digits());
    assert!(matches!(pairing(&mut server), Some(Err(()))));
    assert!(!peek_at_digits() && refused());
}

#[test]
fn a_no_is_noticed_while_the_digits_are_on_screen() {
    let (me, caller) = (new(), new());
    let door = Door::new("Listener");
    let mut server = Server::with_door(HERE, 0, me.clone(), |_| false, door.clone()).unwrap();
    for change_of_mind in [false, true] {
        door.open();
        let mut p = start_pairing(server.address(), &caller).unwrap();
        let mut q = pairing(&mut server).unwrap().unwrap();
        if change_of_mind {
            p.say(true).unwrap();
            assert!(q.outcome(Duration::from_millis(50)).unwrap().is_none());
        }
        assert!(matches!(p.say(false), Err(Error::Declined)));
        assert!(matches!(q.outcome(PATIENCE), Err(Error::Declined)));
    }
}
