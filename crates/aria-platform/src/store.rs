//! This computer's key and the paired computers, in the operating system's credential store:
//! Credential Manager on Windows, the Secret Service on Linux. Never in plain files.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use aria_net::PublicKey;
use aria_net::connection::Identity;
use keyring_core::{CredentialStore, Entry};
use zeroize::Zeroizing;

/// Windows holds at most 2,560 bytes in one entry.
const MAX_PAIRED: usize = 24;

#[derive(Debug)]
pub enum Error {
    /// The credential store failed or is missing.
    Store(keyring_core::Error),
    /// What it holds is not ours or is damaged. Never replaced silently.
    Damaged,
    NoRandom,
    TooMany,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Some of the library's errors carry the stored bytes, so never print those.
            Error::Store(keyring_core::Error::PlatformFailure(e)) => {
                write!(f, "the system's credential store failed: {e}")
            }
            Error::Store(keyring_core::Error::NoStorageAccess(e)) => {
                write!(
                    f,
                    "the system's credential store is unavailable or locked: {e}"
                )
            }
            Error::Store(_) => f.write_str("the system's credential store failed"),
            Error::Damaged => f.write_str("Aria's stored keys are damaged"),
            Error::NoRandom => f.write_str("secure random numbers are unavailable"),
            Error::TooMany => write!(f, "at most {MAX_PAIRED} computers can be paired"),
        }
    }
}

impl std::error::Error for Error {}

impl From<keyring_core::Error> for Error {
    fn from(e: keyring_core::Error) -> Self {
        Error::Store(e)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Paired {
    pub key: PublicKey,
    pub name: String,
}

pub struct Store {
    store: Arc<CredentialStore>,
    service: String,
}

impl Store {
    /// `profile` is empty for the user's own keys. Tests use other names.
    pub fn open(profile: &str) -> Result<Self, Error> {
        #[cfg(windows)]
        let store = windows_native_keyring_store::Store::new()?;
        #[cfg(target_os = "linux")]
        let store = zbus_secret_service_keyring_store::Store::new()?;
        Ok(Self {
            store,
            service: match profile {
                "" => "Aria".into(),
                p => format!("Aria ({p})"),
            },
        })
    }

    fn entry(&self, what: &str) -> Result<Entry, Error> {
        // By default Windows would copy it to the user's other computers in a company network.
        #[cfg(windows)]
        let modifiers = HashMap::from([("persistence", "Local")]);
        #[cfg(not(windows))]
        let modifiers = HashMap::new();
        Ok(Entry::new_in_store_with_modifiers(
            &self.store,
            &self.service,
            what,
            &modifiers,
        )?)
    }

    fn read(&self, what: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        match self.entry(what)?.get_secret() {
            Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// This computer's permanent key, made on first use.
    pub fn identity(&self) -> Result<Identity, Error> {
        if let Some(bytes) = self.read("identity")? {
            let (private, public) = bytes.split_at_checked(32).ok_or(Error::Damaged)?;
            return Identity::from_keys(private, public).ok_or(Error::Damaged);
        }
        let new = Identity::generate().map_err(|_| Error::NoRandom)?;
        let mut bytes = Zeroizing::new([0; 64]);
        bytes[..32].copy_from_slice(&new.private()[..]);
        bytes[32..].copy_from_slice(new.public());
        self.entry("identity")?.set_secret(&bytes[..])?;
        Ok(new)
    }

    pub fn paired(&self) -> Result<Vec<Paired>, Error> {
        match self.read("paired")? {
            Some(bytes) => decode(&bytes).ok_or(Error::Damaged),
            None => Ok(Vec::new()),
        }
    }

    /// Adds a computer, or renames it if it is already there.
    pub fn remember(&self, new: Paired) -> Result<(), Error> {
        let mut all = self.paired()?;
        all.retain(|p| p.key != new.key);
        if all.len() >= MAX_PAIRED {
            return Err(Error::TooMany);
        }
        all.push(new);
        Ok(self.entry("paired")?.set_secret(&encode(&all))?)
    }

    pub fn forget(&self, key: &PublicKey) -> Result<(), Error> {
        let mut all = self.paired()?;
        all.retain(|p| p.key != *key);
        Ok(self.entry("paired")?.set_secret(&encode(&all))?)
    }

    /// Removes this profile's key and paired computers.
    pub fn erase(&self) -> Result<(), Error> {
        for what in ["identity", "paired"] {
            match self.entry(what)?.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

fn encode(all: &[Paired]) -> Vec<u8> {
    let mut out = vec![1]; // version
    for p in all {
        out.extend(p.key);
        out.push(p.name.len() as u8);
        out.extend(p.name.as_bytes());
    }
    out
}

fn decode(bytes: &[u8]) -> Option<Vec<Paired>> {
    let (1, mut rest) = bytes.split_first().map(|(v, r)| (*v, r))? else {
        return None;
    };
    let mut all = Vec::new();
    while !rest.is_empty() {
        let (key, more) = rest.split_first_chunk::<32>()?;
        let (length, more) = more.split_first()?;
        let (name, more) = more.split_at_checked(*length as usize)?;
        all.push(Paired {
            key: *key,
            name: std::str::from_utf8(name).ok()?.into(),
        });
        rest = more;
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_round_trip_and_damage() {
        let all: Vec<_> = (0..MAX_PAIRED as u8)
            .map(|i| Paired {
                key: [i; 32],
                name: "é".repeat(32),
            })
            .collect();
        let bytes = encode(&all);
        assert!(bytes.len() <= 2_560, "{}", bytes.len());
        assert_eq!(decode(&bytes).unwrap(), all);
        for n in [0, 1 + 20, bytes.len() - 1] {
            assert!(decode(&bytes[..n]).is_none());
        }
    }

    /// Uses the real credential store, under a name of its own.
    #[cfg(windows)]
    #[test]
    fn keys_survive_and_can_be_erased() {
        let open = || Store::open(&format!("unit test {}", std::process::id())).unwrap();
        let first = *open().identity().unwrap().public();
        assert_eq!(first, *open().identity().unwrap().public());
        let p = Paired {
            key: [7; 32],
            name: "Laptop".into(),
        };
        open().remember(p.clone()).unwrap();
        assert_eq!(open().paired().unwrap(), [p]);
        open().forget(&[7; 32]).unwrap();
        assert!(open().paired().unwrap().is_empty());
        let kept = open().entry("identity").unwrap().get_attributes().unwrap();
        assert_eq!(kept["persistence"], "Local");
        open().erase().unwrap();
        assert!(open().read("identity").unwrap().is_none());
    }
}
