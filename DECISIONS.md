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

## 2026-12-24: Avoid event-driven socket libraries on Windows

Astrill VPN puts a component (`ASProxy64.dll`) into every program that uses the network. On this PC, a program crashes (segmentation fault) as soon as it registers a socket with `mio` 1.2.6. A 20-line test showed it: ordinary sockets work, creating a `mio` poll works, registering a socket crashes. `tokio` networking is built on `mio`, so it would be affected too. `rustup`'s crash here may have the same cause.

**Rule:** on Windows, Aria uses ordinary blocking sockets and system services only. Check this before adding any library that opens connections, including an updater in Phase 4.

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

## 2026-12-24: Phase 1 started before Phase 0 is complete

The user chose to start Phase 1 while a real Linux computer and Windows 10 are still untested. Both must be proven before Phase 0 can pass.

## 2026-12-24: Adaptive jitter buffer and drift correction

**Choice:** one `JitterBuffer` per remote computer, in `aria-core`, which makes no OS calls. The network thread hands packets to the audio callback through an `rtrb` ring, and the callback owns the buffer.
- **Target delay:** 99th percentile of arrival jitter over 10 s, plus the largest recent request from the output device, plus 3 ms. Limited to 15-120 ms (later 200, see "The delay limit is 200 ms"). Starts at 40 ms.
- **Growing:** at once when a packet arrives later than the target allows. (Later extended, see "The buffer remembers Wi-Fi's bad moments".) **Shrinking:** after 30 s without trouble (10 s at the start), then slowly, by playing up to 300 ppm faster. During digital silence, extra delay is cut out directly.
- **Gaps:** the last 5 ms is repeated, fading to silence within 20 ms, then blended into the real sound.
- **Backlogs:** sound more than 180 ms late is skipped. Sound that piled up while nothing was playing is skipped to the target.

**Resampler:** `rubato` 5.1.1 `Async` sinc, 128-point filter, which adds 1.3 ms. Its cheaper `Slip` was tried first and rejected: at 10 kHz it made the level dip by 2.07 dB, against 0.006 dB for the sinc filter.
**Cost:** about 200 s of processor time for 8 simulated hours, or 0.7% of one core per stream on the development PC (limit 5%).

**Simulated evidence** (`cargo test`)
- 8 hours at +200 and -200 ppm: no dropouts, delay within 1.2 ms after the first 5 minutes, speed within 40 ppm of the clock difference. Run once with the real filter; the regular test uses a short filter, which gave the same figures.
- Jitter up to 100 ms, loss up to 10%, duplicates, reordering, a 5 s outage and a 5 s pause also pass.
- Any memory allocation in the buffer ends the test. The same check runs in the real audio callback in debug builds.

**Measured within one PC:** the target settled at 19.5 ms, and the delay from the original sound to Aria's copy at 83 ms. It is about 105 ms in the first seconds, while the buffer is still cautious.

**Seen once, not explained:** the sending side paused for 45 ms in one run of the debug build. The 40 ms starting buffer ran out once, for 41 ms, then grew to 67 ms. Later runs had no such pause.

**Still open**
- The 83 ms delay is above the 60 ms goal. Only about 20 ms of it is this buffer. Next suspects: exclude mode's extra 20 ms and the output device's 22 ms buffer.
- Phase 1's gate also needs a one-hour real run.

## 2026-12-24: Mixer and limiter

**Choice:** `Mixer` in `aria-core` has four fixed channels, each with its own jitter buffer and volume. They are summed in 32-bit float and pass through one limiter.
- **Fades:** 80 ms at the first sound of a sender and when listening stops. Volume changes move at the same rate. No command or UI sets the volume yet.
- **Limiter:** looks 2 ms ahead, which delays all sound by 2 ms. Its ceiling is 0.98 of full scale, so one computer playing alone is almost never touched. Below the ceiling the sound passes bit for bit. The gain recovers with a time constant of 100 ms.
- **Senders:** `listen` accepts up to four. A fifth is refused until a channel has had no packets for 2 s.

**Simulated evidence** (`cargo test`)
- Four full-volume senders never pass the ceiling. Neither does a jump to four times full scale from one sample to the next, or a single click.
- A silent sender that loses packets, starts late and leaves does not change one bit of another sender's sound.
- Fades and volume changes make no clicks, a channel can pass to a new sender, and nothing allocates memory.
- Mixing four senders for 10 s took 0.31 s of processor time, about 0.8% of a core per sender.

