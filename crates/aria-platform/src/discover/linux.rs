//! mDNS through `mdns-sd`.

use std::io::{Error, Result};
use std::net::Ipv4Addr;
use std::time::Duration;

use mdns_sd::{IfKind, Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};

use super::{Event, SERVICE};

/// IPv4 only, like the links themselves.
fn daemon() -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new().map_err(Error::other)?;
    daemon
        .disable_interface(vec![IfKind::IPv6, IfKind::LoopbackV4])
        .map_err(Error::other)?;
    Ok(daemon)
}

pub struct Announcement {
    daemon: ServiceDaemon,
    name: String,
}

impl Announcement {
    pub fn new(name: &str, port: u16) -> Result<Self> {
        // Not the computer's own host name, which the system may already announce.
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(Error::other)?;
        let host = format!("aria-{:016x}.local.", u64::from_le_bytes(random));
        let service = format!("{SERVICE}.");
        let info = ServiceInfo::new(&service, name, &host, "", port, &[("v", "1")][..])
            .map_err(Error::other)?
            .enable_addr_auto();
        let name = info.get_fullname().to_string();
        let daemon = daemon()?;
        daemon.register(info).map_err(Error::other)?;
        Ok(Self { daemon, name })
    }
}

impl Drop for Announcement {
    fn drop(&mut self) {
        // Say goodbye, or others would keep listing this computer for a while.
        if let Ok(done) = self.daemon.unregister(&self.name) {
            let _ = done.recv_timeout(Duration::from_millis(300));
        }
        let _ = self.daemon.shutdown();
    }
}

pub struct Search {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
}

impl Search {
    pub fn new() -> Result<Self> {
        let daemon = daemon()?;
        let events = daemon
            .browse(&format!("{SERVICE}."))
            .map_err(Error::other)?;
        Ok(Self { daemon, events })
    }

    pub fn next(&self, patience: Duration) -> Option<Event> {
        let plain = |name: &str| name.trim_end_matches('.').to_string();
        match self.events.recv_timeout(patience).ok()? {
            ServiceEvent::ServiceResolved(s) => {
                let addresses: Vec<Ipv4Addr> = s.get_addresses_v4().into_iter().collect();
                Some(Event::Here(plain(&s.fullname), addresses, s.port))
            }
            ServiceEvent::ServiceRemoved(_, name) => Some(Event::Gone(plain(&name))),
            _ => None,
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}
