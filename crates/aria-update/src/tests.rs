use std::io::Cursor;

use minisign::{KeyAlgorithm, KeyPair};

use super::*;

fn keys() -> (KeyPair, PublicKey) {
    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
    let key = PublicKey::decode(&pair.pk.to_box().unwrap().to_string()).unwrap();
    (pair, key)
}

fn sign(pair: &KeyPair, file: &[u8], comment: &str) -> String {
    let signed = minisign::sign(
        Some(&pair.pk),
        &pair.sk,
        Cursor::new(file),
        Some(comment),
        None,
    );
    signed.unwrap().to_string()
}

#[test]
fn only_plain_versions_count() {
    assert_eq!(release::version("0.12.3"), Some([0, 12, 3]));
    for bad in [
        "",
        "1.2",
        "1.2.3.4",
        "1.2.-3",
        "1.+2.3",
        "1.2.3/..",
        "v1.2.3",
        "1.2.99999999999",
    ] {
        assert_eq!(release::version(bad), None, "{bad}");
    }
    assert!(release::version("0.10.0") > release::version("0.9.9"));
}

#[test]
fn only_the_release_key_makes_an_update() {
    let (pair, key) = keys();
    let good = sign(&pair, b"new", &release::comment("0.2.0"));
    assert_eq!(release::check(&key, &good, b"new"), Some([0, 2, 0]));
    assert_eq!(release::check(&key, &good, b"changed"), None);
    // An old release dressed up as a newer one.
    let raised = good.replace("aria 0.2.0", "aria 9.2.0");
    assert_eq!(release::claimed(&raised), Some([9, 2, 0]));
    assert_eq!(release::check(&key, &raised, b"new"), None);
    let other = sign(&keys().0, b"new", &release::comment("0.2.0"));
    assert_eq!(release::check(&key, &other, b"new"), None);
    for comment in [
        "aria 0.2.0 other-x64",
        "aria 0.2.0",
        "",
        "0.2.0 windows-x64",
    ] {
        assert_eq!(
            release::check(&key, &sign(&pair, b"new", comment), b"new"),
            None,
            "{comment}"
        );
    }
}

#[test]
fn damaged_signatures_do_no_harm() {
    let good = sign(&keys().0, b"new", &release::comment("0.2.0"));
    for i in 0..good.len() {
        let _ = release::claimed(&good[..i]);
        let mut bytes = good.clone().into_bytes();
        for b in [0, b'\n', b'=', 0x7f] {
            bytes[i] = b;
            let _ = release::claimed(&String::from_utf8_lossy(&bytes));
        }
    }
}

#[test]
fn replacing_keeps_a_way_back() {
    let folder = std::env::temp_dir().join(format!("aria-update-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let files = Files {
        folder: folder.join("download"),
        exe: folder.join("aria.exe"),
    };
    fs::write(&files.exe, "one").unwrap();
    files.replace(b"two").unwrap();
    assert_eq!(fs::read(&files.exe).unwrap(), b"two");
    assert_eq!(fs::read(files.old()).unwrap(), b"one");
    // The way back is taken: something that cannot be removed is in the way.
    fs::remove_file(files.old()).unwrap();
    fs::create_dir(files.old()).unwrap();
    assert!(files.replace(b"three").is_err());
    assert_eq!(fs::read(&files.exe).unwrap(), b"two");
    assert!(!files.exe.with_extension("new.exe").exists());
    fs::remove_dir_all(folder).unwrap();
}

/// `cargo test -p aria-update -- --ignored`: needs the internet.
#[cfg(windows)]
#[test]
#[ignore = "needs the internet"]
fn github_answers() {
    let releases = "https://github.com/lunahaze-ai/Aria/releases";
    let missing = get(
        &format!("{releases}/download/v0.0.0/none"),
        9,
        |_, _| Ok(()),
    );
    assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);
    // Someone else's release: a redirect to another server, and a signature to read.
    let url =
        "https://github.com/jedisct1/minisign/releases/download/0.11/minisign-0.11.tar.gz.minisig";
    let mut bytes = Vec::new();
    get(url, 4096, |piece, _| {
        bytes.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    assert!(bytes.starts_with(b"untrusted comment"));
    let tight = get(url, 10, |_, _| Ok(()));
    assert_eq!(tight.unwrap_err().kind(), ErrorKind::FileTooLarge);
}
