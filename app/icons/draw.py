"""Draws the icons: headphones, as outline, filled, and filled with a dot. Needs only Python.

The state never depends on colour: `light` icons are for a dark taskbar and the other way round.
"""
import math, pathlib, struct, zlib

HERE = pathlib.Path(__file__).parent

def rounded(x, y, cx, cy, w, h, r):
    dx, dy = abs(x - cx) - w / 2 + r, abs(y - cy) - h / 2 + r
    return math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - r

def inside(x, y, state):
    """Whether a point of the unit square belongs to the drawing."""
    if state == "dot":
        d = math.hypot(x - 0.82, y - 0.18)
        if d < 0.17:
            return True
        if d < 0.24:
            return False
    band = abs(math.hypot(x - 0.5, y - 0.52) - 0.37) < 0.045 and y < 0.56
    cups = min(rounded(x, y, cx, 0.70, 0.22, 0.36, 0.08) for cx in (0.17, 0.83))
    return band or (cups < 0 if state != "outline" else -0.075 < cups < 0)

def draw(n, state, colour):
    s, rows = 6, []
    for j in range(n):
        row = bytearray([0])
        for i in range(n):
            hits = sum(inside((i + (a + .5) / s) / n, (j + (b + .5) / s) / n, state)
                       for a in range(s) for b in range(s))
            row += bytes((*colour, round(255 * hits / s / s)))
        rows.append(bytes(row))
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    head = struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head)
            + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))

for state in ("outline", "filled", "dot"):
    for name, colour in (("light", (255, 255, 255)), ("dark", (25, 25, 25))):
        (HERE / f"{state}-{name}.png").write_bytes(draw(32, state, colour))
sizes = (16, 24, 32, 48, 256)
images = [draw(n, "filled", (0, 103, 192)) for n in sizes]
at, table = 6 + 16 * len(sizes), b""
for n, image in zip(sizes, images):
    table += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(image), at)
    at += len(image)
(HERE / "icon.ico").write_bytes(struct.pack("<HHH", 0, 1, len(sizes)) + table + b"".join(images))
