// Shows what the engine reports, and passes on what the user chooses. It decides nothing itself.

import { PRODUCT, text } from "./strings.js";

type State = keyof typeof text.state;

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
}

interface Who {
  id: string;
  name: string;
}

interface View {
  output: string | null;
  paused: boolean;
  computers: Computer[];
  heardBy: Who | null;
  asking: Who[];
  problem: string | null;
}

interface Tauri {
  core: { invoke<T>(command: string, args?: object): Promise<T> };
  event: { listen<T>(event: string, handler: (e: { payload: T }) => void): Promise<unknown> };
}

const { core, event } = (window as unknown as { __TAURI__: Tauri }).__TAURI__;
const act = (action: string, id = "", value = 0) => void core.invoke("act", { action, id, value });

const byId = (id: string) => document.getElementById(id)!;
const popover = byId("popover");
const output = byId("output");
const details = byId("details");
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
  const hear = toggle(text.hear(c.name), (on) => act("hear", c.id, Number(on)));
  row.append(make("span", "name", c.name), hear, make("p", "state"), slider, make("p", "measures"));
  return row;
}

function fill(slider: HTMLInputElement) {
  slider.style.setProperty("--filled", `${slider.value}%`);
  slider.setAttribute("aria-valuetext", text.percent(slider.valueAsNumber));
}

function updateComputer(row: HTMLElement, c: Computer) {
  const [, hear, state, slider, measures] = row.children as unknown as [
    HTMLElement,
    HTMLElement,
    HTMLElement,
    HTMLInputElement,
    HTMLElement,
  ];
  hear.setAttribute("aria-checked", String(c.on));
  say(state, text.state[c.state](c.name));
  state.hidden = !state.textContent;
  slider.hidden = !c.on;
  if (!slider.matches(":active")) {
    slider.value = String(c.volume);
    fill(slider);
  }
  const connected = c.state === "playing" || c.state === "silent";
  measures.hidden = !detailed || !connected;
  if (!measures.hidden) {
    const [delay, buffer] = [Math.round(c.delayMs), Math.round(c.bufferMs)];
    say(measures, text.measures(delay, text.quality[c.quality]!, buffer));
  }
}

function askCard(who: Who): HTMLElement {
  const card = make("div", "card");
  const title = make("h2", "", text.askTitle(who.name));
  const buttons = make("div", "buttons");
  buttons.append(
    button(text.allow, "accent", () => act("allow", who.id, 1)),
    button(text.notNow, "", () => act("notNow", who.id)),
  );
  card.append(title, make("p", "", text.askBody), buttons);
  return card;
}

/** One sentence and one button. */
function line(words: string, label: string, onClick: () => void): HTMLElement {
  const element = make("div", "line");
  element.append(make("span", "", words), button(label, "", onClick));
  return element;
}

let latest: View | null = null;
let detailed = localStorage.getItem("details") === "true";
let removing = "";

function show(view: View) {
  latest = view;
  say(output, view.output ? text.playingIn(view.output) : PRODUCT);

  const alerts: { key: string; create: () => HTMLElement }[] = view.asking.map((who) => ({
    key: `ask ${who.id}`,
    create: () => askCard(who),
  }));
  if (view.paused) {
    const create = () => line(text.pausedOutput, text.playHere, () => act("playHere"));
    alerts.push({ key: "paused", create });
  }
  if (view.problem) {
    const words = view.problem;
    alerts.push({ key: `problem ${words}`, create: () => make("p", "problem", words) });
  }
  if (!view.computers.length && !view.problem) {
    alerts.push({ key: "none", create: () => make("p", "", text.none) });
  }
  keep(byId("alerts"), alerts, (a) => a.key, (a) => a.create());
  keep(byId("computers"), view.computers, (c) => c.id, computerRow, updateComputer);

  const stopped = view.computers.filter((c) => c.stopped);
  const lines = [
    ...(view.heardBy ? [{ who: view.heardBy, heard: true }] : []),
    ...stopped.map((who) => ({ who, heard: false })),
  ];
  keep(
    byId("sharing"),
    lines,
    (l) => `${l.heard} ${l.who.id}`,
    (l) =>
      l.heard
        ? line(text.heardBy(l.who.name), text.stop, () => act("stop"))
        : line(text.stopped(l.who.name), text.allow, () => act("allow", l.who.id, 1)),
  );

  details.setAttribute("aria-expanded", String(detailed));
  showMenu(view);
}

function showMenu(view: View) {
  const entries = [
    ...(view.computers.length ? ["title"] : []),
    ...view.computers.map((c) => c.id),
    "quit",
  ];
  const find = (id: string) => view.computers.find((c) => c.id === id);
  // A row asking "are you sure?" is a different one, so it has a different key.
  keep(
    menu,
    entries,
    (id) => (id === removing ? `sure ${id}` : id),
    (id) => {
      const c = find(id);
      if (id === "title") return make("h2", "", text.mayHear);
      if (!c) return button(text.quit, "plain", () => void core.invoke("quit"));
      const row = make("div", "line");
      if (id === removing) {
        const done = (sure: boolean) => () => {
          removing = "";
          if (sure) act("forget", id);
          if (latest) show(latest);
        };
        row.append(
          make("span", "", text.removeSure(c.name)),
          button(text.remove, "", done(true)),
          button(text.cancel, "", done(false)),
        );
        return row;
      }
      const remove = button(text.remove, "", () => {
        removing = id;
        if (latest) show(latest);
        menu.querySelector<HTMLElement>(`[data-key="sure ${id}"] button:last-child`)?.focus();
      });
      remove.setAttribute("aria-label", text.removeOne(c.name));
      const may = toggle(text.mayHearOne(c.name), (on) => act("allow", id, Number(on)));
      row.append(make("span", "", c.name), remove, may);
      return row;
    },
    (row, id) => {
      const c = find(id);
      if (c) row.querySelector(".switch")?.setAttribute("aria-checked", String(c.allowed));
    },
  );
}

say(details, text.details);
say(more, "⋯");
more.setAttribute("aria-label", text.more);
details.addEventListener("click", () => {
  detailed = !detailed;
  localStorage.setItem("details", String(detailed));
  if (latest) show(latest);
});
const openMenu = (open: boolean) => {
  menu.hidden = !open;
  removing = "";
  more.setAttribute("aria-expanded", String(open));
  if (latest) show(latest);
};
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
void event.listen("closed", () => openMenu(false));
void core.invoke<View>("view").then(show);
