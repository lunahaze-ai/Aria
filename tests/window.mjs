// Clicks through the real tray app, with a stand-in for the other computer. Windows only.
//
//   cargo build --release && cargo build --release -p aria
//   node tests/window.mjs [folder for pictures]
//
// Your own Aria may keep running. The popover stays open during the test, also when another window is used. It uses throwaway keys, stays on 127.0.0.1 and plays a quiet tone.
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { attach, check, sleep, until, verdict } from "./page.mjs";

const DEBUG = 9333;
const pictures = process.argv[2];
const built = process.env.ARIA_BUILT ?? "target/release";
const temp = mkdtempSync(join(tmpdir(), "aria-window-"));

const LIST = "HKCU\\Software\\io.github.lunahaze-ai.aria.test";
const registry = (...args) => spawnSync("reg", args, { encoding: "utf8" }).stdout;
registry("delete", LIST, "/f");
const known = join(process.env.LOCALAPPDATA, "io.github.lunahaze-ai.aria.test", "startup");
rmSync(known, { force: true });

const cli = spawn(join(built, "aria-cli.exe"), ["peer"]);
const said = [];
cli.stdout.on("data", (d) => said.push(...String(d).split(/\r?\n/).filter(Boolean)));
cli.stderr.on("data", (d) => console.log("peer:", String(d).trim()));
await until("the stand-in is ready", async () => said.includes("ready") || said);

