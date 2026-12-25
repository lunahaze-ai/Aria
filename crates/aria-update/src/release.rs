//! What makes a file an update: a minisign signature by Aria's release key. The signature also
//! covers the version and the kind of computer, so nobody can pass off an older release as a
//! newer one, or one for another system.

use minisign_verify::{PublicKey, Signature};

pub type Version = [u32; 3];

const TARGET: &str = if cfg!(windows) {
    "windows-x64"
} else {
    "linux-x64"
};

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

/// The signed part of the signature that says what the file is.
pub fn comment(version: &str) -> String {
    format!("aria {version} {TARGET}")
}

/// Which version a signature claims to be for. Only `check` tells whether that is true.
pub fn claimed(signature: &str) -> Option<Version> {
    let signature = Signature::decode(signature).ok()?;
    let words = signature.trusted_comment().strip_prefix("aria ")?;
    version(words.strip_suffix(TARGET)?.strip_suffix(' ')?)
}

/// The version of `file`, if the release key signed exactly this file as that version.
pub fn check(key: &PublicKey, signature: &str, file: &[u8]) -> Option<Version> {
    let decoded = Signature::decode(signature).ok()?;
    key.verify(file, &decoded, false).ok()?;
    claimed(signature)
}
