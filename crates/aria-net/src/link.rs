//! Lasting links between paired computers.
//!
//! The computer that is heard calls the listener (`Transmitter` to `Server`), so only the
//! listener needs an open port: control over TCP, audio over UDP on the same number.
//!
//! A listener that wants to hear a computer calls it once and asks (`ask`). If that is allowed
//! there, the computer calls back as above.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::connection::{Connection, Identity, PATIENCE};
use crate::media::{self, Opener, Packet, SAMPLES, Sealer};
use crate::message::Message;
use crate::pairing::{Door, EXPIRY, Incoming, Pending, accept};
use crate::{Error, PublicKey};

/// Computers that can be heard at once.
pub const STREAMS: usize = 4;
/// Each side shows this often that it is still there,
const BEAT: Duration = Duration::from_secs(1);
/// and gives the other up after this long without a sign.
const GONE: Duration = Duration::from_secs(10);
/// How quickly threads notice that they should stop.
const TICK: Duration = Duration::from_millis(200);
/// Calls that may be proving who they are at the same time.
const HANDSHAKES: usize = 8;
const RETRY: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(10)];

type Trust = dyn Fn(&PublicKey) -> bool + Send + Sync;

enum Event {
    Start {
        peer: PublicKey,
        connection: usize,
        opener: Opener,
        leave: Arc<AtomicBool>,
        answer: mpsc::Sender<bool>,
    },
    Ask {
        peer: PublicKey,
        address: SocketAddr,
        answer: mpsc::Sender<Reply>,
    },
    End {
        connection: usize,
    },
    Pairing(Pending),
    Interrupted,
}

struct Stream {
    peer: PublicKey,
    connection: usize,
    opener: Opener,
    /// Tells the thread that looks after the connection to say goodbye.
    leave: Arc<AtomicBool>,
    started: bool,
    ended: bool,
}

/// The answer to "may I hear you?"
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    /// Yes: that computer calls back.
    Yes,
    /// Someone there has to allow it first.
    Waiting,
    No,
}

/// Where to put the answer. Dropping it means no.
pub struct Answer(mpsc::Sender<Reply>);

impl Answer {
    pub fn give(self, reply: Reply) {
        let _ = self.0.send(reply);
    }
}

// Audio is by far the most common case, and boxing it would allocate for every packet.
#[allow(clippy::large_enum_variant)]
pub enum Heard {
    Audio {
        channel: usize,
        /// First packet of a new stream: forget what the channel played before.
        first: bool,
        at: Instant,
        packet: Packet,
    },
    Joined {
        channel: usize,
        peer: PublicKey,
    },
    Left {
        channel: usize,
    },
    /// A paired computer wants to hear this one. If it may, call `address`.
    Asked {
        peer: PublicKey,
        address: SocketAddr,
        answer: Answer,
    },
    /// Someone got through the `Door`. Show the digits and ask.
    Pairing(Pending),
    /// Someone got through the `Door`, and pairing then broke off. The door is closed.
    PairingInterrupted,
    /// Nothing for a while, or only packets that were refused.
    Nothing,
}

/// Lets paired computers be heard here.
pub struct Server {
    udp: UdpSocket,
    address: SocketAddr,
    events: mpsc::Receiver<Event>,
    streams: [Option<Stream>; STREAMS],
    closed: Arc<AtomicBool>,
    silently: Arc<AtomicBool>,
    /// Callers being looked after.
    serving: Arc<AtomicUsize>,
    wanted: Box<dyn Fn(&PublicKey) -> bool + Send>,
    /// Audio packets refused: unknown, forged or repeated.
    pub refused: u64,
}

impl Server {
    pub fn open(
        ip: IpAddr,
        port: u16,
        identity: Arc<Identity>,
        is_paired: impl Fn(&PublicKey) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::with_door(ip, port, identity, is_paired, Door::default())
    }

