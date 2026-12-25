// Shows what the engine reports, and passes on what the user chooses. It decides nothing itself.

import { PRODUCT, text } from "./strings.js";

type State = keyof typeof text.state;
type Stage = keyof typeof text.pairing;

interface Computer {
  id: string;
  name: string;
  on: boolean;
  volume: number;
  state: State;
  delayMs: number;
  bufferMs: number;
  quality: number;
  allowed: boolean;
  stopped: boolean;
  /** It was told no, and still asks. */
  wants: boolean;
}

interface Who {
  id: string;
  name: string;
}

interface Pairing {
  stage: Stage;
  name: string;
  digits: string | null;
  asked: boolean;
  found: string[];
  known: string[];
}

interface View {
  output: string | null;
  paused: boolean;
  computers: Computer[];
  heardBy: Who | null;
  asking: Who[];
  pairing: Pairing | null;
  problem: string | null;
  update: Update;
  /** Null where this cannot be chosen. */
  startup: boolean | null;
  /** It was switched on just now, by itself. */
  startupIsNews: boolean;
}

type UpdateStage = keyof typeof text.update;

interface Update {
  stage: UpdateStage | "off";
  version: string;
  next: string;
  percent: number;
  later: boolean;
  updated: boolean;
}

interface Tauri {
  core: { invoke<T>(command: string, args?: object): Promise<T> };
  event: { listen<T>(event: string, handler: (e: { payload: T }) => void): Promise<unknown> };
}

const { core, event } = (window as unknown as { __TAURI__: Tauri }).__TAURI__;
const act = (action: string, id = "", value = 0) => void core.invoke("act", { action, id, value });

const update = (action: string) => void core.invoke("update", { action });

const byId = (id: string) => document.getElementById(id)!;
const popover = byId("popover");
const output = byId("output");
const more = byId("more");
const menu = byId("menu");

/** Changes only what differs, so that Narrator does not read things twice. */
function say(element: Element, words: string) {
  if (element.textContent !== words) element.textContent = words;
}

function make<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className = "",
  words = "",
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  element.className = className;
  element.textContent = words;
  return element;
}

function button(words: string, className: string, onClick: () => void) {
  const element = make("button", className, words);
  element.addEventListener("click", onClick);
  return element;
}

/** A switch that answers at once; the engine's next report then confirms it. */
function toggle(label: string, onChange: (on: boolean) => void) {
  const element = make("button", "switch");
  element.setAttribute("role", "switch");
  element.setAttribute("aria-label", label);
  element.addEventListener("click", () => {
    const on = element.getAttribute("aria-checked") !== "true";
    element.setAttribute("aria-checked", String(on));
    onChange(on);
  });
  return element;
}

/**
 * Keeps one element per item, so that focus and a slider being dragged survive every update.
 * An item is named by its key.
 */
function keep<T>(
  parent: Element,
  items: T[],
  key: (item: T) => string,
  create: (item: T) => HTMLElement,
  update: (element: HTMLElement, item: T) => void = () => {},
) {
  const old = new Map([...parent.children].map((c) => [(c as HTMLElement).dataset.key!, c]));
  items.forEach((item, i) => {
    let element = old.get(key(item)) as HTMLElement | undefined;
    old.delete(key(item));
    if (!element) {
      element = create(item);
      element.dataset.key = key(item);
    }
    if (parent.children[i] !== element) parent.insertBefore(element, parent.children[i] ?? null);
    update(element, item);
  });
  for (const element of old.values()) element.remove();
}

/** What there is to say about a computer: usually nothing. */
interface Note {
  words: string;
  button?: { label: string; name: string; action: string };
}

/** Since when each connection has been poor. A short dip is not worth moving the page for. */
const poorSince = new Map<string, number>();
function isWeak({ id, quality }: Computer): boolean {
  if (quality > 0) poorSince.delete(id);
  else if (!poorSince.has(id)) poorSince.set(id, Date.now());
  return Date.now() - (poorSince.get(id) ?? Infinity) > 10_000;
}

function notesOf(c: Computer, view: View): Note[] {
  const weak = c.state === "playing" && isWeak(c);
  const words = weak ? text.weak : text.state[c.state](c.name);
  const notes: Note[] = words ? [{ words }] : [];
  if (view.heardBy?.id === c.id) {
    const stop = { label: text.stop, name: text.stopOne(c.name), action: "stop" };
    notes.push({ words: text.listening, button: stop });
  } else if (c.wants) {
    const allow = { label: text.allow, name: text.allowOne(c.name), action: "allow" };
    notes.push({ words: text.wants, button: allow });
  }
  return notes;
}

