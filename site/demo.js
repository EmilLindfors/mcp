// Talks to the server in demo/ with ordinary MCP messages.
const META = {
  "io.modelcontextprotocol/protocolVersion": "2026-07-28",
  "io.modelcontextprotocol/clientInfo": { name: "web-page", version: "1" },
  "io.modelcontextprotocol/clientCapabilities": { elicitation: { form: {} } },
};
const DEVICE = "no.lindfors/device";
const CHECK_AFTER_MS = 700;
// The picture changes at most four times a second, which is two flashes. Faster
// than three can trigger seizures.
const REPAINT_AFTER_MS = 250;

const [room, picture, plug, log, messages, hint] = [".room", ".room svg", "#plug", "#log", "#messages", "#hint"]
  .map((selector) => document.querySelector(selector));
const lux = (value) => `${Math.round(value)} lux`;
let server, id = 0, plugged = true, check, painted = "", paintedAt = -Infinity;

const shared = () => new Uint8Array(server.memory.buffer, server.buffer());
const read = (length) => new TextDecoder().decode(shared().subarray(0, length));

function call(name, args, controls) {
  const _meta = controls ? { ...META, [DEVICE]: controls } : META;
  const request = { jsonrpc: "2.0", id: ++id, method: "tools/call", params: { name, arguments: args, _meta } };
  const { written } = new TextEncoder().encodeInto(JSON.stringify(request), shared());
  const reply = JSON.parse(read(server.handle(written, performance.now())));
  const show = (message) => JSON.stringify(message, null, 2);
  messages.textContent = `Request\n${show(request)}\n\nReply\n${show(reply)}`;
  return reply.result;
}

function say(kind, title, text = "") {
  const item = document.createElement("div");
  item.className = kind;
  const strong = document.createElement(kind === "asked" ? "span" : "b");
  strong.textContent = title;
  item.append(strong, text);
  log.append(item);
  while (log.children.length > 30) log.firstChild.remove();
  log.scrollTop = log.scrollHeight;
}

const asked = (name, args = "") => say("asked", `Client: ${name}(${args})`);

function describe(state) {
  const measured = `Measured ${lux(state.measured_lux)}`;
  switch (state.verification) {
    case "verified":
      return say("right", "verified", `The lamp is ${state.on ? "on" : "off"}. ${measured}.`);
    case "mismatch":
      if (state.source !== "measured") hint.textContent = "A tool that doesn’t check would have said “success”.";
      return say("wrong", "mismatch", state.source === "measured"
        ? `The lamp went out, and nobody asked for that. ${measured}, expected ${lux(state.expected_lux)}.`
        : `The lamp was told to be ${state.on ? "on" : "off"}, but it isn’t. Expected ${lux(state.expected_lux)}, measured ${lux(state.mismatch_lux)}.`);
    default:
      return say("right", state.verification, `The sensor can’t confirm this. ${measured}.`);
  }
}

function set(brightness) {
  asked("set_light", `brightness: ${brightness}`);
  const result = call("set_light", { brightness });
  const outcome = result._meta[DEVICE].outcome;
  if (outcome === "deferred") return say("right", outcome, "Too soon after the last change. Nothing was sent.");
  if (outcome === "rejected") return say("right", outcome, "Outside 0–100%, so the lamp wasn’t touched.");
  say("right", outcome, "Sent to the lamp. Not checked yet.");
  checkLater();
}

function checkLater() {
  clearTimeout(check);
  check = setTimeout(() => {
    const state = call("read_state", {}).structuredContent;
    if (state.verification === "pending") return checkLater();
    asked("read_state");
    describe(state);
  }, CHECK_AFTER_MS);
}

const actions = {
  on: () => set(80),
  off: () => set(0),
  tooMuch: () => set(500),
  preview() {
    asked("set_light", "brightness: 30, dry run");
    const { would_set } = call("set_light", { brightness: 30 }, { dryRun: true }).structuredContent.preview;
    say("right", "preview", `Would set ${would_set.brightness}% and expect ${lux(would_set.expected_lux)}. Nothing has changed.`);
  },
  strobe() {
    asked("strobe", "rate_hz: 6, count: 3");
    const { message } = call("strobe", { rate_hz: 6, count: 3 }).inputRequests.confirm.params;
    say("right", "A person has to approve this", `“${message}” This page never approves it, so nothing flashes.`);
  },
};

function tick() {
  const event = server.poll(performance.now());
  if (event) {
    const { event: name, state } = JSON.parse(read(event));
    // The check after a command shows the other events.
    if (name === "external_change") {
      say("asked", "Noticed by the device, before anyone asked:");
      describe(state);
    }
  }
  paint();
}

function paint() {
  const glow = server.glow();
  const color = [glow >> 16, (glow >> 8) & 255, glow & 255];
  const light = Math.max(...color) / 255;
  const now = performance.now();
  const wanted = `${glow} ${plugged}`;
  if (wanted === painted || now - paintedAt < REPAINT_AFTER_MS) return;
  [painted, paintedAt] = [wanted, now];
  room.classList.toggle("unplugged", !plugged);
  room.style.setProperty("--light", light);
  if (light) room.style.setProperty("--glow", `rgb(${color.map((c) => Math.round(c / light)).join(" ")})`);
  picture.setAttribute("aria-label", `A lamp that is ${light ? "on" : "off"}${plugged ? "" : ", with the plug pulled out"}`);
}

plug.onclick = () => {
  plugged = !plugged;
  server.plug(plugged);
  plug.textContent = plugged ? "Pull the plug" : "Plug it in";
  if (plugged) hint.textContent = "Turn it on again, and the device will confirm it.";
  else hint.textContent = "Nobody has told the server. Try to turn the lamp on.";
};

try {
  const response = await fetch("demo.wasm");
  if (!response.ok) throw new Error(response.status);
  const { instance } = await WebAssembly.instantiate(await response.arrayBuffer());
  server = instance.exports;
  for (const button of document.querySelectorAll("[data-do]")) button.onclick = () => actions[button.dataset.do]();
  for (const button of document.querySelectorAll("#demo button")) button.disabled = false;
  setInterval(tick, 20);
} catch (error) {
  hint.textContent = "The demo couldn’t start in this browser.";
  console.error(error);
}
