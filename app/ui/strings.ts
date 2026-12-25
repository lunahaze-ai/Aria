// Every word the user sees. `name` is always another computer's name.
//
// One verb: computers "listen to" each other. Say only what the user cannot see already.

export const PRODUCT = "Aria";

const ADD = "Add a computer";

export const text = {
  // Windows numbers its devices: "Speakers (2- USB Audio)".
  playingIn: (output: string) => `Playing in ${output.replace(/\((\d+- )/, "(")}`,
  pausedOutput: "Headphones disconnected",
  playHere: "Play here instead",

  listen: "Listen",
  listenTo: (name: string) => `Listen to ${name}`,
  volume: (name: string) => `${name} volume`,
  percent: (n: number) => `${n} percent`,
  state: {
    off: () => "",
    playing: () => "",
    silent: () => "Nothing playing",
    connecting: () => "Connecting…",
    reconnecting: () => "Reconnecting…",
    away: () => "Asleep or on another network",
    needsYes: (name: string) => `Choose Allow on ${name}`,
    refused: (name: string) => `Not allowed on ${name}`,
    unpaired: (name: string) => `Removed on ${name}. Remove it here and add it again`,
    blocked: () => "Blocked by this computer's firewall",
  },
  weak: "Weak connection",
  listening: "Listening to this computer",
  wants: "Wants to listen to this computer",

  askTitle: (name: string) => `Let ${name} listen to this computer?`,
  askBody: "It hears everything that plays here, calls included.",
  askSwap: (name: string) => `You stop listening to ${name}.`,
  allow: "Allow",
  allowOne: (name: string) => `Allow ${name}`,
  notNow: "Not now",
  stop: "Stop",
  stopOne: (name: string) => `Stop ${name}`,

  add: ADD,
  pairing: {
    looking: () => [ADD, `Open ${PRODUCT} on the computer you want to listen to.`],
    calling: (name: string) => [
      `Waiting for ${name}`,
      `There, open ${PRODUCT} and choose ⋯, then ${ADD}.`,
    ],
    unreachable: (name: string) => [`Can't reach ${name}`, "Check its network and firewall."],
    compare: (name: string) => [`Does ${name} show this number?`, ""],
    waiting: (name: string) => [`Confirm on ${name}`, ""],
    declined: (name: string) => [`Cancelled on ${name}`, ""],
    expired: (name: string) => [`No answer from ${name}`, ""],
    interrupted: () => ["The connection was lost", ""],
  } satisfies Record<string, (name: string) => [string, string]>,
  /** On the computer that will be heard. */
  asked: (name: string): [string, string] => [
    `Let ${name} listen to this computer?`,
    `It hears everything that plays here, calls included. Allow only if ${name} shows this number.`,
  ],
  looking: "Looking…",
  added: "Added",
  yes: "Yes",
  no: "No",
  tryAgain: "Try again",
  close: "Close",
  cancel: "Cancel",

  more: "More options",
  done: "Done",
  allowed: "May listen",
  asks: "Asks before listening",
  blocked: "Blocked",
  block: "Block",
  blockOne: (name: string) => `Block ${name}`,
  measures: (quality: string, delay: number) => `${quality}, ${delay} ms`,
  quality: ["Poor", "Fair", "Good"],
  remove: "Remove",
  removeOne: (name: string) => `Remove ${name}`,
  removeSure: (name: string) => `Remove ${name}?`,
  startup: "Start with Windows",
  /** Shown once, after the first computer has been added. */
  startupNews: (on: boolean) =>
    on ? `${PRODUCT} is ready after every restart.` : `Open ${PRODUCT} yourself after a restart.`,
  version: (version: string) => `${PRODUCT} ${version}`,
  /** In the menu: what is known, and the one thing to do about it. */
  update: {
    unknown: () => ["", "Check for updates"],
    checking: () => ["Checking for updates…", ""],
    latest: () => ["Up to date", "Check again"],
    available: (next: string) => [`${next} is available`, "Download"],
    downloading: (next: string, percent: number) => [`Downloading ${next}, ${percent}%`, "Cancel"],
    ready: (next: string) => [`${next} is ready`, "Update"],
    installing: (next: string) => [`Updating to ${next}…`, ""],
    unreachable: () => ["Can't reach the download page", "Try again"],
    damaged: () => ["The download was damaged and deleted", "Try again"],
    notInstalled: (next: string) => [`Couldn't update to ${next}`, "Try again"],
  } satisfies Record<string, (next: string, percent: number) => [string, string]>,
  updateReady: (next: string) => `${PRODUCT} ${next} is ready`,
  updateStops: "Sound stops for a few seconds.",
  updateRestarts: `${PRODUCT} restarts by itself.`,
  updateFailed: "Couldn't update. This version keeps working.",
  updated: (version: string) => `Updated to ${version}`,
  later: "Later",
  quit: `Quit ${PRODUCT}`,
};
