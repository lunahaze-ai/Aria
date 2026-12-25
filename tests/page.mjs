// What the window tests share.
export const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
let failed = 0;
export function check(what, ok, seen = "") {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${seen}`}`);
}
export async function until(what, test, patience = 8000) {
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
export async function attach(port) {
  for (let i = 0; i < 60; i++, await sleep(250)) {
    const pages = await fetch(`http://127.0.0.1:${port}/json`).then((r) => r.json()).catch(() => []);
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

export function verdict() {
  console.log(failed ? `=> FAIL (${failed})` : "=> PASS");
  process.exit(failed ? 1 : 0);
}
