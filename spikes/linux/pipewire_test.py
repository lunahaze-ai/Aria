#!/usr/bin/env python3
"""Phase 0: can Aria capture other apps on Linux without capturing itself?

Design under test: apps play into a virtual output that Aria captures, while Aria plays
straight to the real output. That should give self-exclusion and local mute together.

Needs PipeWire, WirePlumber and their command-line tools. Nothing is sent over the network,
and recordings are deleted at the end. The default output changes for about 30 seconds and
is then restored.

    python3 pipewire_test.py               run the test (quiet tones will play)
    python3 pipewire_test.py --self-check  check only this script's measuring code
"""

import array
import json
import math
import os
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import wave

RATE = 48000
OTHER_HZ, OWN_HZ, EXTRA_HZ = 440, 1000, 2500
TONE_DB = -40.0
PRESENT_DB, ABSENT_DB = -60.0, -80.0
VIRTUAL, STAND_IN = "aria-test-capture", "aria-test-output"
TOOLS = ["pw-cli", "pw-cat", "pw-dump", "pw-metadata", "pw-loopback", "wpctl"]


# ---- measuring -------------------------------------------------------------------------

def level(x, hz):
    """Level of one frequency in dBFS (Hann-windowed single-bin DFT)."""
    if not x:
        return -200.0
    n, re, im, total = len(x), 0.0, 0.0, 0.0
    for i, s in enumerate(x):
        w = 0.5 - 0.5 * math.cos(math.tau * i / n)
        a = math.tau * hz * i / RATE
        re += w * s * math.cos(a)
        im += w * s * math.sin(a)
        total += w
    return 20 * math.log10(max(2 * math.hypot(re, im) / total, 1e-10))


def dropouts(x):
    """(start in s, length in ms) of each silence of 0.5 ms or more."""
    out, run = [], 0
    for i, s in enumerate(list(x) + [1.0]):
        if s == 0:
            run += 1
            continue
        if run >= 24:
            out.append(((i - run) / RATE, run / 48))
        run = 0
    return out


