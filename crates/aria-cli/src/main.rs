//! Aria from the command line, and its tests with real sound.
#[cfg(debug_assertions)]
#[global_allocator]
static GUARD: aria_core::realtime::Guard = aria_core::realtime::Guard;

mod keys;
mod listen;
#[cfg(windows)]
mod roles;
#[cfg(windows)]
mod run;
#[cfg(windows)]
mod share;
#[cfg(windows)]
mod stream;
#[cfg(windows)]
mod win;

use std::error::Error;
use std::sync::Arc;

use aria_net::link::Server;

const USAGE: &str = "usage:
  aria-cli find                         list computers that are listening or pairing now
  aria-cli pair [name or address]       pair two computers: run it on one, then with its name on the other
  aria-cli paired                       list paired computers
  aria-cli forget <number>              unpair one
  aria-cli listen [seconds] [local ip] [file]
                                        play the sound of up to four paired computers,
                                        and save when each packet arrived
  aria-cli replay <file>                try the playback buffer on saved arrival times
  aria-cli share <name or address> [seconds]   Windows: share ALL sound of this computer, after a yes
  aria-cli both <name or address> [seconds] [local ip]   Windows: share as above, and listen at the same time
  aria-cli run [local ip] [port] [name=address:port]...   Windows: everything the app does, without a window
  aria-cli send <name or address> [seconds] [high]   Windows: send only Aria's own test tone to a paired computer
  aria-cli suite                        Windows: capture tests
  aria-cli stream-suite [tone|bursts|toggle|privacy|soak|churn|settled|mix|share|both|app|pair|idle]   Windows: streaming tests within this PC
  aria-cli switch-suite                 Windows: switching capture mode by role";

const PORT: u16 = 47_800;

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let secs = |i: usize| args.get(i).map_or(Ok(60.0), |s| s.parse::<f64>());
    match args.first() {
        Some(&"pair") if args.len() <= 2 => keys::pair(args.get(1).copied()),
        Some(&"find") if args.len() == 1 => keys::find(),
        Some(&"paired") => keys::list(),
        Some(&"forget") if args.len() == 2 => keys::forget(args[1]),
        Some(&"replay") if args.len() == 2 => listen::replay(args[1]),
        Some(&"listen") if args.len() <= 4 => {
            let ip = args.get(2).copied().unwrap_or("0.0.0.0");
            #[cfg(windows)]
            let _claim = aria_engine::lock::claim(false)?;
            println!("listening on {ip}, TCP and UDP port {PORT}");
            let identity = Arc::new(keys::store()?.identity()?);
            let server = Server::open(ip.parse()?, PORT, identity, keys::is_paired)?;
            // Only when others can reach it.
            let _announcement = (ip == "0.0.0.0").then(keys::announce);
            listen::run(server, secs(1)?, args.get(3).copied(), keys::name_of)
        }
        #[cfg(windows)]
        Some(&"share") if (2..=3).contains(&args.len()) => {
            win::init_com()?;
            let secs = args.get(2).map(|s| s.parse()).transpose()?;
            share::run(args[1], secs)
        }
        #[cfg(windows)]
        Some(&"both") if (2..=4).contains(&args.len()) => {
            win::init_com()?;
            let secs = args.get(2).map(|s| s.parse()).transpose()?;
            share::both(args[1], secs, args.get(3).unwrap_or(&"0.0.0.0"))
        }
        #[cfg(windows)]
        Some(&"run") => run::run(&args[1..]),
        #[cfg(windows)]
        Some(&"send") if (2..=4).contains(&args.len()) => {
            win::init_com()?;
            stream::send_test_tone(args[1], secs(2)?, args.get(3) == Some(&"high"))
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
        Some(&"peer") => stream::peer(),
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
