// Updates the real app from a server on this computer, through every stage. Windows only, 40 s.
//
//   cargo build --release -p aria --features test-updates --target-dir target/update-test
//   node tests/update.mjs [folder for pictures]
//
// It works on a copy. Do not release that build: it takes updates from any server it is given.
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { attach, check, sleep, until, verdict } from "./page.mjs";

const DEBUG = 9334;
const pictures = process.argv[2];
const built = process.env.ARIA_BUILT ?? "target/update-test/release";
const temp = mkdtempSync(join(tmpdir(), "aria-update-"));
const exe = join(temp, "aria.exe");
const old = join(temp, "aria.old.exe");
const release = join(temp, "release.exe");
const data = join(process.env.LOCALAPPDATA, "io.github.lunahaze-ai.aria.test", "update");
rmSync(data, { recursive: true, force: true });
copyFileSync(join(built, "aria.exe"), exe);
copyFileSync(exe, release);
writeFileSync(release, Buffer.concat([readFileSync(exe), Buffer.from("newer")])); // still runs
const digest = `sha256:${createHash("sha256").update(readFileSync(release)).digest("hex")}`;

let released = false;
let damaged = false;
let slow = true;
const asked = [];
const server = createServer(async (request, answer) => {
  asked.push(request.url);
  if (!released) return answer.writeHead(404).end();
  if (request.url === "/latest") {
    return answer.end(JSON.stringify({ tag_name: "v9.8.7", assets: [{ name: "aria.exe", digest }] }));
  }
  if (request.url !== "/download/v9.8.7/aria.exe") return answer.writeHead(404).end();
  const file = readFileSync(release);
  if (damaged) file[1000] ^= 1;
  answer.writeHead(200, { "content-length": file.length });
  const step = Math.ceil(file.length / 20);
  for (let at = 0; at < file.length && !answer.destroyed; at += step) {
    answer.write(file.subarray(at, at + step));
    if (slow) await sleep(100);
  }
  answer.end();
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));

const env = {
  ...process.env,
  ARIA_PROFILE: "test update",
  ARIA_IP: "127.0.0.1",
  ARIA_PORT: "47808",
  ARIA_STAY_OPEN: "1",
  TMP: temp,
  TEMP: temp,
  ARIA_UPDATE_SOURCE: `http://127.0.0.1:${server.address().port}`,
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG}`,
};
const app = spawn(exe, [], { env });
app.stderr.on("data", (d) => console.log("app:", String(d).trim()));
const ended = new Promise((done) => app.on("exit", done));
let page;
try {
  page = await attach(DEBUG);
  const text = () => page.run("document.body.innerText");
  const shows = (words, yes = true) => async () => (await text()).includes(words) === yes || text();
  const label = (words) => `[...document.querySelectorAll("button")].find((b) =>
    (b.getAttribute("aria-label") ?? b.textContent) === ${JSON.stringify(words)} && b.offsetParent)`;
  const click = (words) => page.run(`${label(words)}.click()`);
  const news = () => page.run("document.querySelector('#news').innerText");
  const picture = async (name) => {
    if (!pictures) return;
    mkdirSync(pictures, { recursive: true });
    await sleep(300);
    const shot = await page.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(pictures, `${name}.png`), Buffer.from(shot.data, "base64"));
  };
  await until("the page is there", async () => page.run(`!!${label("Cancel")}`), 15000);
  await click("Cancel").catch(() => {}); // nobody is added yet, so it is looking for computers
  await click("More options");
  await until("it says which version it is", shows("Aria 0."));
  check("it does not look for updates right after starting", asked.length === 0, asked);
  await click("Check for updates");
  await until("without any release it is up to date", shows("Up to date"));

  released = damaged = true;
  slow = false;
  await click("Check again");
  await until("a damaged download is refused", shows("The download was damaged and deleted"));
  check("and deleted", !existsSync(join(data, "aria.exe")));
  check("without bothering the user", (await news()) === "", await news());

  damaged = false;
  slow = true;
  await click("Try again");
  await until("it shows how far the download is", async () => /Downloading 9.8.7, [1-9]\d?%/.test(await text()) || text());
  await picture("u1-downloading");
  check("still without bothering the user", (await news()) === "", await news());
  await click("Cancel");
  await until("it can be cancelled", shows("9.8.7 is available"));
  await sleep(1500);
  check("and then does not go on by itself", (await text()).includes("9.8.7 is available"), await text());
  await click("Download");
  await until("the rest of the time it says ready", shows("9.8.7 is ready"));
  await click("Done");
  await until("the popover offers it in one line", async () => (await news()).includes("Aria 9.8.7 is ready") || news());
  await picture("u2-ready");
  await click("Later");
  await until("Later removes the line", async () => (await news()) === "" || news());
  check("and nothing was installed", !existsSync(old));
  await click("More options");
  await until("the menu keeps it", shows("9.8.7 is ready"));
  await picture("u3-later");

  mkdirSync(old); // something in the way
  await click("Update");
  await until("if it cannot be installed, it says so", shows("Couldn't update to 9.8.7"));
  check("and the old one is untouched", readFileSync(exe).equals(readFileSync(join(built, "aria.exe"))));
  rmSync(old, { recursive: true });
  released = false; // the copy below still calls itself 0.x
  await click("Try again");
  const code = await Promise.race([ended, sleep(10000).then(() => "still running")]);
  check("the old one ends", code === 0, code);
  await sleep(500);
  page = await attach(DEBUG);
  await until("the new one opens and says so", async () => (await news()).startsWith("Updated to ") || news());
  await picture("u4-updated");
  check("the file is the new one", readFileSync(exe).equals(readFileSync(release)));
  await until("the old file is gone", async () => !existsSync(old) || "still there", 12000);
  check("and so is the download", !existsSync(join(data, "aria.exe")));
  check("the page reported no errors", page.errors.length === 0, page.errors);
  await page.run(`window.__TAURI__.core.invoke("quit")`).catch(() => {});
} catch (e) {
  check("the test ran to its end", false, e.stack);
} finally {
  await sleep(2500);
  // Only the copies that this test made.
  const own = `Get-Process aria -ErrorAction SilentlyContinue | Where-Object Path -like '${temp}*'`;
  const left = spawnSync("powershell", ["-NoProfile", "-Command", `${own} | ForEach-Object { $_.Id; $_ | Stop-Process -Force }`], { encoding: "utf8" });
  check("the new one quits too", left.stdout.trim() === "", left.stdout);
  server.close();
  server.closeAllConnections();
}
for (const what of ["identity", "paired"]) {
  spawnSync(`cmdkey /delete:"${what}.Aria (test update)"`, { shell: true });
}
spawnSync("reg", ["delete", "HKCU\\Software\\Classes\\AppUserModelId\\io.github.lunahaze-ai.aria.test", "/f"]);
rmSync(data, { recursive: true, force: true });
rmSync(temp, { recursive: true, force: true, maxRetries: 20, retryDelay: 200 });
verdict();