const isConnected = (c: Computer) => c.state === "playing" || c.state === "silent";

function computerRow(c: Computer): HTMLElement {
  const row = make("div", "computer");
  const slider = make("input", "volume");
  slider.type = "range";
  slider.max = "100";
  slider.step = "5";
  slider.setAttribute("aria-label", text.volume(c.name));
  const moved = (action: string) => () => {
    fill(slider);
    act(action, c.id, slider.valueAsNumber);
  };
  slider.addEventListener("input", moved("volume"));
  slider.addEventListener("change", moved("saveVolume"));
  const note = make("div", "note");
  note.setAttribute("aria-live", "polite");
  const listen = toggle(text.listenTo(c.name), (on) => act("hear", c.id, Number(on)));
  row.append(make("span", "name", c.name), listen, note, slider);
  return row;
}

function fill(slider: HTMLInputElement) {
  slider.style.setProperty("--filled", `${slider.value}%`);
  slider.setAttribute("aria-valuetext", text.percent(slider.valueAsNumber));
}

function updateComputer(row: HTMLElement, c: Computer, view: View) {
  const listen = row.querySelector<HTMLElement>(".switch")!;
  const slider = row.querySelector<HTMLInputElement>(".volume")!;
  const note = row.querySelector(".note")!;
  listen.setAttribute("aria-checked", String(c.on));
  // Only when there is something to turn up or down.
  slider.hidden = !(isConnected(c) || c.state === "reconnecting");
  if (!slider.matches(":active")) {
    slider.value = String(c.volume);
    fill(slider);
  }
  const hadFocus = note.contains(document.activeElement);
  keep(
    note,
    notesOf(c, view),
    (n) => `${n.words} ${n.button?.action}`,
    ({ words, button: b }) => {
      if (!b) return make("p", "", words);
      return line(words, b.label, () => act(b.action, c.id), b.name);
    },
  );
  if (hadFocus && !note.contains(document.activeElement)) {
    (note.querySelector("button") ?? listen).focus();
  }
}

function card(title: string, body: string, ...rest: HTMLElement[]): HTMLElement {
  const element = make("div", "card");
  element.append(make("h2", "", title), ...(body ? [make("p", "", body)] : []), ...rest);
  return element;
}

function buttons(...all: HTMLElement[]): HTMLElement {
  const element = make("div", "buttons");
  element.append(...all);
  return element;
}

function askCard(who: Who, listening: boolean): HTMLElement {
  const body = listening ? `${text.askBody} ${text.askSwap(who.name)}` : text.askBody;
  const allow = button(text.allow, "accent", () => act("allow", who.id));
  const notNow = button(text.notNow, "", () => act("notNow", who.id));
  return card(text.askTitle(who.name), body, buttons(allow, notNow));
}

const hasEnded = (stage: Stage) =>
  stage === "declined" || stage === "expired" || stage === "interrupted";

/** A new card for each stage; only the list of computers changes within one. */
function pairCard({ stage, name, digits, asked }: Pairing): HTMLElement {
  const comparing = stage === "compare";
  const allowing = comparing && asked;
  const [title, body] = allowing ? text.asked(name) : text.pairing[stage](name);
  const middle: HTMLElement[] = [];
  if (digits) {
    const number = make("p", "digits", `${digits.slice(0, 3)} ${digits.slice(3)}`);
    number.setAttribute("role", "img"); // so that it is read digit by digit
    number.setAttribute("aria-label", [...digits].join(" "));
    middle.push(number);
  }
  if (stage === "looking") middle.push(make("div", "found"));
  const choices: HTMLElement[] = [];
  if (comparing) {
    choices.push(button(allowing ? text.allow : text.yes, "accent", () => act("digitsMatch")));
  }
  if (hasEnded(stage)) choices.push(button(text.tryAgain, "", () => act("pair")));
  const close = hasEnded(stage) ? text.close : comparing && !allowing ? text.no : text.cancel;
  choices.push(button(close, "", () => act("stopPairing")));
  const element = card(title, body, ...middle, buttons(...choices));
  element.classList.add("pairing");
  return element;
}

function updatePairCard(element: HTMLElement, { found, known }: Pairing) {
  const list = element.querySelector(".found");
  if (!list) return;
  const items = [
    ...found.map((name) => ({ name, isNew: true })),
    ...known.map((name) => ({ name, isNew: false })),
    ...(found.length ? [] : [{ name: "", isNew: true }]),
  ];
  keep(
    list,
    items,
    (item) => `${item.isNew} ${item.name}`,
    ({ name, isNew }) => {
      if (!name) return make("p", "", text.looking);
      if (isNew) return line(name, text.listen, () => act("pairWith", name), text.listenTo(name));
      const row = make("div", "line");
      row.append(make("span", "", name), make("span", "aside", text.added));
      return row;
    },
  );
}

