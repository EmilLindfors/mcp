// A chat with an assistant that uses the real server in demo/. The assistant's lines
// are written in advance. What it says depends on what the device answers.
const META = {
  "io.modelcontextprotocol/protocolVersion": "2026-07-28",
  "io.modelcontextprotocol/clientInfo": { name: "web-page", version: "1" },
  "io.modelcontextprotocol/clientCapabilities": { elicitation: { form: {} } },
};
// The picture changes at most four times a second, which is two flashes. Faster
// than three can trigger seizures.
const REPAINT_AFTER_MS = 250;
const THINK_MS = 700;

const $ = (selector) => document.querySelector(selector);
const [scene, chat, choices] = ["#scene", "#chat", "#choices"].map($);
const lux = (value) => `${Math.round(value)} lux`;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

// The server, and its clock
let server, id = 0, clock = 0, ticked = performance.now();
const shared = () => new Uint8Array(server.memory.buffer, server.buffer());

function send(params) {
  const request = { jsonrpc: "2.0", id: ++id, method: "tools/call", params: { ...params, _meta: META } };
  const { written } = new TextEncoder().encodeInto(JSON.stringify(request), shared());
  const length = server.handle(written, clock);
  return { request, reply: JSON.parse(new TextDecoder().decode(shared().subarray(0, length))) };
}

function skip(seconds) {
  for (let i = 0; i < seconds * 20; i++) {
    clock += 50;
    server.poll(clock);
  }
}

// Browsers slow down pages in the background. Catch up in small steps, and let the
// clock stand still if the computer slept.
function tick() {
  const passed = Math.min(performance.now() - ticked, 2000);
  ticked = performance.now();
  for (let left = passed; left > 0; left -= 20) {
    clock += Math.min(left, 20);
    server.poll(clock);
  }
  paint();
}

// The picture
let place = {}, painted = "", paintedAt = -Infinity;

function paint() {
  const glow = server.glow();
  const wanted = JSON.stringify([place, glow]);
  if (wanted === painted || performance.now() - paintedAt < REPAINT_AFTER_MS) return;
  [painted, paintedAt] = [wanted, performance.now()];
  const color = [glow >> 16, (glow >> 8) & 255, glow & 255];
  const light = Math.max(...color) / 255;
  scene.style.setProperty("--light", light);
  if (light) scene.style.setProperty("--glow", `rgb(${color.map((c) => Math.round(c / light)).join(" ")})`);
  scene.dataset.probe = place.probe ?? "";
  scene.classList.toggle("unplugged", place.plugged === false);
  $("#lamp").setAttribute("aria-label", `A lamp that is ${light ? "on" : "off"}${place.plugged ? "" : ", with the plug on the floor"}`);
  $("#meter").setAttribute("aria-label", `A pH probe in ${{ tank: "a fish tank", 7: "a pH 7 solution", 4: "a pH 4 solution" }[place.probe]}`);
}

function plug(plugged) {
  place.plugged = plugged;
  server.plug(plugged);
}

function put(probe) {
  place.probe = probe;
  server.put(probe === "tank" ? 6.6 : probe);
}

// The chat. A new conversation ends the old one at its next step.
let conversation = 0;

class Ended extends Error {}

async function pause(ms = THINK_MS) {
  const started = conversation;
  await sleep(ms);
  if (started !== conversation) throw new Ended();
}

const toEnd = () => { chat.scrollTop = chat.scrollHeight; };

/** Change something, and follow the chat, unless the visitor has scrolled up to read. */
function follow(change) {
  const atEnd = chat.scrollHeight - chat.scrollTop - chat.clientHeight < 40;
  change();
  if (atEnd) toEnd();
}

function add(kind, ...content) {
  const item = document.createElement("div");
  item.className = kind;
  item.append(...content);
  follow(() => chat.append(item));
  return item;
}

/** Colour and place show who is speaking. Screen readers get a name. */
function speak(kind, name, text) {
  const speaker = document.createElement("span");
  speaker.className = "name";
  speaker.textContent = `${name}: `;
  add(kind, speaker, text);
}

const person = (text) => speak("person", "You", text);

async function say(text) {
  await pause();
  speak("assistant", "Assistant", text);
}

