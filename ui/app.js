// Shows the device and its servers, and passes on what the user wants.

import {
  MIB, atMost, headline, partsOfRam, placeName, shortPath, statusOf, suggestName, ticks,
} from "/words.js";

const byId = (id) => document.getElementById(id);
const BUSY = ["downloading", "starting", "stopping", "removing"];
const GIB = 1024 * MIB;

/** Kept for this tab only. Unlike a cookie, it isn't sent to hosted servers. */
const TOKEN = "token";

/** What the dashboard last told us. */
let state;
/** What the user is choosing RAM for: nothing, a new server, or a stopped one. */
let choosing;
let isDragging = false;
let isNameTyped = false;
let isAmountChosen = false;
let timer;

// Talking to the program

class Closed extends Error {}

async function ask(method, path, body) {
  let reply;
  try {
    reply = await fetch(`/api/${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${sessionStorage.getItem(TOKEN) ?? ""}`,
        ...(body && { "Content-Type": "application/json" }),
      },
      body: body && JSON.stringify(body),
    });
  } catch {
    showClosed("The dashboard is closed.", "Your servers keep running.");
    throw new Closed();
  }
  if (reply.status === 401) {
    sessionStorage.removeItem(TOKEN);
    showClosed("This page is locked.", "Its link works only once, within 5 minutes.");
    throw new Closed();
  }
  const isJson = reply.headers.get("Content-Type")?.startsWith("application/json");
  const data = isJson ? await reply.json() : {};
  if (!reply.ok && !data.error) data.error = "That didn't work. Reload this page and try again.";
  return { ok: reply.ok, ...data };
}

/** Trades the code in the link for a login, and takes the code off the address bar. */
async function logIn() {
  const code = location.hash.slice(1);
  if (!code) return;
  history.replaceState(null, "", "/");
  const reply = await fetch("/api/login", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code }),
  }).catch(() => undefined);
  if (reply?.ok) sessionStorage.setItem(TOKEN, (await reply.json()).token);
}

function showClosed(title, text) {
  clearTimeout(timer);
  showNotice(title, `${text} To get back in, open the dashboard again.`);
}

/** Shows only this, in place of the device and its servers. */
function showNotice(title, text) {
  for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  byId("board").hidden = true;
  byId("notice").hidden = false;
  byId("notice-title").textContent = title;
  byId("notice-text").textContent = text;
}

async function refresh() {
  clearTimeout(timer);
  const next = await ask("GET", "state").catch((error) => {
    if (!(error instanceof Closed)) throw error;
  });
  if (!next) return;
  if (next.ok) {
    announce(state?.servers, next.servers);
    state = next;
    if (state.servers.length === 0 && !choosing) startChoosing({ isNew: true });
    if (!isDragging) render();
    byId("notice").hidden = true;
    byId("board").hidden = false;
  } else {
    showNotice("Your servers can't be shown.", next.error);
  }
  const isBusy = next.servers?.some((server) => BUSY.includes(server.state));
  const wait = document.hidden ? 30_000 : isBusy ? 300 : 2000;
  clearTimeout(timer);
  timer = setTimeout(refresh, wait);
}

/** Tells people who can't see the page when a server has started or stopped. */
function announce(before, now) {
  for (const server of now) {
    const old = before?.find(({ name }) => name === server.name);
    if (!old || old.state === server.state || BUSY.includes(server.state)) continue;
    byId("news").textContent = server.state === "running"
      ? `${server.name} is running.`
      : `${server.name}: ${statusOf(server)}`;
  }
}

// The device and its RAM

function render() {
  const { device, servers } = state;
  const facts = [
    device.name ?? "This device",
    `${device.cpu_cores} ${device.cpu_cores === 1 ? "core" : "cores"}`,
    `${atMost(device.storage_free_bytes)} of storage free`,
  ];
  byId("device").textContent = facts.join(", ");
  renderRam();
  renderRows(servers);
  byId("servers").hidden = servers.length === 0 && Boolean(choosing);
  byId("add").hidden = Boolean(choosing);
  byId("cancel-new").hidden = servers.length === 0;
}

