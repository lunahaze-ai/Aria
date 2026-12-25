// Clicks through the real tray app, with a stand-in for the other computer. Windows only.
//
//   cargo build --release && cargo build --release -p aria
//   node tests/window.mjs [folder for pictures]
//
// Quit Aria first. The popover stays open during the test, also when another window is used. It uses throwaway keys, stays on 127.0.0.1 and plays a quiet tone.
import { spawn, spawnSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";

const DEBUG = 9333;
const pictures = process.argv[2];
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
let failed = 0;
function check(what, ok, seen = "") {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${seen}`}`);
}
async function until(what, test, patience = 8000) {
  const start = Date.now();
  let seen;
  while (Date.now() - start < patience) {
    seen = await test().catch((e) => ({ error: e.message }));
    if (seen === true) return check(what, true);
    await sleep(100);
  }
  check(what, false, JSON.stringify(seen));
}

/** The page, through WebView2's debugging port, which only this test switches on. */
async function attach() {
  for (let i = 0; i < 60; i++, await sleep(250)) {
    const pages = await fetch(`http://127.0.0.1:${DEBUG}/json`).then((r) => r.json()).catch(() => []);
    const page = pages.find((p) => p.type === "page");
    if (!page) continue;
    const socket = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((done, fail) => ((socket.onopen = done), (socket.onerror = fail)));
    const waiting = new Map();
    const errors = [];
    let last = 0;
    socket.onmessage = ({ data }) => {
      const message = JSON.parse(data);
      if (message.id) waiting.get(message.id)(message.result ?? message);
      else if (message.method === "Runtime.exceptionThrown") errors.push(data);
      else if (message.params?.entry?.level === "error") errors.push(data);
    };
    const send = (method, params = {}) =>
      new Promise((done) => {
        waiting.set(++last, done);
        socket.send(JSON.stringify({ id: last, method, params }));
      });
    await send("Runtime.enable");
    await send("Log.enable");
    const run = async (expression) => {
      const options = { expression, awaitPromise: true, returnByValue: true, userGesture: true };
      const r = await send("Runtime.evaluate", options);
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description);
      return r.result.value;
    };
    return { send, run, errors };
  }
  throw new Error("the window never opened its debugging port");
}

const cli = spawn("target/release/aria-cli.exe", ["peer"]);
const said = [];
cli.stdout.on("data", (d) => said.push(...String(d).split(/\r?\n/).filter(Boolean)));
cli.stderr.on("data", (d) => console.log("peer:", String(d).trim()));
await until("the stand-in is ready", async () => said.includes("ready") || said);