/** One sentence and one button. `name` is the button's full name for Narrator. */
function line(words: string, label: string, onClick: () => void, name = label): HTMLElement {
  const element = make("div", "line");
  const action = button(label, "", onClick);
  action.setAttribute("aria-label", name);
  element.append(make("span", "", words), action);
  return element;
}

function startupRow(news?: "news"): HTMLElement {
  const row = make("div", "line");
  const words = make("span", "", text.startup);
  if (news) words.append(make("small"));
  const change = toggle(text.startup, async (on) => {
    startsWithWindows(row, await core.invoke<boolean>("start_with_windows", { on }));
  });
  row.append(words, change);
  return row;
}

function startsWithWindows(row: HTMLElement, on: boolean) {
  row.querySelector(".switch")!.setAttribute("aria-checked", String(on));
  const small = row.querySelector("small");
  if (small) say(small, text.startupNews(on));
}

/** The only place where an update asks for attention: once it is ready, or the user started it. */
function updateNews(view: View): { key: string; create: () => HTMLElement } | null {
  const { stage, version, next, later, updated } = view.update;
  if (stage === "ready" && !later) {
    const connected = view.heardBy || view.computers.some(isConnected);
    const small = connected ? text.updateStops : text.updateRestarts;
    const create = () => {
      const row = line(text.updateReady(next), text.update.ready(next)[1]!, () => update("install"));
      row.querySelector("span")!.append(make("small", "", small));
      row.append(button(text.later, "", () => update("later")));
      return row;
    };
    return { key: `update ready ${next} ${small}`, create };
  }
  if (stage === "installing") {
    return { key: "update installing", create: () => make("p", "", text.update.installing(next)[0]) };
  }
  if (stage === "notInstalled" && !later) {
    const create = () => {
      const row = line(text.updateFailed, text.tryAgain, () => update("install"));
      row.append(button(text.later, "", () => update("later")));
      return row;
    };
    return { key: "update failed", create };
  }
  if (updated) return { key: "updated", create: () => make("p", "", text.updated(version)) };
  return null;
}

const updateActions: Partial<Record<UpdateStage | "off", string>> = {
  unknown: "check",
  latest: "check",
  available: "download",
  downloading: "cancel",
  ready: "install",
  unreachable: "download",
  damaged: "download",
  notInstalled: "install",
};

let latest: View | null = null;
let removing = "";

function show(view: View) {
  latest = view;
  const { pairing } = view;
  say(output, view.output && view.computers.some(isConnected) ? text.playingIn(view.output) : PRODUCT);

  type Alert = { key: string; create: () => HTMLElement; update?: (e: HTMLElement) => void };
  const alerts: Alert[] = view.asking.map((who) => {
    const listening = view.computers.some((c) => c.id === who.id && c.on);
    return { key: `ask ${who.id} ${listening}`, create: () => askCard(who, listening) };
  });
  if (view.paused) {
    const create = () => line(text.pausedOutput, text.playHere, () => act("playHere"));
    alerts.push({ key: "paused", create });
  }
  if (view.problem) {
    const words = view.problem;
    alerts.push({ key: `problem ${words}`, create: () => make("p", "problem", words) });
  }
  if (pairing) {
    alerts.push({
      key: `pair ${pairing.stage} ${pairing.name}`,
      create: () => pairCard(pairing),
      update: (element) => updatePairCard(element, pairing),
    });
  } else if (!view.computers.length && !view.problem) {
    alerts.push({ key: "none", create: () => button(text.add, "wide", add) });
  }
  const news = updateNews(view);
  const allNews: Alert[] = news ? [news] : [];
  if (view.startupIsNews && view.startup !== null) {
    const on = view.startup;
    allNews.push({
      key: "startup",
      create: () => startupRow("news"),
      update: (row) => startsWithWindows(row, on),
    });
  }
  keep(byId("news"), allNews, (n) => n.key, (n) => n.create(), (e, n) => n.update?.(e));
  const pairingHadFocus = document.activeElement?.closest(".pairing");
  keep(byId("alerts"), alerts, (a) => a.key, (a) => a.create(), (e, a) => a.update?.(e));
  // The next card takes over the focus, on the button that does no harm.
  if (pairingHadFocus && !pairingHadFocus.isConnected) {
    document.querySelector<HTMLElement>(".pairing .buttons button:last-child")?.focus();
  }
  keep(byId("computers"), view.computers, (c) => c.id, computerRow, (row, c) =>
    updateComputer(row, c, view),
  );
  showMenu(view);
}