**Measured within one PC** (`stream-suite mix`, three runs): two real senders were both heard at -40.0 dB. The first stayed at -40.0 dB with no gaps while the second joined and left.

**Found by a test:** the limiter's recovery stalled just short of full level because of rounding, so it would never have switched off. Fixed.

**Not tested:** the limiter on real loud sound (test sounds are quiet on purpose), more than two real senders, and senders on other computers.
**Known:** an underrun is counted when a sender stops, because nothing announces the end of a stream yet.

## 2026-12-24: Phase 1's gate is not met; Phase 2 started by the user's decision

**Real run between two computers:** the other computer (Wi-Fi) sent the test tone to the development PC (cable). It was meant to last an hour, but the log ends after about 4 minutes of sound.
- **6 dropouts**, against a limit of 1 an hour. Four came in the first 25 s. Two more came about 150 s in, after the buffer had shrunk from 82 to about 50 ms.
- No packets were covered or skipped. The buffer's delay moved between 46 and 95 ms.
- The user heard the tone as steady and noticed no pitch changes.

**Cause of the later dropouts:** 30 s after a late packet the target delay falls within seconds, so the next Wi-Fi delay finds no margin. The buffer is behaving as designed; the design forgets too soon.

**Decision:** the user chose to start Phase 2 anyway.

**Still to do for the gate**
- Repeat the full hour, with the buffer changes under "The buffer remembers Wi-Fi's bad moments". Clock drift between two real computers is not proven until then.

## 2026-12-24: Secure connection

**Status:** the protocol is in `crates/aria-net`, and `send` and `listen` use it. The unencrypted mode is gone. See "Encrypted links in use" below.

**Control connection:** TCP with Noise `XX_25519_ChaChaPoly_BLAKE2s`, from `snow` 0.10.3. Each computer has one permanent key. A paired computer is recognised by that key, and anyone else is refused.

**Pairing:** both screens show six digits, valid for 60 s, and both people must confirm. This changes the brief, which had only one side confirm. The digits come from the handshake and two random numbers. The caller commits to its number before seeing the other's, as in Bluetooth numeric comparison. Without that, someone in the middle could try values until the digits matched.

**Audio packets:** ChaCha20-Poly1305 with a new random key for every stream, sent over the control connection. The sequence number is the nonce and the header is authenticated. A packet is 998 bytes. Each is accepted once, and only within 1,024 packets (5 s) of the newest.
`chacha20poly1305` is used directly here, so the key, the nonce and the authenticated header are all explicit. `snow` could do it too.

**Evidence** (`cargo test -p aria-net`)
- With someone in the middle, the digits differed in all 100 tries. Passing the pairing messages through unchanged is rejected.
- Changing any byte the caller sends on the control connection is noticed. So is changing any bit of an audio packet.
- Replayed, forged, too old and wrongly sized packets are refused, and do not disturb the real stream.
- 1,500 junk connections, 500,000 junk messages and 50,000 junk audio packets caused no crash.
- Encrypting and decrypting one stream takes 0.09% of a core.

## 2026-12-24: Encrypted links in use, unencrypted mode removed

**Choice**
- The computer that is heard calls the listener, so only the listener needs an open port: 47800, TCP for control and UDP for audio.
- Each side shows every second that it is still there. After 10 s of silence the link counts as lost, and the sender tries again after 0.5 s, then less often, up to every 10 s. Every new link gets a new audio key.
- Running `send` is the permission to be heard. Being paired is not enough to hear anyone.
- `send` still captures only Aria's own test tone, although the link is now encrypted. Sending real sound needs a proper way to choose and see what is shared.

**Keys** are in Windows Credential Manager, or the Secret Service on Linux, through the `keyring-core` 1.1.0 family. The all-in-one `keyring` crate was an alpha version. Entries are marked for this computer only, because by default Windows may copy them to a user's other computers on a company network. Damaged keys are reported, never silently replaced.

**Weakness found and fixed:** after the random numbers are exchanged, the caller can work out the digits before anyone sees them. By hanging up and calling again, an attacker could have kept trying until the digits matched. Now any failure after that point ends pairing until the user starts it again. A stranger on the network can therefore interrupt pairing, but not get a second guess.