function renderRam() {
  const { device, servers } = state;
  const total = device.ram.total_bytes;
  const parts = partsOfRam(device, servers);
  const budget = device.ram_budget;
  const isGiving = Boolean(choosing && budget);
  if (isGiving) {
    // What is free changes all the time, but not what the user asked for.
    choosing.bytes = Math.min(Math.max(choosing.wish, budget.min_bytes), budget.max_bytes);
  }
  const giving = isGiving ? choosing.bytes : 0;

  const name = choosing?.isNew ? byId("name").value : choosing?.name;
  const [first, second] = headline({ device, servers, giving: isGiving && { name, bytes: giving } });
  byId("headline-first").textContent = first;
  byId("headline-second").textContent = second;

  renderParts([
    ["used", "part-used", parts.used],
    ...servers.map((server, index) =>
      [`server ${server.name}`, "part-server", parts.servers[index], server.name]),
    ["giving", "part-giving", giving, atMost(giving)],
    ["free", "part-free", parts.free - giving],
    ["kept", "part-kept", parts.kept],
  ], total);
  renderScale(total);

  const promised = parts.servers.reduce((sum, bytes) => sum + bytes, 0);
  renderLegend([
    ["part-used", "In use now", parts.used],
    ["part-server", promised === 0 && isGiving ? choosing.name ?? "Your new server" : "Your servers",
      promised + giving],
    ["part-free", isGiving ? "You can give up to" : "You can still give up to",
      isGiving ? budget.max_bytes : parts.free],
    ["part-kept", "Kept free for this device", parts.kept],
  ]);

  const amount = byId("amount");
  amount.hidden = !isGiving;
  byId("steps").hidden = !isGiving;
  if (isGiving) {
    amount.min = budget.min_bytes / MIB;
    amount.max = budget.max_bytes / MIB;
    amount.value = giving / MIB;
    amount.setAttribute("aria-valuetext", atMost(giving));
    amount.style.setProperty("--from", (parts.used + promised + budget.min_bytes) / total);
    amount.style.setProperty("--span", (budget.max_bytes - budget.min_bytes) / total);
    byId("less").disabled = giving <= budget.min_bytes;
    byId("more").disabled = giving >= budget.max_bytes;
  }
  byId("tip").hidden = !isGiving || giving < budget.max_bytes || budget.limited_by !== "ram_in_use";
  const canStart = isGiving && device.can_host;
  showProblem("ram", choosing && !canStart ? device.problem : choosing?.problem);
  for (const id of ["start", "start-again"]) byId(id).disabled = !canStart;
  const label = `Start ${name || "server"}`;
  byId("start").textContent = label;
  byId("start-again").textContent = label;
}

/** Reuses the parts that are already there, so that they grow and shrink smoothly. */
function renderParts(wanted, total) {
  const rail = byId("parts");
  const known = new Map([...rail.children].map((part) => [part.dataset.key, part]));
  const parts = wanted.map(([key, look, bytes, label]) => {
    const part = known.get(key) ?? element("div", `part ${look}`);
    part.dataset.key = key;
    part.style.setProperty("--share", Math.max(bytes, 0) / total);
    part.hidden = bytes <= 0 && look !== "part-giving";
    if (label !== undefined) {
      part.title = label;
      if (!part.firstChild) part.append(element("div", "part-label"));
      part.firstChild.textContent = label;
    }
    return part;
  });
  const isSame = parts.length === rail.children.length
    && parts.every((part, index) => part === rail.children[index]);
  if (!isSame) rail.replaceChildren(...parts);
}

function renderScale(total) {
  const scale = byId("scale");
  if (scale.dataset.total === String(total)) return;
  scale.dataset.total = total;
  const marks = ticks(total);
  scale.replaceChildren(...marks.map((gb, index) => {
    const mark = element("span", "tick", index === marks.length - 1 ? `${gb} GB` : `${gb}`);
    mark.style.setProperty("--at", (gb * GIB) / total);
    return mark;
  }));
}

function renderLegend(items) {
  byId("legend").replaceChildren(...items
    .filter(([, , bytes]) => bytes >= MIB)
    .map(([look, label, bytes]) => {
      const item = element("li");
      const text = element("span", "", `${label} `);
      text.append(element("b", "", atMost(bytes)));
      item.append(element("span", `swatch ${look}`), text);
      return item;
    }));
}

function element(tag, look = "", text = "") {
  const made = document.createElement(tag);
  if (look) made.className = look;
  if (text) made.textContent = text;
  return made;
}

// The servers

function renderRows(servers) {
  const list = byId("rows");
  const known = new Map([...list.children].map((row) => [row.dataset.name, row]));
  for (const [index, server] of servers.entries()) {
    const row = known.get(server.name) ?? newRow(server.name);
    known.delete(server.name);
    updateRow(row, server);
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] ?? null);
  }
  for (const row of known.values()) row.remove();
}

function newRow(name) {
  const row = byId("row").content.firstElementChild.cloneNode(true);
  const part = (look) => row.querySelector(`.${look}`);
  const server = () => state.servers.find((server) => server.name === name);
  row.dataset.name = name;
  part("tape").textContent = name;
  part("rocker").setAttribute("aria-label", name);
  part("rocker").addEventListener("click", () => {
    const action = server().state === "running" ? "stop" : "start";
    act("POST", `servers/${name}/${action}`, {});
  });
  part("change").addEventListener("click", () => {
    if (server().state === "not_created") editAgain(server());
    else startChoosing({ name, bytes: server().ram_bytes });
  });
  part("remove").addEventListener("click", () => {
    if (server().state === "not_created") act("DELETE", `servers/${name}`);
    else confirmRemoval(server());
  });
  return row;
}