const add = () => {
  act("pair");
  openMenu(false);
};

const permission = (c: Computer) => (c.allowed ? "allowed" : c.stopped ? "blocked" : "asks");

/** What is rarely needed: who may listen, how good the connection is, and removing. */
function showMenu(view: View) {
  const canAdd = view.computers.length > 0 && !view.pairing;
  type Entry = Computer | "add" | "startup" | "update" | "quit";
  const entries: Entry[] = [...view.computers];
  if (canAdd) entries.push("add");
  if (view.startup !== null) entries.push("startup");
  entries.push("update", "quit");
  const hadFocus = document.activeElement?.closest<HTMLElement>("#menu > *")?.dataset.key;
  const id = (key: string) => key.split(" ")[0]!;
  keep(
    menu,
    entries,
    // A row that looks different is a different one, so it has a different key.
    (e) => (e === "update" ? `update ${view.update.stage}` : typeof e === "string" ? e : `${e.id} ${e.id === removing ? "sure" : permission(e)}`),
    (e) => {
      if (e === "quit") return button(text.quit, "plain", () => void core.invoke("quit"));
      if (e === "add") {
        return button(text.add, "plain", add);
      }
      if (e === "startup") {
        return startupRow();
      }
      if (e === "update") {
        const { stage, version, next, percent } = view.update;
        const row = make("div", "line");
        const words = make("span", "", text.version(version));
        row.append(words);
        if (stage === "off") return row;
        const [, label] = text.update[stage](next, percent);
        words.append(make("small"));
        const action = updateActions[stage];
        if (label && action) row.append(button(label, "", () => update(action)));
        return row;
      }
      const ask = (which: string) => () => {
        removing = which;
        if (latest) show(latest);
      };
      const row = make("div", "line");
      if (e.id === removing) {
        const sure = button(text.remove, "", () => {
          act("forget", e.id);
          ask("")();
        });
        row.append(make("span", "", text.removeSure(e.name)), sure, button(text.cancel, "", ask("")));
        return row;
      }
      const words = make("span", "", e.name);
      words.append(make("small"));
      const change = e.allowed
        ? button(text.block, "", () => act("stop", e.id))
        : button(text.allow, "", () => act("allow", e.id));
      change.setAttribute("aria-label", (e.allowed ? text.blockOne : text.allowOne)(e.name));
      const remove = button(text.remove, "", ask(e.id));
      remove.setAttribute("aria-label", text.removeOne(e.name));
      row.append(words, change, remove);
      return row;
    },
    (row, e) => {
      if (e === "startup") {
        startsWithWindows(row, view.startup!);
      }
      const small = row.querySelector("small");
      const { stage, next, percent } = view.update;
      if (e === "update" && small && stage !== "off") say(small, text.update[stage](next, percent)[0]!);
      if (typeof e === "string" || !small) return;
      const parts = [text[permission(e)]];
      if (isConnected(e)) {
        parts.push(text.measures(text.quality[e.quality]!, Math.round(e.delayMs)));
      }
      say(small, parts.join(" · "));
    },
  );
  // A row that takes the place of the one just used gets its focus, on the harmless button.
  if (hadFocus && !menu.contains(document.activeElement)) {
    const next = [...menu.children].find((c) => id((c as HTMLElement).dataset.key!) === id(hadFocus));
    const choices = next?.querySelectorAll<HTMLElement>("button");
    choices?.[removing ? choices.length - 1 : 0]?.focus();
  }
}

/** The menu takes the place of the computers, so that nothing is on the screen twice. */
const openMenu = (open: boolean) => {
  menu.hidden = !open;
  byId("computers").hidden = byId("news").hidden = open;
  removing = "";
  say(more, open ? text.done : "⋯");
  more.setAttribute("aria-label", open ? text.done : text.more);
  more.setAttribute("aria-expanded", String(open));
  if (latest) show(latest);
};
openMenu(false);
more.addEventListener("click", () => openMenu(menu.hidden === true));
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") void core.invoke("hide");
});
document.addEventListener("contextmenu", (e) => e.preventDefault());

// The window is exactly as high as its content.
new ResizeObserver(() => {
  void core.invoke("fit", { height: Math.ceil(popover.getBoundingClientRect().height) });
}).observe(popover);

void event.listen<View>("view", (e) => show(e.payload));
void event.listen("closed", () => {
  poorSince.clear();
  openMenu(false);
  // Old news the next time.
  if (latest?.update.updated) update("seen");
  if (latest?.pairing && hasEnded(latest.pairing.stage)) act("stopPairing");
});
void core.invoke<View>("view").then(show);
