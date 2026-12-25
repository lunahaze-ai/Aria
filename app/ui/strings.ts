// Every word the user sees. `name` is always another computer's name.

export const PRODUCT = "Aria";

export const text = {
  playingIn: (output: string) => `Playing in ${output}`,
  pausedOutput: "Paused: headphones disconnected",
  playHere: "Play on this output",
  none: `No paired computers yet`,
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
