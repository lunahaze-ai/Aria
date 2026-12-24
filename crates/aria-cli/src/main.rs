//! Phase 0 spikes. Never shipped.
mod listen;
mod packet;
#[cfg(windows)]
mod roles;
#[cfg(windows)]
mod stream;
#[cfg(windows)]
mod win;

use std::error::Error;
use std::net::UdpSocket;

const USAGE: &str = "usage:
  aria-cli listen [seconds] [local ip]  play test tones sent by another computer
  aria-cli send <address> [seconds]     Windows: send ONLY Aria's own test tone, unencrypted
  aria-cli suite                        Windows: capture tests
  aria-cli stream-suite [tone|bursts|toggle|privacy|soak|churn]   Windows: streaming tests within this PC
  aria-cli switch-suite                 Windows: switching capture mode by role";

const PORT: u16 = 47_800;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let secs = |i: usize| args.get(i).map_or(Ok(60.0), |s| s.parse::<f64>());
    match args.first() {
        Some(&"listen") if args.len() <= 3 => {
            let ip = args.get(2).copied().unwrap_or("0.0.0.0");
            println!("listening on {ip}, UDP port {PORT}");
            listen::run(UdpSocket::bind((ip, PORT))?, secs(1)?)
        }
        #[cfg(windows)]
        Some(&"send") if (2..=3).contains(&args.len()) => {
            win::init_com()?;
            stream::send_test_tone(args[1], PORT, secs(2)?)
        }
        #[cfg(windows)]
        Some(&"stream-suite") => {
            win::init_com()?;
            stream::suite(args.get(1).copied())
        }
        #[cfg(windows)]
        Some(&"switch-suite") => {
            win::init_com()?;
            roles::suite()
        }
        // Internal roles used by the suites.
        #[cfg(windows)]
        Some(&"roles") => {
            win::init_com()?;
            roles::role(secs(1)?)
        }
        #[cfg(windows)]
        Some(&"loop") => {
            win::init_com()?;
            stream::loop_role(secs(1)?, args.get(2) == Some(&"toggle"))
        }
        #[cfg(windows)]
        Some(_) => Ok(win::run(&args)?),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}