def read_left(path):
    """Left channel of a 16-bit stereo WAV, tolerating a header left unfinished."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] != b"RIFF":
        raise RuntimeError(f"{path}: not a WAV file ({len(data)} bytes)")
    at, bits, channels = 12, None, None
    while at + 8 <= len(data):
        name, size = struct.unpack("<4sI", data[at:at + 8])
        if name == b"fmt ":
            _, channels, rate, _, _, bits = struct.unpack("<HHIIHH", data[at + 8:at + 24])
            if (channels, rate, bits) != (2, RATE, 16):
                raise RuntimeError(f"unexpected format {channels} ch, {rate} Hz, {bits} bit")
        if name == b"data":
            body = data[at + 8:] if size in (0, 0xFFFFFFFF) else data[at + 8:at + 8 + size]
            samples = array.array("h", body[:len(body) // 4 * 4])
            return [s / 32768 for s in samples[::2]]
        at += 8 + size + size % 2
    raise RuntimeError("no audio in the recording")


def write_tone(path, hz, secs):
    amp = 32767 * 10 ** (TONE_DB / 20)
    samples = array.array("h")
    for i in range(int(RATE * secs)):
        s = round(amp * min(i / 2400, 1) * math.sin(math.tau * hz * i / RATE))
        samples.extend((s, s))
    with wave.open(path, "wb") as f:
        f.setnchannels(2)
        f.setsampwidth(2)
        f.setframerate(RATE)
        f.writeframes(samples.tobytes())


def self_check():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.wav")
        write_tone(path, OTHER_HZ, 1.0)
        x = read_left(path)
        assert len(x) == RATE and abs(level(x[4800:], OTHER_HZ) - TONE_DB) < 0.1
        assert level(x[4800:], OWN_HZ) < ABSENT_DB
        y = x[4800:]
        assert dropouts(y) == [], dropouts(y)
        y[9600:9600 + 480] = [0.0] * 480
        gaps = dropouts(y)
        assert len(gaps) == 1 and abs(gaps[0][1] - 10) < 0.1, gaps
        # A recorder that is killed can leave the size fields empty.
        raw = bytearray(open(path, "rb").read())
        raw[40:44] = b"\0\0\0\0"
        open(path, "wb").write(raw)
        assert len(read_left(path)) == RATE
    print("self-check passed")


# ---- PipeWire --------------------------------------------------------------------------

class Test:
    def __init__(self, folder):
        self.dir = folder
        self.children = []
        self.failed = 0
        self.changed_default = False
        self.previous = None

    def run(self, *args):
        r = subprocess.run(args, capture_output=True, text=True, timeout=10)
        if r.returncode:
            raise RuntimeError(f"{' '.join(args)}: {r.stderr.strip() or r.stdout.strip()}")
        return r.stdout

    def start(self, *args, **kw):
        kw.setdefault("stdout", subprocess.DEVNULL)
        p = subprocess.Popen(args, stderr=subprocess.PIPE, text=True, **kw)
        self.children.append(p)
        return p

    def stop(self, p, sig=signal.SIGINT):
        if p.poll() is None:
            p.send_signal(sig)
            try:
                p.wait(3)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()

    def node(self, name):
        for o in json.loads(self.run("pw-dump")):
            props = (o.get("info") or {}).get("props") or {}
            if o.get("type", "").endswith(":Node") and props.get("node.name") == name:
                return o["id"]
        return None

    def wait_for(self, name, present=True):
        for _ in range(50):
            found = self.node(name)
            if (found is not None) == present:
                return found
            time.sleep(0.1)
        raise RuntimeError(f"{name} did not {'appear' if present else 'go away'}")

    def default(self, key):
        for line in self.run("pw-metadata", "0", key).splitlines():
            if f"key:'{key}'" in line and "value:'" in line:
                return json.loads(line.split("value:'")[1].rsplit("' type:", 1)[0]).get("name")
        return None

    def virtual_output(self, name):
        """The output exists only while this pw-cli process lives, as it would for Aria."""
        p = self.start("pw-cli", stdin=subprocess.PIPE)
        p.stdin.write(
            "create-node adapter { factory.name=support.null-audio-sink "
            f"node.name={name} media.class=Audio/Sink object.linger=false "
            "audio.position=[FL FR] audio.rate=48000 monitor.channel-volumes=false }\n")
        p.stdin.flush()
        self.wait_for(name)
        return p

    def tone(self, hz, secs, target=None):
        path = os.path.join(self.dir, f"{hz}-{secs}.wav")
        if not os.path.exists(path):
            write_tone(path, hz, secs)
        to = ["--target", target] if target else []
        return self.start("pw-cat", "--playback", *to, path)

    def record(self, sinks, secs=2.0):
        """Record what each output is playing, all at once."""
        jobs = []
        for i, sink in enumerate(sinks):
            path = os.path.join(self.dir, f"rec{i}.wav")
            jobs.append((path, self.start(
                "pw-cat", "--record", "--target", sink, "--rate", str(RATE), "--channels", "2",
                "--format", "s16", "-P", "{ stream.capture.sink=true }", path)))
        time.sleep(secs + 0.5)
        out = []
        for path, p in jobs:
            self.stop(p)
            if not os.path.exists(path):
                raise RuntimeError("recorder failed: " + p.stderr.read().strip())
            out.append(read_left(path)[RATE // 4:])  # skip the recorder's own start
        return out

    def check(self, name, x, expected):
        """expected: {frequency: should it be there?}"""
        ok, parts = bool(x), []
        for hz, wanted in expected.items():
            db = level(x[:RATE * 2], hz)
            ok &= db > PRESENT_DB if wanted else db < ABSENT_DB
            parts.append(f"{hz} Hz {db:.1f} dB ({'wanted' if wanted else 'unwanted'})")
        self.failed += not ok
        print(f"{'PASS' if ok else 'FAIL'}  {name}: {', '.join(parts)}", flush=True)

    def main(self):
        real = self.default("default.audio.sink")
        self.previous = self.default("default.configured.audio.sink")
        if real is None or self.node(real) is None or real == "auto_null":
            print("no real output here, so a second virtual output stands in for it")
            self.virtual_output(STAND_IN)
            real = STAND_IN
            self.changed_default = True
            self.run("wpctl", "set-default", str(self.node(real)))
            time.sleep(0.5)
        print(f"real output: {real}\n")

        other = self.tone(OTHER_HZ, 60)  # an app that is already playing
        time.sleep(1)
        self.check("0 before Aria: app is on the real output", self.record([real])[0],
                   {OTHER_HZ: True})

        owner = self.virtual_output(VIRTUAL)
        self.changed_default = True
        self.run("wpctl", "set-default", str(self.node(VIRTUAL)))
        own = self.tone(OWN_HZ, 60, target=real)
        time.sleep(1)
        captured, heard = self.record([VIRTUAL, real])
        self.check("1 captured: the running app moved over, Aria excluded", captured,
                   {OTHER_HZ: True, OWN_HZ: False})
        self.check("2 real output: app muted locally, Aria audible", heard,
                   {OTHER_HZ: False, OWN_HZ: True})

        extra = self.tone(EXTRA_HZ, 60)
        time.sleep(0.7)
        self.check("3 captured: an app started later is included", self.record([VIRTUAL])[0],
                   {OTHER_HZ: True, EXTRA_HZ: True, OWN_HZ: False})
        self.stop(extra)

        here = self.start("pw-loopback", "--capture", VIRTUAL, "--playback", real,
                          "--capture-props", "{ stream.capture.sink=true }")
        time.sleep(1)
        captured, heard = self.record([VIRTUAL, real])
        self.check("4 'also play here' on: real output has both", heard,
                   {OTHER_HZ: True, OWN_HZ: True})
        self.check("5 'also play here' on: Aria still excluded", captured,
                   {OTHER_HZ: True, OWN_HZ: False})
        self.stop(here)

        def churn():
            for _ in range(3):
                time.sleep(0.8)
                p = self.tone(EXTRA_HZ, 60)
                time.sleep(0.8)
                self.stop(p)
        import threading
        t = threading.Thread(target=churn)
        t.start()
        x = self.record([VIRTUAL], 6.0)[0]
        t.join()
        gaps = dropouts(x)
        self.failed += bool(gaps) or len(x) < RATE * 5
        print(f"{'FAIL' if gaps or len(x) < RATE * 5 else 'PASS'}  6 capture while apps start "
              f"and stop: {len(gaps)} gaps in {len(x) / RATE:.1f} s "
              + ", ".join(f"{at:.2f} s ({ms:.1f} ms)" for at, ms in gaps[:8]), flush=True)

        self.stop(own)
        self.stop(owner, signal.SIGKILL)  # Aria crashes
        self.wait_for(VIRTUAL, present=False)
        time.sleep(1)
        still = other.poll() is None
        self.check("7 after a crash: the app returns to the real output"
                   + ("" if still else " (the app itself stopped)"),
                   self.record([real])[0], {OTHER_HZ: True})

    def clean_up(self):
        if self.changed_default:
            try:
                node = self.node(self.previous) if self.previous else None
                if node is not None:
                    self.run("wpctl", "set-default", str(node))
                else:
                    self.run("wpctl", "clear-default", "0")
                print(f"\ndefault output restored ({self.previous or 'automatic'})")
            except Exception as e:
                print(f"\nCOULD NOT RESTORE THE DEFAULT OUTPUT: {e}")
        for p in reversed(self.children):
            self.stop(p, signal.SIGTERM)


def output_of(*args):
    try:
        return subprocess.run(args, capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.TimeoutExpired):
        return ""


def describe_system():
    info = dict(line.rstrip().split("=", 1) for line in open("/etc/os-release") if "=" in line)
    print("system:   ", info.get("PRETTY_NAME", "?").strip('"'))
    print("desktop:  ", os.environ.get("XDG_CURRENT_DESKTOP", "none"),
          "/", os.environ.get("XDG_SESSION_TYPE", "none"))
    print("pipewire: ", (output_of("pw-cli", "--version").strip().splitlines() or ["?"])[-1])
    # Aria's tray icon needs this service; plain GNOME usually lacks it.
    tray = "org.kde.StatusNotifierWatcher" in output_of("busctl", "--user", "list")
    print("tray icons:", "supported" if tray else "NOT available on this desktop")


def main():
    if "--self-check" in sys.argv:
        return self_check()
    missing = [t for t in TOOLS if not shutil.which(t)]
    if missing:
        sys.exit("missing tools: " + ", ".join(missing))
    describe_system()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    with tempfile.TemporaryDirectory(prefix="aria-") as folder:
        test = Test(folder)
        try:
            test.main()
        finally:
            test.clean_up()
    print("=> PASS" if not test.failed else f"=> FAIL ({test.failed} checks)")
    sys.exit(bool(test.failed))


if __name__ == "__main__":
    main()
