// Every word the user sees. `name` is always another computer's name.

export const PRODUCT = "Aria";

const OTHER = (name: string) =>
  `On ${name}, open ${PRODUCT} and choose “Connect a computer” too.`;

export const text = {
  playingIn: (output: string) => `Playing in ${output}`,
  pausedOutput: "Paused: headphones disconnected",
  playHere: "Play on this output",
  none: `No paired computers yet`,
  pair: "Connect a computer",
  pairing: {
    looking: () => ["Connect a computer", OTHER("the other computer")],
    calling: (name: string) => [`Connecting to ${name}…`, OTHER(name)],
    unreachable: (name: string) => [
      `Can't reach ${name}`,
      "Check that it is awake and on the same network. Its firewall may be blocking Aria.",
    ],
    compare: (name: string) => [
      `Does ${name} show this number too?`,
      "If the numbers differ, choose Cancel.",
    ],
    waiting: (name: string) => [`Waiting for ${name}`, "Confirm the number there too."],
    declined: (name: string) => [`Not connected`, `It was cancelled on ${name}.`],
    expired: () => ["Not connected", "The time ran out."],
    interrupted: () => ["Not connected", "The connection broke off."],
  } satisfies Record<string, (name: string) => [string, string]>,
  looking: "Looking for computers…",
  connect: "Connect",
  connectOne: (name: string) => `Connect ${name}`,
  match: "They match",
  tryAgain: "Try again",
  close: "Close",
  hear: (name: string) => `Hear ${name}`,
  volume: (name: string) => `${name} volume`,
  percent: (n: number) => `${n} percent`,
  state: {
    off: () => "",
    playing: () => "",
    connecting: () => "",
    silent: () => "Nothing playing",
    reconnecting: () => "Reconnecting…",
    away: () => "Asleep or on another network",
    needsYes: (name: string) => `Choose Allow on ${name}`,
    refused: (name: string) => `${name} isn't sharing its sound now`,
    unpaired: (name: string) => `${name} no longer knows this computer`,
    blocked: (name: string) => `A firewall here may be blocking ${name}`,
  },
  askTitle: (name: string) => `Let ${name} hear this computer?`,
  askBody: "It will hear everything that plays here, calls included, until you stop it.",
  allow: "Allow",
  notNow: "Not now",
  heardBy: (name: string) => `${name} is hearing this computer`,
  stopped: (name: string) => `${name} can't hear this computer for now`,
  stop: "Stop",
  details: "Details",
  quality: ["Poor", "Fair", "Good"],
  measures: (delay: number, quality: string, buffer: number) =>
    `${quality} · ${delay} ms delay here · ${buffer} ms buffer`,
  more: "More options",
  mayHear: "May hear this computer",
  mayHearOne: (name: string) => `${name} may hear this computer`,
  remove: "Remove",
  removeOne: (name: string) => `Remove ${name}`,
  removeSure: (name: string) => `Remove ${name}? You would have to pair again.`,
  cancel: "Cancel",
  quit: `Quit ${PRODUCT}`,
};