    /// Also lets new computers pair while `door` is open.
    pub fn with_door(
        ip: IpAddr,
        port: u16,
        identity: Arc<Identity>,
        is_paired: impl Fn(&PublicKey) -> bool + Send + Sync + 'static,
        door: Door,
    ) -> Result<Self, Error> {
        let bind = || {
            let tcp = TcpListener::bind((ip, port))?;
            let address = tcp.local_addr()?;
            Ok::<_, Error>((tcp, address, UdpSocket::bind(address)?))
        };
        let mut bound = bind();
        // Tests let the system choose a TCP port, whose number may be reserved for UDP.
        for _ in 0..200 {
            if port != 0 || bound.is_ok() {
                break;
            }
            bound = bind();
        }
        let (tcp, address, udp) = bound?;
        udp.set_read_timeout(Some(TICK))?;
        let (sender, events) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let silently = Arc::new(AtomicBool::new(false));
        let stop = [closed.clone(), silently.clone()];
        let serving = Arc::new(AtomicUsize::new(0));
        let count = serving.clone();
        thread::spawn(move || {
            answer_calls(
                tcp,
                identity,
                Arc::new(is_paired),
                door,
                sender,
                stop,
                count,
            )
        });
        Ok(Self {
            udp,
            address,
            events,
            streams: [const { None }; STREAMS],
            closed,
            silently,
            serving,
            wanted: Box::new(|_| true),
            refused: 0,
        })
    }

