// What the page says and works out. Nothing here touches the page itself.

export const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

/** The longest name a server may have. */
const LONGEST_NAME = 32;

/** An amount such as "2.3 GB". It is rounded down, so it is never too much. */
export function atMost(bytes) {
  if (bytes < GIB) return `${Math.floor(bytes / MIB)} MB`;
  const tenths = Math.floor(bytes / Math.floor(GIB / 10));
  return `${Math.floor(tenths / 10)}.${tenths % 10} GB`;
}

/** A name for a server, taken from its folder or image, that isn't in use yet. */
export function suggestName(from, taken) {
  const last = from.split("/").filter(Boolean).at(-1) ?? "";
  const words = last
    .replace(/[:@].*$/, "")
    .normalize("NFKD")
    .replace(/\p{Mark}/gu, "")
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean)
    .join("-");
  const fit = (length) => words.slice(0, length).replace(/-$/, "");
  const name = fit(LONGEST_NAME) || "my-server";
  if (!taken.includes(name)) return name;
  for (let number = 2; ; number += 1) {
    const ending = `-${number}`;
    const other = (fit(LONGEST_NAME - ending.length) || "my-server") + ending;
    if (!taken.includes(other)) return other;
  }
}

/** Divides all RAM into what is in use, promised to servers, free to give and kept. */
export function partsOfRam(device, servers) {
  const { total_bytes: total, available_bytes: available } = device.ram;
  // Only a server that is up holds its share.
  const up = servers.map((server) => (server.address ? server : null));
  const usedByServers = up.reduce((sum, server) => sum + (server?.ram_used_bytes ?? 0), 0);
  let left = total;
  // The figures are read one after the other, so they may not fit together exactly.
  const take = (bytes) => {
    const taken = Math.min(Math.max(bytes, 0), left);
    left -= taken;
    return taken;
  };
  const used = take(total - available - usedByServers);
  const promised = up.map((server) => take(server?.ram_bytes ?? 0));
  const free = take(device.ram_budget?.max_bytes ?? 0);
  return { used, servers: promised, free, kept: left };
}

/** Marks for the scale, in GB. */
export function ticks(totalBytes) {
  const total = totalBytes / GIB;
  let step = 0.125;
  while (total / step >= 8) step *= 2;
  return Array.from({ length: Math.floor(total / step) + 1 }, (_, index) => index * step);
}

/** Two sentences: what is going on, and what the device keeps for itself. */
export function headline({ device, servers, giving }) {
  const promised = servers
    .filter((server) => server.address)
    .reduce((sum, server) => sum + server.ram_bytes, 0);
  const kept = device.ram.total_bytes - promised - (giving?.bytes ?? 0);
  const running = servers.filter((server) => server.state === "running");
  const starting = servers.find(({ state }) => state === "starting" || state === "downloading");
  let first = "Nothing is running.";
  if (giving) first = `Give ${giving.name || "your server"} ${atMost(giving.bytes)}.`;
  else if (starting) first = `${starting.name} is starting.`;
  else if (running.length === 1) first = `${running[0].name} is running.`;
  else if (running.length > 1) first = `${running.length} servers are running.`;
  return [first, `This device keeps ${atMost(kept)}.`];
}

/** What a server is doing, in words. */
export function statusOf(server) {
  const limit = atMost(server.ram_bytes);
  if (server.problem) return server.problem;
  switch (server.state) {
    case "running": {
      const used = server.ram_used_bytes < MIB ? "less than 1 MB" : atMost(server.ram_used_bytes);
      const sameUnit = used.endsWith(" MB") && limit.endsWith(" MB");
      return `Using ${sameUnit ? used.replace(" MB", "") : used} of ${limit}`;
    }
    case "stopped":
      return `Off. It can use up to ${limit}`;
    case "ran_out_of_ram":
      return `Stopped, because it needed more than ${limit}. Nothing else was affected.`;
    case "failed":
      return "It stopped because of an error.";
    case "downloading":
      return "Downloading the app. This can take a few minutes";
    case "starting":
      return "Starting";
    case "stopping":
      return "Stopping";
    case "removing":
      return "Removing";
    default:
      return "";
  }
}

/** The same, for people who don't know "~". */
export function placeName(path, home) {
  return shortPath(path, home).replace(/^~/, "Home").replaceAll("/", " / ").trim();
}

/** Writes the home folder as "~". */
export function shortPath(path, home) {
  if (path === home) return "~";
  return path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path;
}
