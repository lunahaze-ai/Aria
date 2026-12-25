use super::*;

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

/// SHA-256 of "new".
const NEW: &str = "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437";

fn answer(tag: &str, name: &str, digest: &str) -> String {
    format!(
        r#"{{"tag_name":"{tag}","body":"{{}}","assets":[{{"name":"other","digest":null}},
        {{"name":"{name}","size":3,"digest":{digest}}}]}}"#
    )
}

#[test]
fn githubs_answer_names_version_and_fingerprint() {
    let digest = format!(r#""sha256:{NEW}""#);
    let read = |a: &str| Release::from_github(a.as_bytes());
    let good = read(&answer("v0.2.0", "aria.exe", &digest)).unwrap();
    assert_eq!(good.version, [0, 2, 0]);
    assert!(good.is(b"new") && !good.is(b"changed") && !good.is(b""));
    assert_eq!(Release::from_note(&good.note()), Some(good));
    for bad in [
        answer("0.2.0", "aria.exe", &digest),
        answer("v0.2", "aria.exe", &digest),
        answer("v0.2.0/..", "aria.exe", &digest),
        answer("v0.2.0", "aria.zip", &digest),
        answer("v0.2.0", "aria.exe", "null"),
        answer("v0.2.0", "aria.exe", r#""sha256:""#),
        answer("v0.2.0", "aria.exe", &format!(r#""md5:{NEW}""#)),
        "{}".into(),
        String::new(),
    ] {
        assert_eq!(read(&bad), None, "{bad}");
    }
}

#[test]
fn damaged_answers_do_no_harm() {
    let good = answer("v0.2.0", "aria.exe", &format!(r#""sha256:{NEW}""#));
    for i in 0..good.len() {
        let _ = Release::from_github(&good.as_bytes()[..i]);
        let mut bytes = good.clone().into_bytes();
        for b in [0, b'"', b'{', 0xff] {
            bytes[i] = b;
            let _ = Release::from_github(&bytes);
            let _ = Release::from_note(&String::from_utf8_lossy(&bytes));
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
    // Aria's own latest release: described by one server, then downloaded from another.
    let mut bytes = Vec::new();
    let latest = "https://api.github.com/repos/lunahaze-ai/Aria/releases/latest";
    get(latest, 1 << 20, |piece, _| {
        bytes.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    let release = Release::from_github(&bytes).unwrap();
    let url = format!(
        "{releases}/download/v{}/{FILE}",
        release::text(release.version)
    );
    let mut file = Vec::new();
    get(&url, MOST, |piece, _| {
        file.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    assert!(release.is(&file));
    let tight = get(&url, 10, |_, _| Ok(()));
    assert_eq!(tight.unwrap_err().kind(), ErrorKind::FileTooLarge);
}