const env = {
  ...process.env,
  ARIA_PROFILE: "test listener",
  ARIA_IP: "127.0.0.1",
  ARIA_STAY_OPEN: "1",
  ARIA_PLACE: "test sender 1=127.0.0.1:47801",
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG}`,
};
const app = spawn("target/release/aria.exe", [], { env });
app.stderr.on("data", (d) => console.log("app:", String(d).trim()));
const exited = new Promise((done) => app.on("exit", (code) => done(code)));

try {
  const page = await attach();
  const text = () => page.run("document.body.innerText");
  const shows = (words, yes = true) => async () => {
    const all = await text();
    return all.includes(words) === yes || all;
  };
  const label = (words) => `[...document.querySelectorAll("button, input")].find((b) =>
    (b.getAttribute("aria-label") ?? b.textContent) === ${JSON.stringify(words)} && b.offsetParent)`;
  const click = (words) => page.run(`${label(words)}.click()`);
  const picture = async (name) => {
    if (!pictures) return;
    await sleep(300);
    const { data } = await page.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(pictures, `${name}.png`), Buffer.from(data, "base64"));
  };

  await sleep(500);
  const second = spawn("target/release/aria.exe", [], { env });
  const code = await new Promise((done) => second.on("exit", done));
  check("starting it again only opens the popover of the first", code === 0, code);
  await until("which then has the focus", async () => (await page.run("document.hasFocus()")) || "no focus");

  await until("both paired computers are listed", async () => {
    const all = await text();
    return (all.includes("test sender 1") && all.includes("test sender 2")) || all;
  });
  await picture("1-off");
  const height = await page.run("innerHeight - document.querySelector('main').offsetHeight");
  check("the window is as high as its content", Math.abs(height) <= 1, height);

  await click("Hear test sender 1");
  await until("switching it on plays it", shows("Playing in"));
  const slider = label("test sender 1 volume");
  await page.run(`{ const s = ${slider}; s.focus(); s.value = 60;
    s.dispatchEvent(new Event("input")); s.dispatchEvent(new Event("change")); }`);
  // It remembers whether it was open, also from an earlier run.
  if (!(await page.run(`${label("Details")}.ariaExpanded === "true"`))) await click("Details");
  await until("details show the delay", async () => /\d+ ms delay/.test(await text()) || text());
  await sleep(700);
  const kept = `document.activeElement === ${slider} && ${slider}.value + " " + ${slider}.getAttribute("aria-valuetext")`;
  check("focus and volume survive updates", (await page.run(kept)) === "60 60 percent", await page.run(kept));
  await picture("2-hearing");

  await click("Hear test sender 2");
  await until("one that is off says so", shows("Asleep or on another network"), 15000);
  await click("Hear test sender 2");
  await until("and is quiet again when switched off", shows("Asleep", false));

  cli.stdin.write("ask\n");
  await until("a request appears", shows("Let test sender 1 hear this computer?"));
  check("nothing is shared before Allow", !said.includes("hearing the app"), said);
  await picture("3-asked");
  await click("Not now");
  await until("not now removes it", shows("Let test sender 1", false));
  cli.stdin.write("ask\n");
  await until("and answers no", async () => said.at(-1) === "asked: Ok(No)" || said);

  await click("More options");
  await picture("4-more");
  await click("test sender 1 may hear this computer");
  cli.stdin.write("ask\n");
  await until("once allowed, it hears this computer", shows("test sender 1 is hearing this computer"));
  await until("and the stand-in agrees", async () => said.includes("hearing the app") || said);
  await picture("5-heard");
  await click("Stop");
  await until("Stop stops it", async () => said.includes("the app stopped") || said);
  await until("and says so", shows("can't hear this computer for now"));

  await click("Hear test sender 1");
  await until("switching off tells the other side", async () => said.includes("tone ended: Ok(())") || said);
  await click("Remove test sender 2");
  await until("removing asks first", shows("Remove test sender 2?"));
  await click("Remove");
  await until("and then removes", shows("test sender 2", false));

  // Pairing: this side calls, then it is called.
  const say = (line) => cli.stdin.write(`${line}\n`);
  const heard = (line, from = 0) => async () => said.slice(from).includes(line) || said.slice(from);
  const shown = () => page.run("document.querySelector('.digits')?.textContent.replace(' ', '') ?? ''");
  const sameDigits = (from) => async () => {
    const there = said.slice(from).find((l) => l.startsWith("digits "))?.slice(7);
    const here = await shown();
    return (/^\d{6}$/.test(there ?? "") && here === there) || { here, there };
  };
  const removeIt = async () => {
    if (await page.run("document.getElementById('menu').hidden")) await click("More options");
    await until("removing it", async () => (await page.run(`!!${label("Remove test sender 1")}`)) || "no button");
    await click("Remove test sender 1");
    await click("Remove");
    await until("leaves nobody", shows("No paired computers yet"));
  };
  let mark = said.length;
  const since = () => (mark = said.length);

  await removeIt();
  say("call");
  await until("nobody can pair before the user wants to", heard("called: NotTrusted", mark));
  await click("Connect a computer");
  await until("the other computer is listed", async () => (await page.run(`!!${label("Connect test sender 1")}`)) || text());
  await picture("6-found");
  await page.run(`${label("Connect test sender 1")}.focus()`);
  await click("Connect test sender 1");
  await until("it waits until pairing is started there", shows("Connecting to test sender 1"));
  check("and shows no number yet", (await shown()) === "", await shown());
  const focused = await page.run("document.activeElement.textContent");
  check("Cancel now has the focus", focused === "Cancel", focused);
  await sleep(1000);
  since();
  say("door");
  await until("both show the same number", sameDigits(mark));
  await picture("7-digits");
  say("match");
  await sleep(500);
  check("one yes is not enough", (await shown()) !== "" && !said.slice(mark).some((l) => l.startsWith("paired")), said);
  await click("They match");
  await until("both say yes: paired", heard("paired: Ok(true)", mark));
  await until("and whoever chose Connect asks to hear the other", heard("the app wants to hear this", mark));
  await until("and plays it", async () => /\d+ ms delay/.test(await text()) || text());
  await until("which is switched on", async () =>
    (await page.run(`${label("Hear test sender 1")}.ariaChecked`)) === "true" || text());

  await removeIt();
  await until("removing it ends its sound", async () => said.slice(mark).includes("tone ended: Ok(())") || said);
  await click("Connect a computer");
  since();
  say("call");
  await until("called by the other: the same number", sameDigits(mark));
  await click("Cancel");
  say("match");
  await until("Cancel is a no", async () => said.slice(mark).some((l) => l.startsWith("paired: Err")) || said);
  await until("and nobody is paired", shows("No paired computers yet"));

  await click("Connect a computer");
  since();
  say("call");
  await until("again a number", sameDigits(mark));
  say("no");
  await until("a no there is shown here at once", shows("It was cancelled on test sender 1."));
  await picture("8-declined");
  await click("Try again");
  await until("trying again", shows("On the other computer"));
  since();
  say("peek");
  await until("hanging up to see other digits", heard("peeked: true", mark));
  await until("ends pairing", shows("The connection broke off."));
  say("call");
  await until("and gets no second go", heard("called: NotTrusted", mark));

  await click("Try again");
  await until("trying again", shows("On the other computer"));
  since();
  say("call");
  await until("a new number", sameDigits(mark));
  await click("They match");
  await until("waits for the other side", shows("Waiting for test sender 1"));
  say("match");
  await until("paired again", heard("paired: Ok(true)", mark));
  await until("and listed", async () => (await page.run(`!!${label("Hear test sender 1")}`)) || text());
  const on = await page.run(`${label("Hear test sender 1")}.ariaChecked`);
  check("but switched off, as the other one asked", on === "false", on);
  say("ask");
  await until("being paired does not allow hearing", shows("Let test sender 1 hear this computer?"));
  check("so nothing is shared", !said.slice(mark).includes("hearing the app"), said);

  for (const scheme of ["light", "dark"]) {
    const features = [{ name: "prefers-color-scheme", value: scheme }];
    await page.send("Emulation.setEmulatedMedia", { features });
    await picture(`9-${scheme}`);
  }
  const small = await page.run(`[...document.querySelectorAll("button, input")]
    .filter((b) => b.offsetParent && b.offsetHeight < 28).map((b) => b.outerHTML)`);
  check("everything to click is at least 28 px high", small.length === 0, small);
  const nameless = await page.run(`[...document.querySelectorAll("button, input")]
    .filter((b) => !(b.getAttribute("aria-label") ?? b.textContent).trim()).length`);
  check("everything to click has a name", nameless === 0, nameless);
  check("the page reported no errors", page.errors.length === 0, page.errors);

  const before = Date.now();
  await click("Quit Aria").catch(() => {});
  const ended = await Promise.race([exited, sleep(8000).then(() => "still running")]);
  check(`it quits (${Date.now() - before} ms)`, ended === 0, ended);
} catch (e) {
  check("the test ran to its end", false, e.stack);
} finally {
  if (app.exitCode === null) app.kill();
  cli.stdin.end(); // the stand-in then erases the throwaway keys
  await Promise.race([new Promise((done) => cli.on("exit", done)), sleep(3000)]);
}
const keys = spawnSync("cmdkey", ["/list"], { encoding: "utf8" }).stdout;
check("no test keys are left", !/test (listener|sender)/.test(keys));
console.log(failed ? `=> FAIL (${failed})` : "=> PASS");
process.exit(failed ? 1 : 0);
