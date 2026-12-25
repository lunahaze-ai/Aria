//! The app without a window: prints what the window would show, and obeys typed commands.

use std::error::Error;
use std::io::BufRead;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aria_engine::engine::{Engine, Options, Stage, View};

use crate::keys::PROFILE;

const HELP: &str = "commands: hear N, mute N, volume N percent, allow N, deny N, notnow N, stop, play, forget N, pair, connect NAME, match, cancel, quit";

pub fn run(args: &[&str]) -> Result<(), Box<dyn Error>> {
    let places = args.iter().skip(2).map(|a| {
        let (name, address) = a.split_once('=').ok_or("expected name=address:port")?;
        Ok((name.to_string(), address.parse()?))
    });
    let engine = Engine::start(Options {
        profile: std::env::var(PROFILE).unwrap_or_default(),
        ip: args.first().unwrap_or(&"0.0.0.0").parse()?,
        port: args.get(1).map_or(Ok(crate::PORT), |p| p.parse())?,
        places: places.collect::<Result<_, Box<dyn Error>>>()?,
    })?;
    println!("running; {HELP}");
    let (typed, commands) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if typed.send(line).is_err() {
                break;
            }
        }
    });
    let (start, mut shown) = (Instant::now(), String::new());
    loop {
        let view = engine.view();
        let now = describe(&view);
        if now != shown {
            println!("{:.1} s: {now}", start.elapsed().as_secs_f64());
            shown = now;
        }
        match commands.recv_timeout(Duration::from_millis(200)) {
            Ok(line) if line.trim() == "quit" => break,
            Ok(line) => obey(&engine, &view, &line).unwrap_or_else(|| println!("{HELP}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // Nobody can type any more, so keep running until stopped.
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    drop(engine);
    println!("stopped");
    Ok(())
}

fn obey(engine: &Engine, view: &View, line: &str) -> Option<()> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let id = || {
        let n: usize = words.get(1)?.parse().ok()?;
        Some(view.computers.get(n.checked_sub(1)?)?.id.as_str())
    };
    match *words.first()? {
        "hear" => engine.hear(id()?, true),
        "mute" => engine.hear(id()?, false),
        "volume" => engine.set_volume(id()?, words.get(2)?.parse().ok()?, true),
        "allow" => engine.allow(id()?, true),
        "deny" => engine.allow(id()?, false),
        "notnow" => engine.not_now(id()?),
        "stop" => engine.stop_sharing(),
        "play" => engine.play_here(),
        "forget" => engine.forget(id()?),
        "pair" => engine.pair(),
        "connect" => engine.pair_with(&words[1..].join(" ")),
        "match" => engine.digits_match(),
        "cancel" => engine.stop_pairing(),
        _ => return None,
    }
    Some(())
}

fn describe(v: &View) -> String {
    let mut out = match (&v.output, v.paused) {
        (_, true) => "paused, the output has gone".into(),
        (Some(name), _) => format!("playing on {name}"),
        _ => "not playing".to_string(),
    };
    for (i, c) in v.computers.iter().enumerate() {
        out += &format!("; {} {} {:?} {}%", i + 1, c.name, c.state, c.volume);
    }
    if let Some(who) = &v.heard_by {
        out += &format!("; {} hears this computer", who.name);
    }
    for who in &v.asking {
        out += &format!("; {} asks to hear this computer", who.name);
    }
    if let Some(p) = &v.pairing {
        out += &format!("; pairing: {:?} {}", p.stage, p.name);
        if let Some(digits) = &p.digits {
            out += &format!(" {digits}");
        }
        if p.stage == Stage::Looking {
            out += &format!("found {:?}", p.found);
        }
    }
    if let Some(p) = &v.problem {
        out += &format!("; problem: {p}");
    }
    out
}
