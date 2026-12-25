//! Finding computers on the same network, with mDNS.
//!
//! Anyone on the network can announce any name, so this only suggests where to connect. Who is
//! there is decided by the pinned key when the connection opens.

use std::collections::BTreeMap;
use std::io::Result;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use aria_net::message::clean_name;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;

const SERVICE: &str = "_aria-audio._tcp.local";
/// A crowded or hostile network cannot make the list grow without end.
const MOST: usize = 32;
const LONGEST: usize = 63; // bytes in one part of a DNS name

/// Lets other computers find this one until dropped.
pub struct Announcement(#[allow(dead_code)] system::Announcement);

impl Announcement {
    pub fn new(name: &str, port: u16) -> Result<Self> {
        // A dot would separate two parts of a DNS name.
        let mut name = clean_name(&name.replace('.', "-"));
        while name.len() > LONGEST {
            name.pop();
        }
        if name.is_empty() {
            name = "computer".into();
        }
        system::Announcement::new(&name, port).map(Self)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// As announced, so not proof of anything.
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

/// What the system reports while looking around. The names are full mDNS names.
enum Event {
    Here(String, Vec<Ipv4Addr>, u16),
    Gone(String),
}

/// Looks around for up to `patience`, or until `enough` returns true for a computer.
pub fn find(patience: Duration, enough: impl Fn(&Found) -> bool) -> Result<Vec<Found>> {
    let search = system::Search::new()?;
    let deadline = Instant::now() + patience;
    let mut found = BTreeMap::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match search.next(left) {
            Some(Event::Here(fullname, addresses, port)) => {
                let Some(one) = describe(&fullname, addresses, port, is_near) else {
                    continue;
                };
                let done = enough(&one);
                if found.len() < MOST || found.contains_key(&fullname) {
                    found.insert(fullname, one);
                }
                if done {
                    break;
                }
            }
            Some(Event::Gone(fullname)) => drop(found.remove(&fullname)),
            None => {}
        }
    }
    Ok(found.into_values().collect())
}

/// Whether an address is on a network this computer is directly part of.
fn is_near(there: &SocketAddr) -> bool {
    // Sends nothing; only asks which of our own addresses would be used.
    let here = UdpSocket::bind(("0.0.0.0", 0)).and_then(|s| {
        s.connect(there)?;
        s.local_addr()
    });
    match (here.map(|a| a.ip()), there.ip()) {
        (Ok(IpAddr::V4(a)), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        _ => false,
    }
}

fn describe(
    fullname: &str,
    addresses: impl IntoIterator<Item = Ipv4Addr>,
    port: u16,
    near: impl Fn(&SocketAddr) -> bool,
) -> Option<Found> {
    let name = fullname.strip_suffix(SERVICE)?.strip_suffix('.')?;
    let name = clean_name(name);
    let mut addresses: Vec<_> = addresses
        .into_iter()
        .filter(|a| {
            !(a.is_loopback() || a.is_multicast() || a.is_unspecified() || a.is_broadcast())
        })
        .map(|a| SocketAddr::new(IpAddr::V4(a), port))
        .collect();
    // A computer also announces addresses of its VPN and virtual networks. Try those last.
    addresses.sort_by_key(|a| (!near(a), *a));
    addresses.dedup();
    addresses.truncate(8);
    (!name.is_empty() && !addresses.is_empty() && port != 0).then_some(Found { name, addresses })
}

/// Whether an announced name belongs to `name`. When two computers share a name, mDNS renames
/// one of them to "name (2)".
pub fn same_name(announced: &str, name: &str) -> bool {
    let base = |s: &str| {
        let s = clean_name(s).to_lowercase();
        match s.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
            Some((base, n)) if n.parse::<u32>().is_ok() => base.to_string(),
            _ => s,
        }
    };
    base(announced) == base(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announced_details_are_cleaned() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let near = |a: &SocketAddr| a.to_string().starts_with("192.168.1.");
        let all = [ip("127.0.0.1"), ip("192.168.1.9"), ip("224.0.0.1")];
        let one = describe(
            "Kitchen\u{1b}[31m PC._aria-audio._tcp.local",
            all,
            47_800,
            near,
        )
        .unwrap();
        assert_eq!(one.name, "Kitchen31m PC");
        assert_eq!(one.addresses, ["192.168.1.9:47800".parse().unwrap()]);
        assert_eq!(
            describe("A._aria-audio._tcp.local", [ip("127.0.0.1")], 1, near),
            None
        );
        assert_eq!(describe("\u{7}._aria-audio._tcp.local", all, 1, near), None);
        assert_eq!(describe("A._aria-audio._tcp.local", all, 0, near), None);
        let vpn_too = [ip("100.64.0.2"), ip("192.168.1.9"), ip("192.168.1.9")];
        let one = describe("A._aria-audio._tcp.local", vpn_too, 1, near).unwrap();
        let ips: Vec<_> = one.addresses.iter().map(|a| a.ip().to_string()).collect();
        assert_eq!(ips, ["192.168.1.9", "100.64.0.2"]);
    }

    #[test]
    fn names_match_despite_case_and_numbering() {
        assert!(same_name("OFFICE-PC (2)", "office-pc"));
        assert!(same_name("Office", "Office"));
        assert!(!same_name("Office (old)", "Office"));
        assert!(!same_name("Office 2", "Office"));
    }
}
