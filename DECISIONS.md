# Decisions

## 2026-12-24: Platforms are Windows 10/11 and Linux

**Choice:** drop macOS and move Linux into v1.
**Reason:** the user's decision.

## 2026-12-24: Rust

**Choice:** Rust core, version pinned in `rust-toolchain.toml`.
**Reason:** no garbage-collection pauses in audio code, direct access to OS audio APIs, one codebase for both systems, memory safety when parsing network data.

## 2026-12-24: Windows capture uses process loopback, excluding Aria itself

**Choice:** `ActivateAudioInterfaceAsync` with `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`.

**Evidence:** `cargo run -p aria-cli -- suite` on Windows 11 build 26300, with a USB audio device whose volume and mute are in hardware (support mask 0x3). Another app played 440 Hz and Aria played 1 kHz, both at -40 dBFS. -200 dB is the measurement floor, meaning digital silence.

| Case | Other app | Aria's own |
|---|---|---|
| Exclude self | -40.0 dB | -200 dB |
| Control: exclude the other app instead | -200 dB | -40.0 dB |
| Exclude self, output muted | -40.0 dB | -200 dB |
| Exclude self, output volume 0 | -40.0 dB | -200 dB |
| Exclude self, other app muted in the Windows mixer | -200 dB | -200 dB |
| Ordinary loopback | -40.0 dB | -40.0 dB |
| Ordinary loopback, output muted | -40.0 dB | -40.0 dB |

**Findings**
- Self-exclusion works. The control shows Aria's tone would have been detected if it had leaked.
- Muting the output, or setting its volume to 0, leaves the capture at full level.
- Muting other apps one by one in the mixer is not an alternative: it silences the capture too.
- Ordinary loopback includes Aria's own sound, so a computer using it must not listen and send at once.

**Not tested**
- Outputs with software mute (HDMI, Bluetooth, laptop speakers). They may behave differently.
- Windows 10, and whether process exclusion works there despite the documented minimum of build 20348.
- Whether anything is audible while muted (needs a human ear).

## Open: "Also play sound here: off" while the same Windows PC is listening

Muting the output also mutes the remote sound Aria plays through it. Muting per app is ruled out above.
**Proposal:** while a Windows PC is itself listening, do not mute its output; show "Also play sound here" as on and unavailable. Needs the user's decision.

## Open: network hook on the development PC

`rustup` 1.29.3 crashed (segmentation fault) while opening a connection with its default and native-tls backends, but worked with its curl backend. Astrill VPN installs a Winsock hook (`ASProxy64.dll`) here, which is a suspect, not a confirmed cause. Check this before choosing Aria's network library, since users may have similar VPNs.

## 2026-12-24: Streaming works within one PC

**Evidence:** `stream-suite` on the Windows 11 PC above. One process captured, sent over UDP on 127.0.0.1, received and played.

| Measure | Result |
|---|---|
| Streamed copy level | -40.0 dB, same as the source |
| One minute through the real `send` and `listen` commands, twice | no gaps, no lost packets |
| Echo of Aria's own playback | none (0.0000) |
| Another app's sound leaking into `send` | none (-126 dB while it played at -40 dB) |
| Added delay | 83 ms, sometimes 93 ms |

The delay is measured digitally, from the original to the copy on the same output, with a fixed 30 ms buffer. It excludes any real network and is already above the 60 ms target. Reducing it is Phase 1 work.

**Also learned**
- Audio threads need Windows' audio priority. With it on the capture thread, the longest wait between packets was about 11 ms in most short runs (up to 27 ms in others), against up to 31 ms before. `cpal` needs its `realtime` feature for this.
- Unexplained, seen once each: 28 packets lost on 127.0.0.1, and an 8 ms gap in the output before output priority was enabled.

## 2026-12-24: The Windows capture mode follows the role

**Finding:** in exclude mode, Windows inserts 31.3 ms of silence every time any other app starts or stops playing. Reproduced at all 12 starts and stops in three runs of `stream-suite churn`. Include mode and ordinary loopback, recorded at the same moments, had no such gaps. Windows does not flag these gaps.

**Choice**
- Only sending: use ordinary loopback. No gaps, still works with the output muted, and Aria is silent so there is nothing to feed back.
- Sending and listening at once: use exclude mode, and accept or smooth over the short gaps.

**Trade-off:** ordinary loopback follows one output device, so Aria must follow changes of output. It must also switch mode before playing its first remote sound.
**Status:** approved by the user. This replaces the brief's rule that process exclusion is always on. The rule that matters is unchanged: Aria never plays remote sound unless exclude mode is already running.