/** The page does not know whether its window is hidden, but Windows does. */
const visible = async (pid = app.pid) => {
  const ask = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tests/popover.ps1", String(pid)];
  return spawnSync("powershell", ask, { encoding: "utf8" }).stdout.trim();
};
const ID = "io.github.lunahaze-ai.aria.test";
const notices = (...more) => {
  const ask = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tests/notice.ps1", ID, ...more];
  return spawnSync("powershell", ask, { encoding: "utf8" }).stdout.trim();
};
notices("-Clear"); // from a test that was cut off
const env = {
  ...process.env,
  ARIA_PROFILE: "test listener",
  ARIA_IP: "127.0.0.1",
  ARIA_STAY_OPEN: "1",
  ARIA_PLACE: "test sender 1=127.0.0.1:47805",
  ARIA_PORT: "47804",
  TMP: temp,
  TEMP: temp,
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG}`,
};
const app = spawn(join(built, "aria.exe"), [], { env });
app.stderr.on("data", (d) => console.log("app:", String(d).trim()));
const exited = new Promise((done) => app.on("exit", (code) => done(code)));

try {
  const page = await attach(DEBUG);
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
  const second = spawn(join(built, "aria.exe"), [], { env });
  const code = await new Promise((done) => second.on("exit", done));
  check("starting it again only opens the popover of the first", code === 0, code);
  await until("which then has the focus", async () => (await page.run("document.hasFocus()")) || "no focus");

  await until("both paired computers are listed", async () => {
    const all = await text();
    return (all.includes("test sender 1") && all.includes("test sender 2")) || all;
  });
  // In the tests' own list, which Windows does not read.
  const starts = () => page.run(`${label("Start with Windows")}.ariaChecked`);
  const command = () => registry("query", `${LIST}\\Run`, "/v", "Aria").match(/REG_SZ\s+(.*?)\r?\n/)?.[1];
  const start = (...args) => new Promise((done) => spawn(join(built, "aria.exe"), args, { env }).on("exit", done));
  const closeAndOpen = async () => {
    await page.run(`window.__TAURI__.core.invoke("hide")`);
    await until("the popover closes", async () => (await visible()) === "hidden" || visible());
    await start();
    await until("and opens again", async () => (await visible()) === "visible" || visible());
  };
  await until("with a computer added, Aria starts with Windows and says so", shows("Aria is ready after every restart."));
  check("with the switch beside it", (await starts()) === "true", await starts());
  check("and Windows knows", /^"[^"]+aria\.exe" --quiet$/i.test(command() ?? ""), command());
  await picture("0-startup");
  await closeAndOpen();
  await until("it says so only once", shows("Start with Windows", false));
  const rest = (await text()).split(/\n+/).filter(Boolean).join("|");
  check("at rest there are only names", rest === "Aria|⋯|test sender 1|test sender 2", rest);
  await picture("1-off");
  const height = await page.run("innerHeight - document.querySelector('main').offsetHeight");
  check("the window is as high as its content", Math.abs(height) <= 1, height);

  await click("Listen to test sender 1");
  await until("switching it on plays it", shows("Playing in "));
  const slider = label("test sender 1 volume");
  await page.run(`{ const s = ${slider}; s.focus(); s.value = 60;
    s.dispatchEvent(new Event("input")); s.dispatchEvent(new Event("change")); }`);
  await sleep(700);
  const kept = `document.activeElement === ${slider} && ${slider}.value + " " + ${slider}.getAttribute("aria-valuetext")`;
  check("focus and volume survive updates", (await page.run(kept)) === "60 60 percent", await page.run(kept));
  await picture("2-hearing");
  await click("More options");
  await until("the menu shows the delay", async () => /(Good|Fair|Poor), \d+ ms/.test(await text()) || text());
  await picture("2-menu");
  await click("Done");

  await click("Listen to test sender 2");
  await until("one that is off says so", shows("Asleep or on another network"), 15000);
  await click("Listen to test sender 2");
  await until("and is quiet again when switched off", shows("Asleep", false));

  await page.run(`window.__TAURI__.core.invoke("hide")`);
  await until("closed again", async () => (await visible()) === "hidden" || visible());
  cli.stdin.write("ask\n");
  const notice = "test sender 1 wants to listen to this computer|Open Aria to allow it, or not.";
  await until("while closed, a request is one notification", async () => notices() === notice || notices());
  check("and opens nothing by itself", (await visible()) === "hidden", await visible());
  const clicked = notices("-Click"); // it stays on the screen for 5 s
  if (clicked.endsWith("clicked")) {
    await until("clicking it opens the popover", async () => (await visible()) === "visible" || visible());
  } else {
    console.log(`skip clicking the notification: ${clicked}`); // Windows' "Do not disturb" hides it
    await start();
  }
  await until("which takes the notification away", async () => notices() === "" || notices());
  cli.stdin.write("ask\n");
  await until("a request appears", shows("Let test sender 1 listen to this computer?"));
  await until("and says that the sound changes direction", shows("You stop listening to test sender 1."));
  check("nothing is shared before Allow", !said.includes("hearing the app"), said);
  await picture("3-asked");
  check("with the popover open there is no notification", notices() === "", notices());
  await click("Not now");
  await until("not now removes it", shows("Let test sender 1", false));
  cli.stdin.write("ask\n");
  await until("and answers no", async () => said.at(-1) === "asked: Ok(No)" || said);
  await until("which can still be changed", shows("Wants to listen to this computer"));
  await click("Allow test sender 1");
  cli.stdin.write("ask\n");
  await until("once allowed, it hears this computer", shows("Listening to this computer"));
  await until("and the stand-in agrees", async () => said.includes("hearing the app") || said);
  await until("so this one stops hearing it", async () =>
    (await page.run(`${label("Listen to test sender 1")}.ariaChecked`)) === "false" || text());
  await until("and tells it so", async () => said.includes("tone ended: Ok(())") || said);
  await until("nor says that anything plays here", shows("Playing in", false));
  await picture("5-heard");
  await page.run(`${label("Stop test sender 1")}.focus()`);
  await click("Stop test sender 1");
  await until("Stop stops it", async () => said.includes("the app stopped") || said);
  await until("and the row is quiet again", shows("Listening to this computer", false));
  const next = await page.run("document.activeElement.ariaLabel");
  check("the focus stays in the row", next === "Listen to test sender 1", next);
  cli.stdin.write("ask\n");
  await until("it is refused from then on", async () => said.at(-1) === "asked: Ok(No)" || said);
  await sleep(500);
  check("without asking the user again", !(await text()).includes("Let test sender 1"), await text());
  await until("only a quiet line in its row", shows("Wants to listen to this computer"));
  await click("More options");
  await until("the menu says so too", shows("Blocked"));
  await picture("4-more");
  const switches = await page.run("[...document.querySelectorAll('#menu [role=switch]')].map((s) => s.ariaLabel).join()");
  check("the menu has one switch", switches === "Start with Windows", switches);
  await click("Start with Windows");
  await until("switching it off removes it", async () => !command() || command());
  await click("Start with Windows");
  await until("switching it on tells Windows", async () => /^"[^"]+aria\.exe" --quiet$/i.test(command() ?? "") || command());
  await sleep(500);
  check("and the switch stays on", (await starts()) === "true", await starts());
  registry("add", `${LIST}\\Explorer\\StartupApproved\\Run`, "/v", "Aria", "/t", "REG_BINARY", "/d", "030000000000000000000000", "/f");
  await until("switched off in Windows' settings, it shows that", async () => (await starts()) === "false" || starts());
  await click("Start with Windows");
  await sleep(500);
  check("and can be switched on again here", (await starts()) === "true", await starts());
  await page.run(`window.__TAURI__.core.invoke("hide")`);
  await until("the popover is closed", async () => (await visible()) === "hidden" || visible());
  await start("--quiet");
  await sleep(700);
  check("started by Windows, it opens nothing", (await visible()) === "hidden", await visible());
  await start();
  await until("started by hand, it opens", async () => (await visible()) === "visible" || visible());
  await click("More options");
  await click("Start with Windows");
  await until("switched off, it stays off when computers are added later", async () => !command() || command());
  const twice = await page.run(`[...document.querySelectorAll("#popover *")]
    .filter((e) => e.offsetParent && e.firstChild?.nodeValue === "test sender 1").length`);
  check("each computer is on the screen once", twice === 1, twice);

  let ends = said.filter((l) => l.startsWith("tone ended")).length;
  await click("Done");
  await click("Listen to test sender 1");
  await until("it can be heard again", shows("Playing in "));
  await click("Listen to test sender 1");
  await until("switching off tells the other side", async () =>
    said.filter((l) => l === "tone ended: Ok(())").length > ends || said);
  await click("More options");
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
    // The menu hides the list, so ask the page itself.
    await until("leaves nobody", async () =>
      (await page.run("!document.querySelector('.computer') && !document.querySelector('#menu small')?.closest('.line').innerText.includes('test sender')")) || text());
  };
  let mark = said.length;
  const since = () => (mark = said.length);

  await removeIt();
  say("call");
  await until("nobody can pair before the user wants to", heard("called: NotTrusted", mark));
  await click("Add a computer");
  await until("the other computer is listed", async () => (await page.run(`!!${label("Listen to test sender 1")}`)) || text());
  await picture("6-found");
  await page.run(`${label("Listen to test sender 1")}.focus()`);
  await click("Listen to test sender 1");
  await until("it waits until pairing is started there", shows("Waiting for test sender 1"));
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
  await click("Yes");
  await until("both say yes: paired", heard("paired: Ok(true)", mark));
  await until("and whoever chose Listen asks to hear the other", heard("the app wants to hear this", mark));
  await until("and plays it", shows("Playing in "));
  await until("which is switched on", async () =>
    (await page.run(`${label("Listen to test sender 1")}.ariaChecked`)) === "true" || text());

  await removeIt();
  await until("removing it ends its sound", async () => said.slice(mark).includes("tone ended: Ok(())") || said);
  await click("Add a computer");
  since();
  say("call");
  await until("called by the other: the same number", sameDigits(mark));
  await click("Cancel");
  say("match");
  await until("Cancel is a no", async () => said.slice(mark).some((l) => l.startsWith("paired: Err")) || said);
  await until("and nobody is paired", async () =>
    (await page.run(`!!${label("Add a computer")} && !${label("Listen to test sender 1")}`)) || text());

  await click("Add a computer");
  since();
  say("call");
  await until("again a number", sameDigits(mark));
  say("no");
  await until("a no there is shown here at once", shows("Cancelled on test sender 1"));
  await picture("8-declined");
  await click("Try again");
  await until("trying again", shows("Open Aria on the computer you want to listen to."));
  since();
  say("peek");
  await until("hanging up to see other digits", heard("peeked: true", mark));
  await until("ends pairing", shows("The connection was lost"));
  say("call");
  await until("and gets no second go", heard("called: NotTrusted", mark));

  await click("Try again");
  await until("trying again", shows("Open Aria on the computer you want to listen to."));
  since();
  say("call");
  await until("a new number", sameDigits(mark));
  await until("which asks for everything in one go", shows("Let test sender 1 listen to this computer?"));
  await picture("9-allow");
  await click("Allow");
  await until("waits for the other side", shows("Confirm on test sender 1"));
  check("still with the number", (await shown()).length === 6, await shown());
  say("match");
  await until("paired again", heard("paired: Ok(true)", mark));
  await until("and listed", async () => (await page.run(`!!${label("Listen to test sender 1")}`)) || text());
  const on = await page.run(`${label("Listen to test sender 1")}.ariaChecked`);
  check("but switched off, as the other one asked", on === "false", on);
  say("ask");
  await until("Allow counted for hearing too", heard("asked: Ok(Yes)", mark));
  await until("and it says who hears what", shows("Listening to this computer"));
  // Heard there, but not allowed to hear it back yet.
  say("undecided");
  await click("Listen to test sender 1");
  await until("waiting for Allow says so", shows("Choose Allow on test sender 1"));
  const sliders = await page.run("[...document.querySelectorAll('.volume')].filter((s) => s.offsetParent).length");
  check("without a volume for sound that is not there", sliders === 0, sliders);
  await click("More options");
  await picture("9-waiting");
  await click("Done");
  await click("Stop test sender 1");
  await until("until stopped", heard("the app stopped", mark));
  await click("More options");
  await until("and blocked", shows("Blocked"));
  await click("Allow test sender 1");
  await until("allowed again, it may listen", shows("May listen"));
  await click("Block test sender 1");
  await until("and can be blocked before it listens", shows("Blocked"));

  // Looking for more computers shows the ones that are there already.
  await click("Add a computer");
  await until("a computer that is there already is not missing without a word", shows("Added"));
  await click("Cancel");
  await click("Listen to test sender 1");

  // Opening Aria with nobody added yet goes straight to looking.
  await removeIt();
  await new Promise((done) => spawn(join(built, "aria.exe"), [], { env }).on("exit", done));
  await until("opening it with nobody added starts looking", shows("Open Aria on the computer you want to listen to."));
  await until("and finds the other", async () => (await page.run(`!!${label("Listen to test sender 1")}`)) || text());

  for (const scheme of ["light", "dark"]) {
    const features = [{ name: "prefers-color-scheme", value: scheme }];
    await page.send("Emulation.setEmulatedMedia", { features });
    await picture(`10-${scheme}`);
  }
  const small = await page.run(`[...document.querySelectorAll("button, input")]
    .filter((b) => b.offsetParent && b.offsetHeight < 28).map((b) => b.outerHTML)`);
  check("everything to click is at least 28 px high", small.length === 0, small);
  const nameless = await page.run(`[...document.querySelectorAll("button, input")]
    .filter((b) => !(b.getAttribute("aria-label") ?? b.textContent).trim()).length`);
  check("everything to click has a name", nameless === 0, nameless);
  check("the page reported no errors", page.errors.length === 0, page.errors);

  check("adding computers again did not switch on Start with Windows", !command(), command());

  const before = Date.now();
  await click("Quit Aria").catch(() => {});
  const ended = await Promise.race([exited, sleep(8000).then(() => "still running")]);
  check(`it quits (${Date.now() - before} ms)`, ended === 0, ended);

  const quiet = spawn(join(built, "aria.exe"), ["--quiet"], { env });
  const over = new Promise((done) => quiet.on("exit", done));
  const hidden = await attach(DEBUG);
  await sleep(1500);
  const state = await visible(quiet.pid);
  check("started by Windows, Aria opens only its icon", state === "hidden", state);
  await hidden.run(`window.__TAURI__.core.invoke("quit")`).catch(() => {});
  check("and quits as well", (await Promise.race([over, sleep(8000)])) === 0);
  if (quiet.exitCode === null) quiet.kill();
} catch (e) {
  check("the test ran to its end", false, e.stack);
} finally {
  if (app.exitCode === null) app.kill();
  cli.stdin.end(); // the stand-in then erases the throwaway keys
  await Promise.race([new Promise((done) => cli.on("exit", done)), sleep(3000)]);
}
rmSync(temp, { recursive: true, force: true });
registry("delete", LIST, "/f");
rmSync(known, { force: true });
registry("delete", `HKCU\\Software\\Classes\\AppUserModelId\\${ID}`, "/f");
const keys = spawnSync("cmdkey", ["/list"], { encoding: "utf8" }).stdout;
check("no test keys are left", !/test (listener|sender)/.test(keys));
verdict();