function updateRow(row, server) {
  const part = (look) => row.querySelector(`.${look}`);
  const isRunning = server.state === "running";
  const isBusy = BUSY.includes(server.state);
  const neverStarted = server.state === "not_created";
  row.dataset.state = server.state;
  row.dataset.busy = isBusy;
  row.dataset.problem = Boolean(server.problem);
  part("rocker").setAttribute("aria-checked", isRunning || server.state === "starting");
  part("rocker").disabled = isBusy || neverStarted;
  const { type, folder, image } = server.what;
  part("row-what").textContent = type === "site" ? shortPath(folder, state.home) : image;
  part("row-what").title = folder ?? image;
  part("open").hidden = !isRunning;
  part("open").textContent = server.address ?? "";
  if (server.address) part("open").href = `http://${server.address}`;
  part("status").textContent = statusOf(server);
  part("level").hidden = !isRunning;
  part("level-fill").style.setProperty("--share", Math.min(server.ram_used_bytes / server.ram_bytes, 1));
  part("change").hidden = isRunning || isBusy;
  part("change").textContent = neverStarted ? "Edit and try again" : "Change RAM";
  part("remove").disabled = isBusy;
  part("remove").textContent = neverStarted ? "Dismiss" : "Remove";
}

/** Does something to a server. Its row shows how that goes. */
async function act(method, path, body) {
  try {
    const reply = await ask(method, path, body);
    showProblem("action", reply.error);
    await refresh();
  } catch (error) {
    if (!(error instanceof Closed)) throw error;
  }
}

function confirmRemoval({ name, what }) {
  byId("confirm-title").textContent = `Remove ${name}?`;
  byId("confirm-text").textContent = what.type === "site"
    ? `It stops and leaves this list. Your website stays in ${shortPath(what.folder, state.home)}.`
    : "It stops and leaves this list. The downloaded image stays on this device.";
  byId("confirm-yes").onclick = () => {
    byId("confirm").close();
    act("DELETE", `servers/${name}`);
  };
  byId("confirm").showModal();
}

// Choosing RAM, for a new server or a stopped one

function startChoosing({ isNew = false, name, bytes }) {
  const budget = state.device.ram_budget;
  choosing = { isNew, name, wish: bytes ?? budget?.min_bytes ?? 0, bytes: 0 };
  isAmountChosen = bytes !== undefined;
  byId("new").hidden = !isNew;
  byId("change").hidden = isNew;
  render();
}

function stopChoosing() {
  choosing = undefined;
  isNameTyped = false;
  byId("new").reset();
  byId("new").hidden = true;
  byId("change").hidden = true;
  for (const field of ["folder", "image", "app_port", "name", "form", "action"]) showProblem(field);
  showKind();
  render();
}

function editAgain({ name, what, ram_bytes: bytes }) {
  startChoosing({ isNew: true, bytes });
  byId("new").elements.kind.value = what.type;
  byId("folder").value = what.folder ? shortPath(what.folder, state.home) : "";
  byId("image").value = what.image ?? "";
  byId("app_port").value = what.app_port ?? "";
  byId("name").value = name;
  isNameTyped = true;
  showKind();
  render();
}

function choose(megabytes) {
  choosing.wish = megabytes * MIB;
  choosing.problem = undefined;
  isAmountChosen = true;
  renderRam();
}

function kind() {
  return byId("new").elements.kind.value;
}

function showKind() {
  const isApp = kind() === "app";
  byId("site-fields").hidden = isApp;
  byId("app-fields").hidden = !isApp;
  byId("promise").textContent = isApp
    ? "Only this device can open it. It can use the internet but not your home network. Files it saves are lost when it stops."
    : "Only this device can open it.";
  // Most websites need very little. An app gets a more comfortable start.
  const budget = state?.device.ram_budget;
  if (choosing && budget && !isAmountChosen) {
    choosing.wish = isApp ? budget.suggested_bytes : budget.min_bytes;
  }
}

function suggest() {
  if (isNameTyped) return;
  const from = kind() === "app" ? byId("image").value : byId("folder").value;
  const taken = state.servers.map(({ name }) => name);
  byId("name").value = from.trim() ? suggestName(from.trim(), taken) : "";
  renderRam();
}

/** Shows a problem, or takes it away if there is none any more. */
function showProblem(field, text) {
  const problem = byId(`${field}-problem`);
  // Every change makes screen readers say it again.
  if (problem.textContent !== (text ?? "")) problem.textContent = text ?? "";
  problem.hidden = !text;
  byId(field)?.setAttribute("aria-invalid", Boolean(text));
}