**How the switch works:** the new capture runs alongside the old one, and the two are joined where their sound matches. Remote sound may start only after the switch to exclude mode, and the switch back starts only after playback has stopped.

**Evidence:** `switch-suite` played known noise from another app while Aria switched mode and played its own 1 kHz tone. In three runs (30 switches), every captured sample matched the source: nothing lost, repeated or added, and Aria's own tone was at the -200 dB floor.

**Learned:** Windows' timestamps cannot join the two modes. They disagree by 14-18 ms, differently each time. Exclude mode also delivers about 20 ms later than ordinary loopback, so the listener's buffer must absorb that at a switch.

**Not tested:** switching while the PC is silent (falls back to timestamps), an exclude-mode gap landing during the overlap (not seen so far), and a change of output device. Switching while streaming is covered below.

## 2026-12-24: First streaming between two computers

**Setup:** a second computer ran `send`; the Windows 11 development PC ran `listen 90`. Plain UDP on the home network, test tone only.

**Result**
- The user heard the tone on the listening PC, and reported it steady after the first few seconds.
- Two underruns were seen early on, at 0.76 s and 2.24 s, with the fixed 30 ms buffer.

**Not recorded:** the final `listener:` and `sender:` lines (packets, losses, later underruns), the second computer's operating system, Wi-Fi or Ethernet, and whether Astrill was on.
**Not tested:** the other direction, delay between the two computers, and runs longer than about a minute.

## 2026-12-24: Role-switching capture joined to streaming

**Setup:** `stream-suite toggle`. One process sends over 127.0.0.1 without stopping, while it starts and stops listening every 1.2 s. Another app plays known noise. Aria plays only while exclude mode is confirmed.

**Evidence:** in six runs (48 switches), every received sample matched the source. Aria's sound appeared only during the four listening periods of each run. The sender's longest pause was 11.6 ms (measured in one run), so a switch does not interrupt the stream.

**Changes this forced**
- Capture asks Windows for a 200 ms buffer. With the default, a short delay on Aria's side lost 8 ms of sound at a switch.
- The join is computed straight away instead of waiting for the slower capture, which had stalled the stream for about 70 ms.

**Still open**
- Exclude mode's 31.3 ms gaps still occur when other apps start or stop. The test lists them separately and does not count them as Aria's faults.
- The fixed 30 ms playback buffer ran out once in the six runs, for 20 ms. Phase 1's adaptive buffer should replace it.
- Finding the join runs on the capture thread. Phase 1 should move it off, to meet the real-time rules.

## Proposed: Linux capture through a virtual output

**Design:** while a Linux computer is being heard, Aria creates a virtual output and makes it the default. Apps play into it, Aria captures it, and Aria plays remote sound straight to the real output. That should give self-exclusion and local mute together, and allow sending and listening at once. "Also play sound here" links the virtual output to the real one.

**Why it should be crash-safe:** the virtual output belongs to Aria's process, so it should vanish if Aria dies and apps should return to the real output.

**Test:** `spikes/linux/pipewire_test.py`, for any distribution with PipeWire and WirePlumber. It also reports whether the desktop supports tray icons.
**Status:** the routing works in WSL (Ubuntu 26.04, PipeWire 1.6.2, WirePlumber 0.5.13). WSL has no real sound device or desktop, so a second virtual output stood in for the headphones. Still to be run on a real Linux computer before Phase 0 can pass there.

**Evidence** (440 Hz = another app, 1 kHz = Aria, both played at -40 dB)

| Check | Captured by Aria | Real output (stand-in) |
|---|---|---|
| Running app moves to the virtual output | 440 Hz at -40 dB, 1 kHz absent (-126 dB) | 440 Hz silent, 1 kHz at -40 dB |
| App started later | included at -40 dB | |
| "Also play sound here" on | 440 Hz present, 1 kHz still absent | both at -40 dB |
| Another app starts and stops three times | no gaps in 6.2 s | |
| Aria's process is killed | | the app returns, at -40 dB |

**Compared with Windows:** exclusion and local mute work together, so a Linux computer should be able to send and listen at once with its own sound muted. The 31 ms gaps seen in Windows' exclude mode did not occur.

**Known limit:** an app pinned to a specific output is not captured. That is the same mechanism that keeps Aria's own sound out.
**Not tested:** real headphones, Bluetooth, unplugging a device, real apps such as browsers, clock differences between outputs, and tray icons on a real desktop.