/** Let the visitor choose. The options are `[what is said, what it means, what it does]`. */
async function ask(...options) {
  const started = conversation;
  const [text, meaning, act] = await new Promise((chosen) => {
    const buttons = options.map((option) => {
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = option[0];
      button.onclick = () => chosen(option);
      return button;
    });
    follow(() => choices.replaceChildren(...buttons));
  });
  if (started !== conversation) throw new Ended();
  choices.replaceChildren();
  // For the keyboard: the next answers come right after this.
  choices.focus({ preventScroll: true });
  act?.();
  person(text);
  toEnd();
  return meaning;
}

async function later(seconds, text) {
  await pause();
  skip(seconds);
  add("time", text);
}

const written = (args) => Object.entries(args).map(([name, value]) => `${name}: ${value}`).join(", ");

/** Call a tool, and show it. `brief` puts the answer in a few words. */
async function use(name, args, brief) {
  await pause();
  let { request, reply } = send({ name, arguments: args });
  const details = document.createElement("details");
  const summary = document.createElement("summary");
  const answer = document.createElement("b");
  const messages = document.createElement("pre");
  messages.tabIndex = 0;
  const log = () => {
    messages.textContent += `Request\n${JSON.stringify(request, null, 2)}\n\nReply\n${JSON.stringify(reply, null, 2)}\n\n`;
  };
  log();
  summary.append(`${name}(${written(args)})`, answer);
  details.append(summary, messages);
  add("call", details);

  // It asks again if the visitor took so long that the question expired.
  while (reply.result.inputRequests) {
    answer.textContent = "A person has to approve this";
    const { requestState, inputRequests } = reply.result;
    const question = inputRequests.confirm.params.message.match(/Allow '.*/s)[0];
    const box = add("approval", question);
    const allowed = await ask(["Allow", true], ["Don’t allow", false]);
    chat.lastChild.remove();
    box.append(document.createElement("br"), allowed ? "You allowed it." : "You didn’t allow it.");
    const confirm = allowed ? { action: "accept", content: { approve: true } } : { action: "decline" };
    ({ request, reply } = send({ name, arguments: args, requestState, inputResponses: { confirm } }));
    log();
    if (reply.result.inputRequests) box.append(" That took too long, so the server asks again.");
  }
  const { result } = reply;
  answer.textContent = result.isError ? result.content[0].text : brief(result.structuredContent);
  return result.isError ? null : result.structuredContent;
}

// First conversation: did it work?
const checked = (state) => ({
  pending: "sent, not checked yet",
  verified: `verified: measured ${lux(state.measured_lux)}`,
  mismatch: `mismatch: expected ${lux(state.expected_lux)}, measured ${lux(state.mismatch_lux)}`,
  unverified: "unverified: the sensor can’t tell",
})[state.verification];

async function light(args) {
  await use("set_light", args, checked);
  let state;
  do state = await use("read_state", {}, checked);
  while (state.verification === "pending");
  return state;
}

async function lamp() {
  const reading = { brightness: 35, kelvin: 2700 };
  plug(false);
  person("I’m reading in bed. Turn on the lamp, but not too bright.");
  let state = await light(reading);
  await say(`I set the lamp to a warm 35%, but I don’t think it’s lit. Its sensor still measures ${lux(state.mismatch_lux)}, and I expected ${lux(state.expected_lux)}. Is it plugged in?`);
  while (state.verification !== "verified") {
    const found = await ask(
      ["Oh, it was unplugged! It’s plugged in now.", true, () => plug(true)],
      ["It looks fine to me. Try again.", false],
    );
    state = await light(reading);
    if (!found) await say(`I tried again, and the sensor still measures ${lux(state.mismatch_lux)}. So I can’t say that it’s on. Can you check the plug and the wall socket?`);
  }
  await say(`Now it’s on. The sensor measures ${lux(state.measured_lux)}, as expected. Enjoy your book!`);
  await ask(["I dropped my glasses. Full brightness for 10 minutes, please."]);
  await light({ brightness: 100, kelvin: 4000, for_min: 10 });
  await say("It’s at full brightness. After 10 minutes, the lamp goes back to your reading light by itself.");
  await ask(["Found them, thanks."]);
  await later(601, "10 minutes later. Nobody has sent the lamp anything.");
  await ask(["Did you just dim the lamp?"]);
  state = await use("read_state", {}, (state) => `${state.brightness}%, ${checked(state)}`);
  await say(`No, the lamp did that itself when the 10 minutes were over. It’s back at ${state.brightness}%. It would have done that even if I had crashed.`);
}

// Second conversation: can the number be trusted?
const meter = (state) => {
  const { status, points } = state.calibration.ph;
  return `pH ${state.ph.toFixed(2)}, ${status}${points ? ` at pH ${points.join(" and ")}` : ""}`;
};

/** Returns what the meter showed before. */
async function calibrate(point, ph) {
  await later(90, "A minute later, the reading is steady.");
  const before = await use("read_state", {}, meter);
  for (;;) {
    if (await use("calibrate", { point, ph }, () => "started")) {
      await pause();
      skip(6);
      const { result } = (await use("read_state", {}, meter)).last_calibration;
      if (result === "done") return before.ph;
      await say(`That didn’t work. The meter says that the calibration is “${result}”.`);
      await ask(["Try again."]);
    } else {
      await say("OK, I haven’t changed anything. I can’t trust the meter until it’s calibrated, though.");
      await ask(["All right, go ahead."]);
    }
  }
}

async function fish() {
  put("tank");
  skip(90);
  person("I put a new pH probe in my fish tank. Is the water OK for my guppies?");
  const first = await use("read_state", {}, meter);
  await say(`I can’t say yet. The meter shows ${first.ph.toFixed(1)}, which would be fine for guppies. But the new probe has never been calibrated, so the number could be well off. Do you have pH 7 and pH 4 solutions?`);
  const ready = ["Yes. I’ve rinsed the probe and put it in pH 7.", true, () => put(7)];
  if (!await ask(ready, [`${first.ph.toFixed(1)} sounds good enough to me.`, false])) {
    await say("It may be right, but I wouldn’t count on it, and I wouldn’t adjust the water because of it. Calibrating only takes a few minutes.");
    await ask(ready);
  }
  const seven = await calibrate("mid", 7);
  await say(`Done. In the pH 7 solution the meter showed ${seven.toFixed(2)}, so it was reading too high. Now rinse the probe and put it in pH 4.`);
  await ask(["It’s in pH 4.", true, () => put(4)]);
  await calibrate("low", 4);
  await say("Both points are set. Rinse the probe, and put it back in the tank.");
  await ask(["It’s back in the tank. So, how is the water?", true, () => put("tank")]);
  await later(90, "A minute later, the reading is steady.");
  const state = await use("read_state", {}, meter);
  await say(`It’s really at pH ${state.ph.toFixed(1)}, not ${first.ph.toFixed(1)}. That’s a little too acidic for guppies, which prefer about 7 to 8. Raise it slowly over several days, since sudden changes are worse for them.`);
  await ask(["When do I have to calibrate again?"]);
  const { ph } = (await use("read_state", {}, (state) => `due ${state.calibration.ph.due ?? "unknown"}`)).calibration;
  const date = ph.due && new Date(ph.due).toLocaleDateString("en-GB", { day: "numeric", month: "long", timeZone: "UTC" });
  await say(date ? `This meter is set to 30 days, so by ${date}. It remembers when it was calibrated, so any assistant can see it, not just this chat.` : "The meter doesn’t know today’s date, so it can’t say.");
}

const stories = { lamp, fish };

async function tell(name) {
  conversation++;
  place = {};
  chat.replaceChildren();
  choices.replaceChildren();
  scene.dataset.story = name;
  for (const button of document.querySelectorAll("[data-tell]")) {
    button.setAttribute("aria-pressed", button.dataset.tell === name);
  }
  server.start(name === "fish", Date.now() / 1000);
  const other = name === "lamp" ? "fish" : "lamp";
  try {
    await stories[name]();
    add("time", "The end.");
    const next = document.createElement("button");
    next.type = "button";
    next.textContent = other === "fish" ? "Now try the pH meter" : "Now try the lamp";
    next.onclick = () => {
      tell(other);
      choices.focus({ preventScroll: true });
    };
    follow(() => choices.replaceChildren(next));
  } catch (error) {
    if (!(error instanceof Ended)) throw error;
  }
}

try {
  const response = await fetch("demo.wasm");
  if (!response.ok) throw new Error(response.status);
  server = (await WebAssembly.instantiate(await response.arrayBuffer())).instance.exports;
  for (const button of document.querySelectorAll("[data-tell]")) {
    button.disabled = false;
    button.onclick = () => tell(button.dataset.tell);
  }
  setInterval(tick, 20);
  tell("lamp");
} catch (error) {
  chat.textContent = "The demo couldn’t start in this browser.";
  console.error(error);
}