async function create(event) {
  event.preventDefault();
  for (const field of ["folder", "image", "app_port", "name", "form"]) showProblem(field);
  const isApp = kind() === "app";
  const needed = [[isApp ? "image" : "folder", isApp ? "Write the image's address." : "Choose a folder."],
    ["name", "Give it a name."]];
  for (const [field, problem] of needed) {
    if (byId(field).value.trim()) continue;
    showProblem(field, problem);
    byId(field).focus();
    return;
  }
  const name = byId("name").value.trim();
  const port = Number.parseInt(byId("app_port").value, 10);
  const what = isApp
    ? { type: "app", image: byId("image").value, app_port: port || null }
    : { type: "site", folder: byId("folder").value };
  byId("start").disabled = true;
  const reply = await ask("POST", "servers", { name, ram_bytes: choosing.bytes, what });
  if (!reply.ok) {
    if (reply.field === "ram") choosing.problem = reply.error;
    else showProblem(reply.field ?? "form", reply.error);
    renderRam();
    byId(reply.field)?.focus();
    return;
  }
  stopChoosing();
  await refresh();
  document.querySelector(`[data-name="${CSS.escape(name)}"] .rocker`)?.focus();
}

async function startAgain(event) {
  event.preventDefault();
  const { name, bytes } = choosing;
  stopChoosing();
  await act("POST", `servers/${name}/start`, { ram_bytes: bytes });
}

// Finding a website folder

async function look(path) {
  const reply = await ask("GET", `folders?path=${encodeURIComponent(path)}`);
  if (!reply.ok) {
    byId("here-problem").textContent = reply.error;
    return false;
  }
  byId("here").textContent = placeName(reply.path, state.home);
  byId("up").disabled = !reply.parent;
  byId("up").onclick = () => look(reply.parent);
  byId("use").disabled = Boolean(reply.problem);
  byId("here-problem").textContent = reply.problem
    ? "Open the folder that has your website in it. It needs a page called index.html."
    : "This folder has a page, so you can use it.";
  byId("use").onclick = () => {
    byId("folder").value = shortPath(reply.path, state.home);
    showProblem("folder");
    byId("folders").close();
    suggest();
  };
  const inside = reply.folders.map(({ name, has_page: hasPage }) => {
    const item = element("li");
    const button = element("button", "", name);
    button.type = "button";
    if (hasPage) button.append(element("span", "has-page", "Has a page"));
    button.addEventListener("click", () => look(`${reply.path.replace(/\/$/, "")}/${name}`));
    item.append(button);
    return item;
  });
  if (inside.length === 0) inside.push(element("li", "inside-empty", "There are no folders in here."));
  byId("inside").replaceChildren(...inside);
  byId("inside").scrollTop = 0;
  return true;
}

async function browse() {
  // What the user typed may not exist, so start from home then.
  if (!(await look(byId("folder").value))) await look("");
  byId("folders").showModal();
}

// Starting up

function listen() {
  const quietly = (work) => (...given) => work(...given).catch((error) => {
    if (!(error instanceof Closed)) throw error;
  });
  const amount = byId("amount");
  amount.addEventListener("input", () => choose(amount.valueAsNumber));
  amount.addEventListener("pointerdown", () => setDragging(true));
  for (const end of ["pointerup", "pointercancel", "blur"]) {
    amount.addEventListener(end, () => setDragging(false));
  }
  byId("less").addEventListener("click", () => choose(choosing.bytes / MIB - 64));
  byId("more").addEventListener("click", () => choose(choosing.bytes / MIB + 64));
  byId("new").addEventListener("submit", quietly(create));
  byId("change").addEventListener("submit", quietly(startAgain));
  for (const input of document.querySelectorAll("input[name=kind]")) {
    input.addEventListener("change", () => { showKind(); suggest(); renderRam(); });
  }
  byId("folder").addEventListener("input", suggest);
  byId("image").addEventListener("input", suggest);
  byId("name").addEventListener("input", () => {
    isNameTyped = byId("name").value !== "";
    renderRam();
  });
  byId("browse").addEventListener("click", quietly(browse));
  byId("close-folders").addEventListener("click", () => byId("folders").close());
  byId("confirm-no").addEventListener("click", () => byId("confirm").close());
  byId("add").addEventListener("click", () => {
    startChoosing({ isNew: true });
    showKind();
    render();
    byId("new").elements.kind[0].focus();
  });
  byId("cancel-new").addEventListener("click", stopChoosing);
  byId("cancel-change").addEventListener("click", stopChoosing);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
  // A new link opened in this tab changes only the part after the "#", which
  // doesn't load the page again by itself.
  window.addEventListener("hashchange", () => location.reload());
}

function setDragging(is) {
  isDragging = is;
  byId("parts").classList.toggle("dragging", is);
}

listen();
showKind();
await logIn();
await refresh();
