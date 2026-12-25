//! For whoever publishes Aria. `key` once makes the release key; `sign` signs a build; `check`
//! looks at a signed build the way installed copies will.
//!
//!   cargo run -p aria-update --example release -- key
//!   cargo run -p aria-update --example release -- sign target/publish/release/aria.exe
//!   cargo run -p aria-update --example release -- check target/publish/release/aria.exe
//!
//! The secret half is protected by a password and stays outside the project. Whoever has both can
//! install programs on every computer that runs Aria; without them no update can be published.

use std::error::Error;
use std::fs::{self, File};
use std::path::PathBuf;

use minisign::{KeyAlgorithm, KeyPair, SecretKeyBox};

#[path = "../src/release.rs"]
#[allow(dead_code)]
mod release;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let home = std::env::home_dir().ok_or("no home folder")?;
    let secret = home.join(".aria/release.key");
    match args[..] {
        ["key"] => {
            if secret.exists() {
                return Err(format!("{} exists already", secret.display()).into());
            }
            println!("Choose a password for the release key, and keep it somewhere safe.");
            let pair = KeyPair::generate_encrypted_keypair(KeyAlgorithm::Ed25519, None)?;
            fs::create_dir_all(secret.parent().expect("has a parent"))?;
            fs::write(
                &secret,
                pair.sk.to_box(Some("Aria release key"))?.to_string(),
            )?;
            fs::write(
                project.join("app/update.pub"),
                pair.pk.to_box()?.to_string(),
            )?;
            println!("Secret: {} (back it up)", secret.display());
            println!("Public: app/update.pub (belongs in the project)");
        }
        ["sign", file] => {
            let manifest = fs::read_to_string(project.join("app/Cargo.toml"))?;
            let line = manifest.lines().find_map(|l| l.strip_prefix("version = "));
            let version = line
                .ok_or("no version in app/Cargo.toml")?
                .trim_matches('"');
            let key = SecretKeyBox::from_string(&fs::read_to_string(&secret)?)?;
            sign(&key.into_secret_key(None)?, file, version)?;
            println!("Signed as {version}: {file}.minisig");
        }
        ["check", file] => {
            let public = fs::read_to_string(project.join("app/update.pub"))?;
            let key = minisign_verify::PublicKey::decode(&public)?;
            let signature = fs::read_to_string(format!("{file}.minisig"))?;
            let version = release::check(&key, &signature, &fs::read(file)?)
                .ok_or("installed copies would refuse this file")?;
            println!("Installed copies accept this as {}", release::text(version));
        }
        // For tests/update.mjs: a throwaway key that is never written down.
        ["test", file, version] => {
            let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)?;
            sign(&pair.sk, file, version)?;
            print!("{}", pair.pk.to_box()?);
        }
        _ => return Err("use: key | sign FILE | check FILE".into()),
    }
    Ok(())
}

fn sign(key: &minisign::SecretKey, file: &str, version: &str) -> Result<(), Box<dyn Error>> {
    release::version(version).ok_or("versions look like 1.2.3")?;
    let comment = release::comment(version);
    let signed = minisign::sign(None, key, File::open(file)?, Some(&comment), None)?;
    fs::write(format!("{file}.minisig"), signed.to_string())?;
    Ok(())
}