**Evidence**
- `cargo test`: five computers call and the fifth is turned away; strangers, old unencrypted packets and junk are refused while a real stream plays on; a link returned 0.4 s after a vanished listener came back.
- With the real commands on one PC, using throwaway keys: pairing succeeded only when both sides said yes, and an unpaired sender was refused.
- All sound tests passed over the encrypted link. Delay is unchanged: 105.8 ms in the first seconds, against 102.6-108.6 ms before.

**Between two real computers** (sender on Wi-Fi, listener on cable; the listener's log covers 126 s of a planned 180 s)
- Pairing worked: the listener showed the digits and then the other computer's name, and the encrypted tone played.
- Wi-Fi was switched off twice on the sender. No sound arrived for 6.0 s and then for about 7.5 s. Both times a new link with a new key was made without anyone doing anything, and sound returned.
- Sound itself was poor after the second return: 13 dropouts in 41 s, with the buffer at its 120 ms limit and arrivals uneven by up to 178 ms. Before that there were 3 dropouts in the first 7 s, then none in 30 s until the first cut.

**Not known:** how soon sound returned after Wi-Fi itself was back, so the 3 s goal is not proven. The planned 20 s failure does not appear in the log.
**Not tested:** a failure longer than 10 s, the goodbye between two computers, sleep and wake, and anything on Linux. The Linux key storage is only known to compile.

**Still to do in Phase 2**
- Ending a link at once when its computer is forgotten.
- Coverage-guided fuzzing, a check of dependencies for known vulnerabilities, and a review by someone who knows security.

## 2026-12-24: Sharing real sound

**Choice**
- `share <name>` sends everything the computer plays. It first names the other computer and says what is included. Anything but a clear yes sends nothing, and capture does not even start.
- While it runs, one line in the window says "SHARING ALL SOUND", with the time, the sound level and how to stop. A separate thread draws it, so a paused window cannot hold up the sound.
- `send` stays as the test-tone command.
- Ordinary loopback delivers nothing while the PC is silent, which the listener would take for network trouble. So `share` plays digital silence itself, which keeps the capture running.
- It follows the default output within about a second, and waits if there is none.
- `share` refuses to run while `listen` runs on the same computer, and the other way round. In two separate programs the received sound would be sent back out. To do both at once, use `both` (see "Sharing and listening at once").

**Evidence on one PC, over 127.0.0.1:** `stream-suite share`. Answering no sent 0 samples. After a yes, 6.0 s arrived with 0 packets lost, and known noise from another app matched the source throughout. No packet came before the answer.

**Not tested:** two real computers, the notice in a real window, Ctrl+C, and changing or unplugging the output while sharing. Protected content may be silent.

## 2026-12-25: One notification, for a request to listen

**Decision, by the user:** Windows shows a notification when a computer asks to listen while the popover is closed. Aria sends no other notification.

- **Once per request:** a waiting computer asks every 5 s, and again after "Not now" has ended. It counts as a new request only after 10 minutes without asking. Allowed and blocked computers never cause one.
- **It allows nothing itself.** Clicking it opens the popover, which says what Allow means. It goes away when the popover opens, the request ends or Aria quits.
- **Silent,** because its sound would be heard in the headphones of whoever listens to this computer. Windows' "Do not disturb" applies; the dot on the tray icon stays.
- **How:** Windows' own toast API, with Aria's name and icon registered under `HKCU\Software\Classes\AppUserModelId`, as Microsoft describes for apps without an installer. There is no COM activator, so clicking works only while Aria runs. Names from other computers are set as text, never read as XML.

**Evidence:** `tests/window.mjs` found exactly one notification and clicked it on Windows 11, which opened the popover. Between two computers it has not been tried. Started by a packaged app, Aria's notice is kept but not drawn, because Windows cannot see that app's private registry.

## 2026-12-25: Start with Windows

**Decision, by the user:** Aria can start with Windows. As the brief asks, it is switched on once, after the first computer has been added, and the popover says so with the switch beside it.

- **Why then:** without another computer there is nothing to be ready for. Someone who added a computer before this version gets the same line once.
- **After that only the user changes it,** in the "⋯" menu. The file `startup` in Aria's local data folder remembers that the choice is known.
- **How:** a value in the user's `Run` list in the registry. It needs no administrator, and Windows shows it in Settings and Task Manager. If it is switched off there, Aria shows it as off.
- **Quiet:** Windows starts `aria.exe --quiet`, which opens nothing. Starting by hand and the first start after an update still open the popover.
- **Moved file:** if the listed file no longer exists, the next start by hand corrects the path.

**Evidence:** `tests/window.mjs` covers this with a list of its own that Windows does not read. On 2026-12-25 the user reported that Aria started again after a real restart of Windows. The switch in Windows' settings relies on `StartupApproved`, which Microsoft does not document.

## 2026-12-25: No release key

**Decision, by the user:** no key, password or signature file, for whoever publishes or for anyone who uses Aria. Updates stay automatic. This replaces "Trust" and "The secret key" in "Updates from GitHub releases".

- **How:** Aria asks GitHub's public API for the latest release, compares versions, downloads `aria.exe` over HTTPS and compares its SHA-256 with the one GitHub gives. It is compared again before installing. Older versions are never installed.
- **What this protects from:** damaged or incomplete downloads, and changes on the way.
- **What it does not:** anyone who can publish on the GitHub repository can install a program on every computer that runs Aria, after its user clicks "Update". The user was told this and chose it. Two-factor sign-in on the GitHub accounts that can publish is now the protection.
- **Limits:** GitHub answers 60 such questions an hour for each internet address without signing in. Behind a shared VPN address a check can fail; Aria then tries again after an hour.
- **Going from 0.1.0:** it accepts only signed releases, so 0.1.1 has to be copied by hand once.

**Evidence:** on 2026-12-25 the user reported that both computers updated themselves from 0.1.1 to 0.1.2, from the real GitHub release.

## 2026-12-24: Updates from GitHub releases

**Decision, by the user:** Aria updates itself to the latest release, with clear states and no surprises.

- **What happens by itself:** looking once a day, first 30 s after starting, and downloading while no sound is connected, because a download can make Wi-Fi sound stutter. **What needs a click:** installing. There is no pop-up, notification or tray mark.
- **What the user sees:** when the new version is ready, one line in the popover with "Update" and "Later". "Later" is remembered for that version. Everything else (checking, percent, cancel, errors) is one line in the "⋯" menu. A failed check never shows outside the menu. After updating, the popover opens with "Updated to ...".
- **Trust:** a minisign signature by a release key whose public half is built into Aria (`app/update.pub`). The signed comment holds the version and the system, so an old release cannot be passed off as new. HTTPS and GitHub alone are not trusted. The file is checked after downloading and again before installing.
- **The secret key** is made by whoever publishes, with a password, outside the project. Until `app/update.pub` holds a key, updates are off.
- **Network:** WinHTTP. It uses Windows' proxy and certificates, and needs neither `tokio` nor `mio` (see "Avoid event-driven socket libraries"), which Tauri's own updater would bring. GitHub sees the computer's address and the name "Aria", nothing else.
- **Replacing:** the running file is renamed to `aria.old.exe`, the new one takes its name, Aria restarts, and the new one deletes the old. If any step fails, the old one stays. The path stays the same, so a firewall rule for it should still apply.
- **Builds for others** replace this computer's folder names (`--remap-path-prefix`). Without that, the compiler left the Windows user name in the file 416 times; with it, none were found.
- **Limits:** Windows only. If a signed release cannot start, going back is by hand. There is no check for metered connections.

**Evidence:** `tests/update.mjs` takes the real app through every state with a local server: no release, damaged download, cancel, later, blocked install, install and restart. Passed. The unit tests refuse changed files, other keys, raised versions and other systems. Reading from the real GitHub worked with the VPN connected. A real release has not been tried, since there is none.

## 2026-12-24: Sound goes one way, and a calmer popover

**Evidence:** the user's two real computers both said "Connected. X is playing nothing", because each was switched on to hear the other. The user found that "totally confusing". The user then asked for the least attention and no duplication.

- **One way between two computers.** Starting to be heard by a computer switches off hearing it here. The newest choice wins, and a third computer is not affected. The question before Allow says so.
- **If both are on already**, as an earlier version allowed, both would give way. So for up to 10 s the one with the lower key does not, and exactly one stays on. An older version of Aria does not give way, so both computers need this one.
- `aria-cli both` still shares and listens at once, and the echo protection stays: with three computers, one can do both.
- **One row per computer** replaces the two sections below. At rest it is a name and a switch. A line of text appears only when there is something the user cannot see already, a volume only while connected, and a button only when there is something to do.
- "Details" is gone. Quality and delay are in the menu; a weak connection is mentioned only after 10 s of it.
- **The menu takes the place of the list**, so no computer is on the screen twice. It holds permission, removing, adding, the version and quitting.
- **One verb:** computers "listen to" each other. Before it was hear, play and share.

**Evidence, on this PC:** `stream-suite pair` starts two engines with both switched on, and one stays on. Then switching on the other one turns the sound around, both ways. The window test checks that at rest there are only names, and that no computer is listed twice.

## 2026-12-24: Icons

The user's logo, redrawn as a vector (`app/icons/mark.svg`) by tracing the picture. `draw.mjs` draws every size on its own. Below 32 px the folds would blur, so there are two flat pieces with a gap. Tray states differ in brightness and shape, not only in colour: grey for idle, coloured for connected, a dot when the user is needed. This changes "outline and filled" in the brief: an outline of this logo cannot be read at 16 px.

## 2026-12-24: Who hears whom, and connecting in three clicks

*Partly replaced by "Sound goes one way" above.*

**Evidence:** the user's first try on two real computers. The popover said "Not connected, the time ran out" above a computer that was connected and hearing this one. The user could not tell which way the sound went.

- **Two sections.** "Play here" lists the computers this one can play, each with its state in words. "This computer's sound" says who hears it, or that nobody does. The volume shows only once there is something to hear.
- **A search that finds nobody is not a failure.** It just closes. Only a computer that was picked can "not be added", and that message goes when the popover closes.
- **Computers that are there already** are listed as "already added". Before, they were left out without a word, so the search looked broken.
- **Three clicks.** With nobody added yet, opening the popover starts looking. "Listen" picks a computer. The other user then confirms the digits and allows being heard in one question, which says so. This changes "Allow is a separate step" below. Nothing is heard without that yes, and the two-minute and one-attempt limits stay.
- If both users choose Listen at once, one call wins, and the other user is asked to allow it. The other direction needs its own switch and yes.
- **One place for permission.** The "⋯" menu had an unlabelled switch for who may hear this computer, beside Remove. The user could not tell what it was for, and it overlapped with Stop. It is gone. "This computer's sound" now lists every computer that hears it, may hear it, was stopped or was told "Not now", each with one button.
- **"Stop" is remembered** until the user chooses Allow, also after a restart. This changes "until ... restarts Aria" below. The key store keeps it in a free bit of version 2, so a version of Aria from before this reports the list as damaged once a computer has been stopped.
- After pairing, Aria remembers the address it has just used instead of searching for the computer again.
- Tests of the window, of pairing and of the engine use ports 47802 to 47807 and settings of their own, so they can run beside the user's own copy.

## 2026-12-24: Pairing in the app

**How it worked at first** (now shorter, see above): both users choose "Connect a computer". Each then sees the other in a list, and one of them chooses Connect. Both screens show six digits, and both users confirm. The one who chose Connect then asks to hear the other, where the user still has to choose Allow.

**Why both have to start it.** The brief shows the request on the other computer without anyone starting it there. But an app that always answers would let someone in the middle try again and again until the digits happen to match. So a computer can be paired only for two minutes after its user asks for it, and only one attempt per press gets as far as the digits (`Door`). That holds for calls going out as well as coming in. If an attempt breaks off after the digits could be known, pairing stays off until the user presses again.

- This replaces the brief's limit on repeated requests and its "Block after two refusals": nobody can make a request appear uninvited.
- A stranger on the network can still interrupt pairing, but gets one guess in a million each time the user starts it.
- An attempt that ends before the random numbers are exchanged has given nothing away. So Aria keeps calling until the other user has pressed "Connect a computer" too.
- If both users choose Connect at once, uneven pauses let one of the two calls through.
- A "no" or a cancel shows on the other computer at once, also after a yes. If one user cancels at the very moment the other confirms, only one side may remember the other. That allows nothing, because hearing needs its own yes.
- Removing a computer also forgets an earlier "Stop" or "Not now". Before, a computer paired again was refused without a word.
- The digits are shown on screen and never written to a log.

**Evidence, on this PC**
- `node tests/window.mjs`: 59 checks through the real window, with a stand-in as the other computer. They cover both directions, cancelling on either side, trying again, and an attacker who hangs up after seeing the digits.
- `stream-suite pair`: two copies of the engine called each other at the same moment 5 times. Each time both showed the same digits, after 1.0 to 1.6 s, and there was one pairing.
- `aria-net` tests: one attempt per opening, incoming and outgoing.
- The real network search finds this PC, and the app leaves it out of its own list.

**Not tested:** two real computers, the network search finding a second one in the app, Narrator reading the digits.

**Not done yet:** "Connect by address" for networks that block the search. `aria-cli pair <address>`, with the app closed, still does that.

## 2026-12-24: The tray app, first version, for Windows 11

**Decision, by the user:** start the app on Windows 11 although Phase 0 is unproven on a real Linux computer and on Windows 10.

**Structure**
- `crates/aria-engine` does everything the app does. `aria-cli run` drives it without a window. `app/` is only the icon and the popover.
- Capture and playback moved from `aria-cli` to `crates/aria-platform`, so there is one version of each.

**Who starts what**
- The switch is on the computer with the headphones, as in the brief. It calls the other computer and asks to hear it (`Ask`). If that is allowed there, that computer calls back, so sound still starts from its side, over the connection built in Phase 2. The callback goes only to the address the request came from.
- Approval is stored with the paired key and covers one direction. "Not now" lasts 10 minutes. "Stop" lasts until the user allows it again or restarts Aria. Removing a computer ends its sound at once.
- Paired computers from before this version start without approval. An older `aria-cli.exe` cannot read the new list and reports it as damaged.
- A paired computer cannot push sound here: only computers switched on here are accepted.
- Both computers now need TCP port 47800 open, not only the listener.

**Sound never moves from headphones to speakers by itself.** `cpal`'s default device follows Windows to any new default output, so `listen` broke this rule until now. Playback now holds on to one device. If it disappears, Aria pauses and offers "Play on this output". If the user picks another output while the old one is still there, Aria follows within about 2 s.

**Echo:** sharing can now start while remote sound is already playing. Capture then leaves Aria's sound out from its first sample.

**Tauri 2.13** includes `tokio` and `mio`, which crash here when given a network socket (see "mio"). Aria gives them none, and all its networking stays in `aria-net`. A tiny Tauri app started and quit 5 times out of 5 with the VPN connected.

**Evidence, on this PC**
- `node tests/window.mjs` clicks through the real window with a stand-in for the other computer: 26 checks, all passed in 4 runs. It covers hearing, volume, asking, Not now, Allow, Stop, removing and quitting (0.3 to 0.6 s).
- `stream-suite app`: asked twice and told to wait, nothing sent before Allow, no echo of the tone that was already playing, stopped and quit when told to.
- Idle with the popover closed: Aria 0.2% of a core, 0.6% with Windows' web view, 147 MB in all. The goal is 0.5%.

**Not done yet:** "Connect by address", "Also play sound here", open at login, notifications for requests, an installer.

**Not tested:** two real computers, really unplugging or switching headphones (only the decisions are tested), Windows Firewall's question for `aria.exe`, Narrator, high contrast, clicking the real tray icon, a second screen.

**A lesson about tests:** two of my own stopped test runs used two full cores for two hours, and sound tests failed at random meanwhile. Compare with an older version, and look at the processor load, before blaming new code.

## 2026-12-24: Sharing and listening at once

**Choice**
- `both <name>` shares with that computer and plays what paired computers send, in one program. Run it on both computers; either may start first.
- While another computer is connected, capture leaves out Aria's own playback (exclude mode). Remote sound plays only once that is confirmed. Ten seconds after the last computer leaves, capture returns to ordinary loopback, which has no Windows gaps.
- `share`, `both` and the app use the same capture code, `capture::capture`. It also follows a changed output, keeping its mode.
- It asks before sharing, and sends nothing before the yes. Remote sound may play before that, because nothing captures it yet. Answering no ends the program, listening included.
- It ends when the other computer stops listening, as `share` does.
- It holds the same lock as `share`, so no second copy of Aria can listen or share on that computer.

**Evidence on one PC:** `stream-suite both`. The test takes the part of the other computer, because two copies on one PC would really echo.

| | Real code | Exclusion removed on purpose |
|---|---|---|
| Other computer's tone, as played here | -40.0 dB | -40.0 dB |
| The same tone in what was shared | -95 to -108 dB | -48.7 dB, test fails |

- The -95 dB is not a trace of the tone: the shared sound was compared with its source sample by sample, and matched to within -80 dB throughout.
- 0 packets before the yes, 0 lost, no gaps in playback. Playback delay was a steady 40 ms after arrival.
- Sharing and playing used 1.1 to 1.5% of one core. The goal is 5%.

**Known limits**
- Windows' exclude mode can insert 31 ms of silence in what is shared when another app starts or stops playing. This happens only while another computer is connected.
- The first fraction of a second from a computer that has just connected is not played, while capture switches over.

**Not tested:** two real computers sharing with each other, changing the output while doing both, three or more computers, and Ctrl+C.

## 2026-12-24: Nothing is sent while nothing plays

**Choice**
- After 500 ms of digital silence the sender stops sending audio. The first 5 ms block with any sound is sent at once. The connection's own signal, every second, shows that it is still there.
- Each packet carries its place in the sender's time, and the listener now orders sound by that. So a pause is not mistaken for late packets.
- When the listener has played 400 ms of digital silence, missing packets mean a pause. The next sound then starts with the delay already learned, without a fade-in and without skipping ahead. Excess delay is removed in a later silence.
- Sound that is only very quiet, such as hiss, is still sent.

**Evidence**
- Simulated: pauses from 0.505 to 40 s, with and without earlier Wi-Fi trouble. No extra faults, no added delay, and the first quarter of a millisecond after each pause was always heard. The test failed as it should when each of the three fixes was taken out.
- Real sound on one PC (`stream-suite share`): the start of the noise after 2 s of silence arrived complete.
- `stream-suite idle`: 100 packets in 25 s instead of about 5,000. The link stayed up. Sharing used 0.19% of one core in one run, and 0.25 to 0.38% in three later ones, start included. The goal is 0.5%.

**Not tested:** two real computers, and whether Wi-Fi power saving delays the first packet after a pause. The listener's own load while idle was not measured.

## Open: programs that hang or fail with the VPN connected

- Once, all eight `links` tests failed together with Windows error 10013. They let Windows choose a TCP port and then use the same number for UDP, which Windows can refuse. They now try another port. The app uses the fixed port 47800, and `netsh int ipv4 show excludedportrange` lists what is reserved.

Seen while testing on this PC with Astrill connected. The code in `aria-net` had not changed.
- Three test programs hung while exiting; two of them were seen to have passed all their tests first. In the one examined, only the main thread was left, no connection was open, and Astrill's `ASProxy64.dll` was loaded. Windows would not end it. The VPN is suspected, not confirmed. `aria-cli` was not seen to do this.
- Three tests in `tests/attacks.rs` failed once, together, beside a heavy simulation. Their messages were not kept. They passed in all eight runs seen to finish after that, three of them beside the simulation. Unexplained.

- Once more, the `links` test passed everything and `cargo test` then did not end within its time limit. It was not examined. Stuck programs keep their files locked, so use another `--target-dir`. The tray app has quit every time so far.

**To do:** repeat with Astrill closed.

## 2026-12-24: The delay limit is 200 ms

**Choice, by the user:** the target delay may grow to 200 ms instead of 120. Aria skips ahead only beyond 260 ms instead of 180.

**Evidence**
- The recording of real Wi-Fi: 7 faults in 3.3 minutes instead of 19, with a median delay of 199 ms instead of 120.
- Simulated rough Wi-Fi: 18 faults an hour instead of 64, at a median of 192 ms. Good Wi-Fi is unchanged (9 an hour, 53 ms). On typical Wi-Fi the median is unchanged (92 ms), and the 95th percentile rises from 120 to 160 ms.
- One PC: delay in the first seconds is unchanged (106.2 ms).

**Costs**
- On uneven Wi-Fi this breaks the brief's goals (median 60 ms, 95th percentile 100 ms), and video on the other computer runs visibly ahead of its sound.
- After trouble, 200 ms takes about 10 minutes of unbroken sound to shrink again. The time allowed in one test was raised from 6 to 11 minutes for this. Silence removes the extra at once.

**Still not enough:** 7 faults in 3.3 minutes is far above 1 an hour. The cause of the regular 5 s delays still has to be found.

## 2026-12-24: Real Wi-Fi delays, measured

**Run:** `share` from the other computer (Wi-Fi) to the development PC (cable). 3.3 minutes of sound of a planned 10. Encrypted sharing by the user's command worked between the two.

**Result:** 19 faults in 3.3 minutes, far above 1 an hour. Not one packet was lost. They were only late: 14 ms for the middle packet, 89 ms for the latest 1%, 366 ms at worst.

**`replay` can be trusted for this:** after 2.6 minutes it counted 14 faults, the same as the live run. The recording is kept outside git, in `target/wifi-real.txt`.

**The delays have a rhythm.** The 61 moments with a wait over 60 ms gather every 5.1 s (strength 0.57, where chance gives about 0.22). Congestion alone would not do that. A regular activity on the sending computer is suspected, such as scanning for Wi-Fi networks, power saving or VPN software. **Not confirmed.** The router answered the development PC in 1 ms, with one reply over 50 ms in 35 s, so that side looks fine.

**A higher limit helps but does not solve it** (same recording, first 2.9 minutes):

| Highest delay | Faults |
|---|---|
| 120 ms (then) | 17 |
| 160 ms | 9 |
| 200 ms | 7 |
| 300 ms | 5 |

**Next:** find the cause on the sending computer before changing the limit.

## 2026-12-24: Finding computers by name

**Choice**
- While `listen` or `pair` runs, the computer announces its name as `_aria-audio._tcp.local`. It says goodbye when it stops. At other times it is not announced.
- Windows uses its own DNS-SD service (Windows 10 and later). Linux uses `mdns-sd` 0.23.1. That library crashed on this PC, see "Avoid event-driven socket libraries on Windows".
- An announced name only tells Aria where to connect, because anyone on the network can announce any name. `send <name>` then accepts only the key stored for that name.
- A computer can have several addresses, including those of a VPN. Those on the same local network are tried first. Typing an address still works.

**Evidence, on one PC with throwaway keys:** finding, pairing and sending by name worked. After the listener stopped, it was no longer found. A listener with the right name but another key was refused.

**Not tested:** two real computers, two computers with the same name, and Linux, where this and the key storage are only known to compile.

**Known limit:** if the listener's address changes while connected, the sender keeps trying the old one until `send` is started again.

**Unexplained:** the `mix` sound test failed once, right after these checks, and its details were not kept. It passed in the five runs after that. It does not use discovery.

## 2026-12-24: The buffer remembers Wi-Fi's bad moments

**Choice**
- The buffer remembers the latest packet of each 10 s for 10 minutes, and the second-worst of them sets a minimum delay. One bad moment adds no lasting delay; a second one within 10 minutes does.
- After running out, playback resumes only when 30 ms of sound (or half the target, if less) will be left after catching up. Before, it resumed on the first packets of a rush and ran out again 10 ms later, as seen in the real log.
- If packets keep arriving for 0.2 s but playback still cannot resume, the network has become slower for good, and the buffer takes that as normal.
- A computer that returns after a lost connection keeps its learned delay and clock speed, if it gets the same channel.

**Evidence, simulated only.** Four hours of each kind of Wi-Fi: packets held back for a moment, in groups, then delivered in a rush. "Unavoidable" counts moments too long for the 120 ms limit; two close together may cause one fault.

| Wi-Fi | Faults an hour before | After | Unavoidable | Median delay before | After |
|---|---|---|---|---|---|
| good | 27 | 9 | 0 | 38 ms | 53 ms |
| typical | 37 | 17 | 3.5 | 72 ms | 92 ms |
| rough | 121 | 64 | 65 | 118 ms | 120 ms |

- The profiles are guesses based on two short logs. They are not recordings of real Wi-Fi.
- **Alternatives:** counting the single worst moment gave 6, 12.5 and 80.5 faults (measured before the last changes to resuming), but a median of 64 and 106 ms on good and typical Wi-Fi. Holding the delay for 5 minutes was worse than the chosen rule on both faults and delay on good Wi-Fi.
- All sound tests on one PC passed, with unchanged delay (106.0 ms in the first seconds).

**Not solved:** even good simulated Wi-Fi is above the goal of 1 dropout an hour. Rough Wi-Fi cannot reach it within 120 ms. Both the 60 ms and the 1-an-hour goal probably need a cable, or a higher limit.

**Next evidence:** `listen` can save when each packet arrived, and `replay` runs the buffer on such a file. The file holds only channel, connection start, packet number and time.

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
