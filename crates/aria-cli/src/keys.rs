//! Pairing from the command line, and looking up who is paired.

use std::error::Error;
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::time::Duration;

use aria_net::PublicKey;
use aria_net::pairing::{self, EXPIRY, Pending};
use aria_platform::discover::{self, Announcement, same_name};
use aria_platform::store::{Paired, Store};

use crate::PORT;

const LOOK: Duration = Duration::from_secs(4);

/// Selects another set of keys, so that tests never touch the user's own.
pub const PROFILE: &str = "ARIA_PROFILE";

pub fn store() -> Result<Store, Box<dyn Error>> {
    Ok(Store::open(&std::env::var(PROFILE).unwrap_or_default())?)
}

/// Whether a key is paired right now. If the store fails, nobody is.
pub fn is_paired(key: &PublicKey) -> bool {
    let all = store().ok().and_then(|s| s.paired().ok());
    all.is_some_and(|all| all.iter().any(|p| p.key == *key))
}

pub fn name_of(key: &PublicKey) -> String {
    let all = store().ok().and_then(|s| s.paired().ok());
    all.and_then(|all| all.into_iter().find(|p| p.key == *key))
        .map_or("an unknown computer".into(), |p| p.name)
}

/// Where a computer may be: an address as typed, or everything announced under that name.
pub fn locate(who: &str) -> Result<Vec<SocketAddr>, Box<dyn Error>> {
    if let Ok(ip) = who.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, PORT)]);
    }
    let found = discover::find(LOOK, |f| same_name(&f.name, who))?;
    let mut places: Vec<_> = found
        .into_iter()
        .filter(|f| same_name(&f.name, who))
        .flat_map(|f| f.addresses)
        .collect();
    if places.is_empty() {
        places.extend((who, PORT).to_socket_addrs().into_iter().flatten());
    }
    if places.is_empty() {
        return Err(format!(
            "could not find {who}. Is it listening or pairing? Some networks block this; \
             its address works too"
        )
        .into());
    }
    Ok(places)
}

/// The keys that may answer for `who`: any paired computer for an address, only the ones of
/// that name for a name. A computer announcing someone else's name does not have their key.
pub fn may_answer(
    who: &str,
) -> Result<impl Fn(&PublicKey) -> bool + Clone + Send + Sync + use<>, Box<dyn Error>> {
    let by_address = who.parse::<IpAddr>().is_ok();
    let named: Vec<PublicKey> = store()?
        .paired()?
        .into_iter()
        .filter(|p| same_name(&p.name, who))
        .map(|p| p.key)
        .collect();
    if !by_address && named.is_empty() {
        return Err(format!("{who} is not paired; see `aria-cli paired`").into());
    }
    Ok(move |key: &PublicKey| is_paired(key) && (by_address || named.contains(key)))
}

/// Lists the computers that are listening or pairing now.
pub fn find() -> Result<(), Box<dyn Error>> {
    let found = discover::find(LOOK, |_| false)?;
    if found.is_empty() {
        println!("found no computers that are listening or pairing");
    }
    let paired = store()?.paired()?;
    for f in found {
        let known = paired.iter().any(|p| same_name(&f.name, &p.name));
        let ip = f.addresses[0].ip();
        println!("{}  {ip}{}", f.name, if known { "  (paired)" } else { "" });
    }
    Ok(())
}

/// Lets others find this computer. Everything also works without, by address.
pub fn announce() -> Option<Announcement> {
    Announcement::new(&own_name(), PORT)
        .inspect_err(|e| eprintln!("others can reach this computer only by address: {e}"))
        .ok()
}

fn own_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/proc/sys/kernel/hostname"))
        .unwrap_or_default()
}

/// Pairs with the computer at `address`, or waits for one to call.
pub fn pair(address: Option<&str>) -> Result<(), Box<dyn Error>> {
    let store = store()?;
    let identity = store.identity()?;
    let pending = match address {
        Some(a) => {
            let mut stream = Err(std::io::ErrorKind::NotFound.into());
            println!("looking for {a}");
            for place in locate(a)? {
                stream = TcpStream::connect_timeout(&place, Duration::from_secs(5));
                if stream.is_ok() {
                    break;
                }
            }
            let stream = stream.map_err(|e| {
                format!("could not reach {a}: {e}. Run `aria-cli pair` there first")
            })?;
            pairing::request(stream, &identity, &own_name(), EXPIRY)?
        }
        None => {
            println!("waiting 2 minutes for the other computer. There, run:");
            println!("  aria-cli pair \"{}\"", own_name().trim());
            let listener = TcpListener::bind(("0.0.0.0", PORT))?;
            let _announcement = announce();
            pairing::wait(&listener, &identity, &own_name(), Duration::from_secs(120))?
        }
    };
    let name = match pending.name() {
        "" => "unnamed computer".to_string(),
        name => name.to_string(),
    };
    let key = ask(pending, &name)?;
    store.remember(Paired {
        key,
        name: name.clone(),
    })?;
    println!("paired with {name}");
    Ok(())
}

/// Anything but a clear yes is a no.
pub fn yes(question: &str) -> Result<bool, Box<dyn Error>> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn ask(pending: Pending, name: &str) -> Result<PublicKey, Box<dyn Error>> {
    let (left, right) = pending.digits().split_at(3);
    println!("\n  {name}   {left} {right}\n");
    let yes = yes("Does the other computer show the same number? You have 60 seconds. [yes/no] ")?;
    if yes {
        println!("waiting for the answer on the other computer");
    }
    Ok(pending.answer(yes)?)
}

pub fn list() -> Result<(), Box<dyn Error>> {
    let all = store()?.paired()?;
    if all.is_empty() {
        println!("no paired computers");
    }
    for (i, p) in all.iter().enumerate() {
        println!("{}  {}", i + 1, p.name);
    }
    Ok(())
}

pub fn forget(number: &str) -> Result<(), Box<dyn Error>> {
    let store = store()?;
    let all = store.paired()?;
    let found = number
        .parse::<usize>()
        .ok()
        .and_then(|n| all.get(n.checked_sub(1)?))
        .ok_or("no such number; see `aria-cli paired`")?;
    store.forget(&found.key)?;
    println!(
        "forgot {}. If it is connected now, restart listening or sending to cut it off",
        found.name
    );
    Ok(())
}
