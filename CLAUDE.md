# Aria

Tray utility that lets one pair of headphones play the sound of two or more computers on the same network.

**Platforms:** Windows 11, Windows 10 and Linux. macOS was dropped on 2026-12-24.
**Status:** Phase 0 (prove the risky parts, CLI only). Do not build UI before Phase 0 passes.

## Commands

```powershell
cargo clippy --all-targets
cargo test
cargo build --release                                          # standalone target/release/aria-cli.exe
cargo run --release -p aria-cli -- suite                 # Windows capture tests, about 35 s
cargo run --release -p aria-cli -- stream-suite          # streaming within one PC, about 50 s
cargo run --release -p aria-cli -- stream-suite toggle   # only the test that starts and stops listening
cargo run --release -p aria-cli -- stream-suite soak     # one minute through the real send/listen commands
cargo run --release -p aria-cli -- stream-suite churn    # capture gaps when other apps start and stop
cargo run --release -p aria-cli -- switch-suite          # switching capture mode by role, about 10 s
```

On Linux (needs PipeWire, WirePlumber and their tools; nothing to compile):

```bash
python3 spikes/linux/pipewire_test.py --self-check   # measuring code only
python3 spikes/linux/pipewire_test.py                # changes the default output for about 30 s, then restores it
```

All of these play quiet test sounds. Run them one at a time: they share the audio device.

`suite` briefly mutes the default output and sets its volume to 0, then restores both.
If it is force-killed midway, check the Windows volume by hand.

## Conventions

- Plain UDP must never carry the user's own sound off this PC: `send` captures only its test-tone child process. Capturing everything is allowed over 127.0.0.1 only.
- Windows capture: ordinary loopback when only sending, exclude mode when also listening. Never play remote sound until `Role::may_play` is true.
- Audio callbacks must not allocate, lock, log, do I/O or wait. (The Phase 0 spike does not follow this yet.)
- Never report a test as passed unless it was seen to pass. Ask the user to run anything needing a second computer or a human ear.
- Record each design choice in `DECISIONS.md` with its reason and evidence.
- Windows process loopback excludes a whole process *tree*. A test tone must not be a child of the capturing process.
