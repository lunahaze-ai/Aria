//! What GitHub says about the latest release: its version and the fingerprint of Aria's file.
//! Whoever can publish releases on GitHub decides what an update is; there is no key of our own.

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub type Version = [u32; 3];

/// Aria's file in every release.
pub const FILE: &str = "aria.exe";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// SHA-256 of the file, in small hexadecimal digits.
    pub fingerprint: String,
}

pub fn version(s: &str) -> Option<Version> {
    let mut parts = s.split('.').map(|p| {
        let plain = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| p.parse().ok()).flatten()
    });
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

pub fn text([a, b, c]: Version) -> String {
    format!("{a}.{b}.{c}")
}

impl Release {
    /// From GitHub's answer about the latest release.
    pub fn from_github(answer: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Answer {
            tag_name: String,
            assets: Vec<Asset>,
        }
        #[derive(Deserialize)]
        struct Asset {
            name: String,
            digest: Option<String>,
        }
        let answer: Answer = serde_json::from_slice(answer).ok()?;
        let file = answer.assets.into_iter().find(|a| a.name == FILE)?;
        let digest = file.digest?;
        Self::new(
            answer.tag_name.strip_prefix('v')?,
            digest.strip_prefix("sha256:")?,
        )
    }

    /// From the note kept beside a download.
    pub fn from_note(note: &str) -> Option<Self> {
        let (version, fingerprint) = note.split_once(' ')?;
        Self::new(version, fingerprint)
    }

    pub fn note(&self) -> String {
        format!("{} {}", text(self.version), self.fingerprint)
    }

    fn new(v: &str, fingerprint: &str) -> Option<Self> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        let whole = fingerprint.len() == 64 && fingerprint.bytes().all(hex);
        whole.then_some(Self {
            version: version(v)?,
            fingerprint: fingerprint.into(),
        })
    }

    /// Whether `file` arrived whole and unchanged.
    pub fn is(&self, file: &[u8]) -> bool {
        let hex = |b: &u8| format!("{b:02x}");
        let found: String = Sha256::digest(file).iter().map(hex).collect();
        found == self.fingerprint
    }
}