    /// Makes closing look like a crash or a pulled cable, to test how the other side copes.
    #[doc(hidden)]
    pub fn vanish(&self) {
        self.silently.store(true, SeqCst);
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Of the paired computers, take sound only from those for which `wanted` is true.
    pub fn hear_only(&mut self, wanted: impl Fn(&PublicKey) -> bool + Send + 'static) {
        self.wanted = Box::new(wanted);
    }

    /// Stops hearing a computer and tells it so. `Heard::Left` follows.
    pub fn dismiss(&mut self, channel: usize) {
        if let Some(s) = &self.streams[channel] {
            s.leave.store(true, SeqCst);
        }
    }

    /// Waits up to 0.2 s for the next thing to happen. Call it without long breaks.
    pub fn receive(&mut self) -> Heard {
        if let Ok(event) = self.events.try_recv() {
            return self.handle(event);
        }
        let mut buffer = [0; 1500];
        let n = match self.udp.recv_from(&mut buffer) {
            Ok((n, _)) => n,
            Err(e) => {
                if Error::from(e).is_final() {
                    // Do not spin if the network itself has failed.
                    thread::sleep(Duration::from_millis(5));
                }
                return Heard::Nothing;
            }
        };
        let at = Instant::now();
        // Where a packet comes from proves nothing; only the key it was sealed with does.
        for (channel, s) in self.streams.iter_mut().enumerate() {
            let Some(s) = s.as_mut().filter(|s| !s.ended) else {
                continue;
            };
            match s.opener.open(&buffer[..n]) {
                Ok(packet) => {
                    let first = !std::mem::replace(&mut s.started, true);
                    return Heard::Audio {
                        channel,
                        first,
                        at,
                        packet,
                    };
                }
                Err(media::Refused::Unknown) => {}
                Err(_) => break,
            }
        }
        self.refused += 1;
        Heard::Nothing
    }

    fn handle(&mut self, event: Event) -> Heard {
        match event {
            Event::Start {
                peer,
                connection,
                opener,
                leave,
                answer,
            } => {
                if !(self.wanted)(&peer) {
                    return Heard::Nothing; // dropping `answer` refuses
                }
                let find = |f: &dyn Fn(&Option<Stream>) -> bool| self.streams.iter().position(f);
                // A computer that calls again replaces its own old stream.
                let channel = find(&|s| s.as_ref().is_some_and(|s| s.peer == peer))
                    .or_else(|| find(&|s| s.is_none()))
                    .or_else(|| find(&|s| s.as_ref().is_some_and(|s| s.ended)));
                let _ = answer.send(channel.is_some());
                let Some(channel) = channel else {
                    return Heard::Nothing;
                };
                self.streams[channel] = Some(Stream {
                    peer,
                    connection,
                    opener,
                    leave,
                    started: false,
                    ended: false,
                });
                Heard::Joined { channel, peer }
            }
            Event::Ask {
                peer,
                address,
                answer,
            } => Heard::Asked {
                peer,
                address,
                answer: Answer(answer),
            },
            Event::Pairing(pending) => Heard::Pairing(pending),
            Event::Interrupted => Heard::PairingInterrupted,
            Event::End { connection } => {
                for (channel, s) in self.streams.iter_mut().enumerate() {
                    if let Some(s) = s.as_mut().filter(|s| s.connection == connection) {
                        s.ended = true;
                        return Heard::Left { channel };
                    }
                }
                Heard::Nothing
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.closed.store(true, SeqCst);
        // Wake the thread that waits for calls.
        let mut address = self.address;
        if address.ip().is_unspecified() {
            address.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        let _ = TcpStream::connect_timeout(&address, TICK);
        // Let everyone hear a goodbye, or they would keep trying to come back.
        let deadline = Instant::now() + 3 * TICK;
        while self.serving.load(SeqCst) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn answer_calls(
    tcp: TcpListener,
    identity: Arc<Identity>,
    is_paired: Arc<Trust>,
    door: Door,
    events: mpsc::Sender<Event>,
    [closed, silently]: [Arc<AtomicBool>; 2],
    serving: Arc<AtomicUsize>,
) {
    let proving = Arc::new(AtomicUsize::new(0));
    for connection in 0.. {
        let call = tcp.accept();
        if closed.load(SeqCst) {
            return;
        }
        let Ok((stream, _)) = call else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if proving.fetch_add(1, SeqCst) >= HANDSHAKES {
            proving.fetch_sub(1, SeqCst);
            continue;
        }
        let (identity, is_paired, door) = (identity.clone(), is_paired.clone(), door.clone());
        let (events, closed, proving) = (events.clone(), closed.clone(), proving.clone());
        let (silently, serving) = (silently.clone(), serving.clone());
        thread::spawn(move || {
            let pairing = || door.take().then_some(EXPIRY);
            let accepted = accept(stream, &identity, door.name(), &*is_paired, pairing);
            proving.fetch_sub(1, SeqCst);
            match accepted {
                Ok(Incoming::Connected(c)) => {
                    serving.fetch_add(1, SeqCst);
                    serve(c, connection, &events, [&closed, &silently]);
                    serving.fetch_sub(1, SeqCst);
                    let _ = events.send(Event::End { connection });
                }
                Ok(Incoming::Pairing(pending)) => {
                    let _ = events.send(Event::Pairing(pending));
                }
                Err(Error::Interrupted) => {
                    let _ = events.send(Event::Interrupted);
                }
                Err(_) => {}
            }
        });
    }
}

/// Looks after one caller until either side leaves.
fn serve(
    mut c: Connection,
    connection: usize,
    events: &mpsc::Sender<Event>,
    [closed, silently]: [&AtomicBool; 2],
) {
    let mut heard = Instant::now();
    let leave = Arc::new(AtomicBool::new(false));
    while !closed.load(SeqCst) && !leave.load(SeqCst) {
        let sent = match c.receive(TICK) {
            Ok(Message::KeepAlive) => c.send(&Message::KeepAlive),
            Ok(Message::Stream { id, key }) => {
                let (answer, wait) = mpsc::channel();
                let _ = events.send(Event::Start {
                    peer: *c.peer(),
                    connection,
                    opener: Opener::new(id, &key),
                    leave: leave.clone(),
                    answer,
                });
                match wait.recv_timeout(Duration::from_secs(3)) {
                    Ok(true) => c.send(&Message::Welcome),
                    _ => {
                        let _ = c.send(&Message::Refused);
                        return;
                    }
                }
            }
            Ok(Message::Ask { port }) => {
                // Only ever call back to where this computer really is.
                let Ok(from) = c.address() else { return };
                let (answer, wait) = mpsc::channel();
                let _ = events.send(Event::Ask {
                    peer: *c.peer(),
                    address: SocketAddr::new(from.ip(), port),
                    answer,
                });
                let _ = c.send(&match wait.recv_timeout(Duration::from_secs(3)) {
                    Ok(Reply::Yes) => Message::Welcome,
                    Ok(Reply::Waiting) => Message::Waiting,
                    _ => Message::Refused,
                });
                return;
            }
            Err(Error::TimedOut) if heard.elapsed() < GONE => continue,
            // Goodbye, something out of place, or the connection is gone.
            _ => return,
        };
        if sent.is_err() {
            return;
        }
        heard = Instant::now();
    }
    if !silently.load(SeqCst) {
        let _ = c.send(&Message::Goodbye);
    }
}

/// Asks a paired computer whether it may be heard here. If so, it calls the `Server` on `port`.
pub fn ask(
    address: SocketAddr,
    identity: &Identity,
    expected: impl Fn(&PublicKey) -> bool,
    port: u16,
) -> Result<Reply, Error> {
    let tcp = TcpStream::connect_timeout(&address, PATIENCE)?;
    let mut c = Connection::open(tcp, identity, expected)?;
    c.send(&Message::Ask { port })?;
    match c.receive(PATIENCE)? {
        Message::Welcome => Ok(Reply::Yes),
        Message::Waiting => Ok(Reply::Waiting),
        Message::Refused => Ok(Reply::No),
        _ => Err(Error::BadMessage),
    }
}

pub enum Status {
    /// Contact is lost and being restored. Nothing is sent meanwhile.
    Lost,
    Back,
    /// Given up: the listener stopped, is full, or no longer knows this computer.
    Ended(Error),
}

struct Route {
    sealer: Sealer,
    udp: UdpSocket,
}

/// Lets this computer be heard on another one. Creating it is the user's permission to send.
pub struct Transmitter {
    peer: PublicKey,
    route: Option<Route>,
    routes: mpsc::Receiver<Option<Route>>,
    statuses: mpsc::Receiver<Status>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

fn dial(
    address: SocketAddr,
    identity: &Identity,
    expected: &Trust,
) -> Result<(Connection, Route), Error> {
    let tcp = TcpStream::connect_timeout(&address, PATIENCE)?;
    let mut c = Connection::open(tcp, identity, expected)?;
    let sealer = c.start_stream()?;
    let any: IpAddr = match address {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    let udp = UdpSocket::bind((any, 0))?;
    udp.connect(address)?;
    Ok((c, Route { sealer, udp }))
}

impl Transmitter {
    /// Fails at once if the listener cannot be reached or is not `expected`. Later it keeps
    /// trying to restore a lost link by itself.
    pub fn start(
        address: SocketAddr,
        identity: Arc<Identity>,
        expected: impl Fn(&PublicKey) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let (c, route) = dial(address, &identity, &expected)?;
        let peer = *c.peer();
        let (new_route, routes) = mpsc::channel();
        let (status, statuses) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::spawn(move || {
            // A lost link may only be restored to the same computer.
            let same = move |k: &PublicKey| *k == peer && expected(k);
            keep_linked(c, address, &identity, &same, &new_route, &status, &stopping);
        });
        Ok(Self {
            peer,
            route: Some(route),
            routes,
            statuses,
            stop,
            worker: Some(worker),
        })
    }

    pub fn peer(&self) -> &PublicKey {
        &self.peer
    }

    /// Sends 5 ms of sound. False if it could not be sent, for example while contact is lost.
    pub fn send(&mut self, position: u64, audio: &[i16; SAMPLES]) -> bool {
        while let Ok(route) = self.routes.try_recv() {
            self.route = route;
        }
        let Some(r) = &mut self.route else {
            return false;
        };
        let Some(packet) = r.sealer.seal(position, audio) else {
            return false;
        };
        r.udp.send(&packet).is_ok()
    }

    /// The next change since last asked.
    pub fn status(&self) -> Option<Status> {
        self.statuses.try_recv().ok()
    }
}

impl Drop for Transmitter {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn keep_linked(
    mut c: Connection,
    address: SocketAddr,
    identity: &Identity,
    expected: &Trust,
    routes: &mpsc::Sender<Option<Route>>,
    status: &mpsc::Sender<Status>,
    stop: &AtomicBool,
) {
    while !stop.load(SeqCst) {
        let ended = watch(&mut c, stop);
        let _ = routes.send(None);
        if stop.load(SeqCst) {
            let _ = c.send(&Message::Goodbye);
            return;
        }
        if let Some(error) = ended {
            let _ = status.send(Status::Ended(error));
            return;
        }
        let _ = status.send(Status::Lost);
        let mut wait = RETRY[0];
        loop {
            let until = Instant::now() + wait;
            while Instant::now() < until {
                if stop.load(SeqCst) {
                    return;
                }
                thread::sleep(TICK.min(until.saturating_duration_since(Instant::now())));
            }
            match dial(address, identity, expected) {
                Ok((new, route)) => {
                    c = new;
                    let _ = routes.send(Some(route));
                    let _ = status.send(Status::Back);
                    break;
                }
                Err(e @ (Error::NotTrusted | Error::Full)) => {
                    let _ = status.send(Status::Ended(e));
                    return;
                }
                Err(_) => wait = (wait * 2).min(RETRY[1]),
            }
        }
    }
    let _ = c.send(&Message::Goodbye);
}

/// Returns when the link breaks, with the reason if there is no point in restoring it.
fn watch(c: &mut Connection, stop: &AtomicBool) -> Option<Error> {
    let (mut heard, mut sent) = (Instant::now(), Instant::now());
    while !stop.load(SeqCst) {
        if sent.elapsed() >= BEAT {
            sent = Instant::now();
            if c.send(&Message::KeepAlive).is_err() {
                return None;
            }
        }
        match c.receive(TICK) {
            Ok(Message::KeepAlive) => heard = Instant::now(),
            Ok(Message::Goodbye) => return Some(Error::Closed),
            Ok(_) => return Some(Error::BadMessage),
            Err(Error::TimedOut) if heard.elapsed() < GONE => {}
            Err(_) => return None,
        }
    }
    None
}
