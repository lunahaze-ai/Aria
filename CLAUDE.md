# Aria

Tray utility that lets one pair of headphones play the sound of two or more computers on the same network.

**Platforms:** Windows 11, Windows 10 and Linux. macOS was dropped on 2026-12-24.
**Status:** Phase 3 (popover) has begun on Windows 11, by the user's decision. Phase 1's gate is not met (dropouts on Wi-Fi, no full one-hour run), and Phase 0 is still unproven on a real Linux computer and Windows 10.

## Commands

```powershell
cargo clippy --all-targets
cargo test                                               # includes 8 simulated hours, about 1 min
cargo build --release                                          # standalone target/release/aria-cli.exe
npm ci --prefix app                                      # once, for the app; needs Node
cargo build --release -p aria                            # the tray app, target/release/aria.exe
node tests/window.mjs                                    # clicks through the app, about 30 s; your own Aria may keep running
node tests/update.mjs                                    # updates a copy of the app from a local server, about 40 s; its first lines say what to build
cargo test -p aria-update -- --ignored                   # reads from the real GitHub
node app/icons/draw.mjs                                  # redraws all icons from app/icons/mark.svg; needs Edge
cargo run --release -p aria-cli -- suite                 # Windows capture tests, about 35 s
cargo run --release -p aria-cli -- stream-suite          # streaming within one PC, about 65 s
cargo run --release -p aria-cli -- stream-suite toggle   # only the test that starts and stops listening
cargo run --release -p aria-cli -- stream-suite soak     # one minute through the real send/listen commands
cargo run --release -p aria-cli -- stream-suite churn    # capture gaps when other apps start and stop
cargo run --release -p aria-cli -- stream-suite settled  # delay once the buffer has settled, about 1 min
cargo run --release -p aria-cli -- stream-suite mix      # two senders at once, about 12 s
cargo run --release -p aria-cli -- stream-suite share    # sharing all sound, within this PC; keep other apps silent
cargo run --release -p aria-cli -- stream-suite both     # sharing and listening at once: no echo, 30 s; keep other apps silent
cargo run --release -p aria-cli -- stream-suite app      # the app's engine without a window, 14 s; keep other apps silent
cargo run --release -p aria-cli -- stream-suite pair     # two engines pick each other at once, 15 s, silent
cargo run --release -p aria-cli -- stream-suite idle     # sharing silence: packets and processor load, 25 s
cargo run --release -p aria-cli -- switch-suite          # switching capture mode by role, about 10 s
```

Between two computers (Windows for now). Pair once, then listen on one and send from the other:

```powershell
aria-cli pair                 # on the listener; then `aria-cli pair <its name or address>` on the other
aria-cli listen 60
aria-cli send <listener name or address> 60
aria-cli share <listener name or address>       # everything this computer plays, after a yes
aria-cli both <other computer>                  # share and listen at once; run it on both
aria-cli run                                    # everything the app does, without a window
aria-cli find                 # computers that are listening or pairing now
aria-cli listen 3600 0.0.0.0 target/times.txt   # also save when each packet arrived
aria-cli replay target/times.txt                # try the current buffer on those times
```

On Linux (needs PipeWire, WirePlumber and their tools; nothing to compile):

```bash
python3 spikes/linux/pipewire_test.py --self-check   # measuring code only
python3 spikes/linux/pipewire_test.py                # changes the default output for about 30 s, then restores it
```

All of these play quiet test sounds. Run them one at a time: they share the audio device.

`suite` briefly mutes the default output and sets its volume to 0, then restores both.
If it is force-killed midway, check the Windows volume by hand.

## Releasing

Only when the user asks. The key is made once, by the user, who chooses its password:

```powershell
cargo run -p aria-update --example release -- key        # secret in ~/.aria/release.key, public in app/update.pub
```

For each release: raise `version` in `app/Cargo.toml`, build into its own folder without the names of this computer's folders, and test that file:

```powershell
cargo build --release --target-dir target/publish --config "target.x86_64-pc-windows-msvc.rustflags=['--remap-path-prefix=$HOME=home']" -p aria -p aria-cli
$env:ARIA_BUILT = 'target/publish/release'; node tests/window.mjs
```

Then the user signs it (asks for the password), and both files are published under the tag `v<version>`:

```powershell
cargo run -p aria-update --example release -- sign target/publish/release/aria.exe
cargo run -p aria-update --example release -- check target/publish/release/aria.exe
gh release create v0.1.0 target/publish/release/aria.exe target/publish/release/aria.exe.minisig
```

Never release a build with the feature `test-updates`, never read or copy the secret key, and never lose it: installed copies accept no other.

## Conventions

- Between two computers sound goes one way; the newest listener wins. The popover shows nothing the user can see already, and never moves or asks without need.
- Updates install only on the user's click. Nothing is installed that the release key has not signed.

- `crates/aria-core` makes no OS calls, so everything in it can be simulated.
- `crates/aria-engine` holds what the app does, `crates/aria-platform` capture, playback, keys and discovery, `crates/aria-update` updates. `app/` only shows it. All wording is in `app/ui/strings.ts` and `app/src/tray.rs`.
- Playback must never move to another output because the old one disappeared. Do not use cpal's default device directly; see `player.rs`.
- `crates/aria-net` holds the protocol. Do not invent cryptography, and never log keys or pairing digits.
- There is no unencrypted mode; do not add one. `send` captures only its test-tone child process. Only `share`, `both` and the app's engine may capture everything, and only after a yes on that computer. Tests that capture everything stay on 127.0.0.1.
- `share` and `listen` must never run at once as separate programs, or sound echoes. Keep the lock in `aria_engine::lock`. All sharing goes through `aria_platform::capture::capture`.
- On Windows, do not add libraries that use `mio` or `tokio` networking: they crash where a VPN has hooked Winsock. See `DECISIONS.md`.
- Names found on the network are untrusted; only the stored key says who a computer is.
- Tests that need stored keys use their own `ARIA_PROFILE` and erase it. Never touch the user's own keys.
- One pairing attempt each time the user starts it, incoming or outgoing: everything goes through `pairing::Door`. After `aria_net::Error::Interrupted`, pairing must stay off until the user starts it again. `engine::View` holds the digits, so never log it.
- Windows capture: ordinary loopback when only sending, exclude mode when also listening. Never play remote sound until `Role::may_play` is true.
- Audio callbacks must not allocate, lock, log, do I/O or wait. Playback follows this, and debug builds stop on an allocation. The Windows capture thread does not follow it yet.
- Never report a test as passed unless it was seen to pass. Ask the user to run anything needing a second computer or a human ear.
- Record each design choice in `DECISIONS.md` with its reason and evidence.
- Windows process loopback excludes a whole process *tree*. A test tone must not be a child of the capturing process.
