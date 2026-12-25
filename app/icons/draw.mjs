// Draws icon.ico and the tray icons from mark.svg, each size on its own so that it stays sharp.
// Needs Node and Microsoft Edge:  node app/icons/draw.mjs [preview.html]
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const here = import.meta.dirname;
const mark = readFileSync(join(here, "mark.svg"), "utf8");
const inner = mark.replace(/^<svg[^>]*>|<\/svg>\s*$/g, "");
const ribbon = mark.match(/id="ribbon"[^>]* d="([^"]+)"/)[1];
// The parts behind the ribbon in one piece. Small icons have no room for folds.
const back = "M290 205C296 194 303 191 312 191C321 191 327 196 331 203L421 374H388C360 374 340 364 325 344" +
  "C311 325 300 306 268 306C252 307 240 317 228 327Z";

const svg = (n, box, content) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="${n}" height="${n}" viewBox="${box}">${content}</svg>`;

/** The two pieces, set apart by a gap of about one pixel. */
function small(n, front, rear, dot = "") {
  const gap = 296 / n;
  return `<mask id="cut" maskUnits="userSpaceOnUse" x="100" y="100" width="350" height="350">
      <rect x="100" y="100" width="350" height="350" fill="#fff"/>
      <path d="${ribbon}" fill="#000" stroke="#000" stroke-width="${gap * 1.6}"/>
      ${dot && `<circle cx="376" cy="166" r="${48 + gap * 1.3}" fill="#000"/>`}
    </mask>
    <mask id="ring" maskUnits="userSpaceOnUse" x="100" y="100" width="350" height="350">
      <rect x="100" y="100" width="350" height="350" fill="#fff"/>
      ${dot && `<circle cx="376" cy="166" r="${48 + gap * 1.3}" fill="#000"/>`}
    </mask>
    <path d="${back}" fill="${rear[0]}" fill-opacity="${rear[1]}" mask="url(#cut)"/>
    <path d="${ribbon}" fill="${front}" mask="url(#ring)"/>
    ${dot && `<circle cx="376" cy="166" r="48" fill="${dot}"/>`}`;
}

function app(n) {
  const tile = `<defs><linearGradient id="tile" x1="0" y1="0" x2=".45" y2="1">
      <stop offset="0" stop-color="#01466b"/><stop offset=".5" stop-color="#021f47"/><stop offset="1" stop-color="#010a22"/>
    </linearGradient></defs><rect width="100" height="100" rx="22" fill="url(#tile)"/>`;
  const drawing = n < 32 ? small(n * 0.84, "#2fe3e3", ["#2b8fc9", 1]) : inner;
  const wide = n < 32 ? 84 : 78;
  return svg(n, "0 0 100 100", `${tile}<svg x="${50 - wide / 2}" y="${49 - (wide * 210) / 592}" width="${wide}"
    height="${(wide * 210) / 296}" viewBox="125 164 296 210">${drawing}</svg>`);
}

// Outline: nothing plays between computers. Filled: something does. Dot: the user is needed.
// They also differ in brightness, so nobody has to tell colours apart.
const states = (n) => [
  ["#ffffff", ["#ffffff", 0.45]], ["#38e4e4", ["#4aa8e0", 1]], ["#38e4e4", ["#4aa8e0", 1], "#ff9f43"],
  ["#1b1b1b", ["#1b1b1b", 0.45]], ["#009fb0", ["#0b4a80", 1]], ["#009fb0", ["#0b4a80", 1], "#d9480f"],
].map((s) => svg(n, "121 117 304 304", small(n, ...s)));

const TRAY = [16, 20, 24, 32, 40, 48];
const APP = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const pictures = {};
for (const n of APP) pictures[`app-${n}`] = [app(n)];
for (const n of TRAY) pictures[`tray-${n}`] = states(n); // side by side

const page = `<pre id="out"></pre><script>(async () => {
  const all = ${JSON.stringify(pictures)}, out = {};
  for (const [name, row] of Object.entries(all)) {
    const n = Number(name.split("-")[1]), c = document.createElement("canvas");
    c.width = n * row.length; c.height = n;
    for (const [i, s] of row.entries()) {
      const image = new Image();
      image.src = "data:image/svg+xml," + encodeURIComponent(s);
      await image.decode();
      c.getContext("2d").drawImage(image, i * n, 0, n, n);
    }
    out[name] = c.toDataURL("image/png").split(",")[1];
  }
  document.getElementById("out").textContent = "PNG" + JSON.stringify(out) + "END";
})()</script>`;
const work = mkdtempSync(join(tmpdir(), "aria-icons-"));
writeFileSync(join(work, "page.html"), page);
const edge = join(process.env["ProgramFiles(x86)"], "Microsoft/Edge/Application/msedge.exe");
const dom = execFileSync(edge, ["--headless=new", "--disable-gpu", `--user-data-dir=${join(work, "edge")}`,
  "--virtual-time-budget=20000", "--dump-dom", pathToFileURL(join(work, "page.html")).href],
  { encoding: "utf8", maxBuffer: 1e8, stdio: ["ignore", "pipe", "ignore"] });
rmSync(work, { recursive: true, force: true, maxRetries: 10 });
const png = JSON.parse(dom.match(/>PNG(\{.*?\})END</s)[1]);

for (const n of TRAY) writeFileSync(join(here, `tray-${n}.png`), Buffer.from(png[`tray-${n}`], "base64"));
writeFileSync(join(here, "notice.png"), Buffer.from(png["app-128"], "base64"));
const images = APP.map((n) => Buffer.from(png[`app-${n}`], "base64"));
const table = Buffer.alloc(6 + 16 * APP.length);
table.writeUInt16LE(1, 2);
table.writeUInt16LE(APP.length, 4);
let at = table.length;
APP.forEach((n, i) => {
  const e = 6 + 16 * i;
  table.writeUInt8(n % 256, e);
  table.writeUInt8(n % 256, e + 1);
  table.writeUInt16LE(1, e + 4);
  table.writeUInt16LE(32, e + 6);
  table.writeUInt32LE(images[i].length, e + 8);
  table.writeUInt32LE(at, e + 12);
  at += images[i].length;
});
writeFileSync(join(here, "icon.ico"), Buffer.concat([table, ...images]));

if (process.argv[2]) {
  const image = (name, zoom, from = 0, count = 1) => {
    const n = Number(name.split("-")[1]);
    return `<div style="display:inline-block;margin:8px;width:${n * count * zoom}px;height:${n * zoom}px;image-rendering:pixelated;background:url(data:image/png;base64,${png[name]}) ${-from * n * zoom}px 0/auto 100%"></div>`;
  };
  const strip = (from, back) => `<div style="background:${back};padding:6px">` +
    TRAY.slice(0, 4).map((n) => image(`tray-${n}`, 1, from, 3)).join("") + image("tray-16", 5, from, 3) +
    image("tray-20", 4, from, 3) + image("tray-32", 3, from, 3) + "</div>";
  writeFileSync(process.argv[2], `<body style="margin:0;background:#e9edf2">` + strip(0, "#1c1f26") +
    strip(3, "#eef2f7") + [256, 128, 64, 48, 32, 24, 16].map((n) => image(`app-${n}`, 1)).join("") +
    image("app-16", 6) + image("app-24", 4) + image("app-32", 4));
}
