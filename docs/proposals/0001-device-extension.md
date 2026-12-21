# Proposal: an MCP device extension for physical-world tools

| | |
|---|---|
| Status | Draft, not yet submitted anywhere |
| Author | Emil Lindfors |
| Targets | MCP 2026-07-28 (stateless core, extensions framework, MRTR) |
| Builds on | Device Context Protocol (DCP) v0.3, github.com/device-context-protocol/dcp |
| Extension id | `no.lindfors/device` (would become `io.modelcontextprotocol/device` if adopted) |
| Reference implementation | `crates/mcp-device`, `crates/heatpump`, `crates/dcp-wire`, `crates/dcp-device` in this repository |

## Abstract

LLM agents increasingly call tools that move things in the physical world:
heaters, locks, valves, pumps. MCP describes *what* a tool takes and returns,
but not the properties that make physical actuation safe: units, limits
enforced where the actuator is, actuations that end on their own, retries
that don't repeat an action, and honest reporting when the effect can't be
observed. This proposal adds those as an MCP extension, plus guidance for
running MCP on microcontrollers and a binary binding for links that can't
carry HTTP.

It deliberately does **not** define a parallel protocol. Since 2026-07-28,
MCP requests are self-contained (no `initialize`, no sessions, no
server-initiated requests), which is what makes MCP feasible on small
devices in the first place.

## Motivation

### What changed in MCP

The 2026-07-28 revision removed protocol-level sessions and the
`initialize` handshake. Every request carries its protocol version and
client capabilities in `_meta`, servers expose `server/discover`, and
server-initiated requests were replaced by multi-round-trip results
(`resultType: "input_required"`). For a device this means no session table,
no held-open streams per client and no requests flowing the other way. A
server is a pure function from request to response.

Streamable HTTP requests also carry `Mcp-Method` and `Mcp-Name` headers, so a
device can route a call without parsing JSON first, and `tools/list` results
carry `ttlMs`, so a device can serve a fixed, pre-rendered list from flash.

### What DCP got right

DCP (Yang, 2026; arXiv:2605.26159) is the most complete prior work on LLM
control of constrained devices. It contributes ideas this proposal keeps:

- **Intent, not register.** Tools such as `set_brightness`, never `write_pwm`.
- **Units in the description.** Every number has a unit.
- **Dry-run as a primitive.** Predict without acting.
- **A compact, framed binary encoding** (6-byte header, CBOR body,
  COBS + CRC-16 for byte streams) and a language-neutral conformance suite.
- **A static tool table** known at compile time.

Our Rust implementation passes DCP's conformance suite and interoperates
with its Python reference Bridge. Measured over a bare-metal baseline, the
protocol layer takes 6.2 KB of flash on Cortex-M0+ and 6.6 KB on RV32IMC
(10.2 / 11.7 KB with wire HMAC), with 0.8 KB of static RAM.

### Where DCP falls short

Each item below was confirmed by running code, not only by reading it:

1. **Replayable integrity.** The optional wire HMAC covers `header || body`
   with no counter or nonce. A captured signed frame is accepted again later.
   Our interop test re-applies a sniffed `set_brightness(100)` through the
   reference Bridge.
2. **Fail-open defaults.** `dcp serve` without `--grant` grants every
   capability in the manifest, including `lock.admin` for the door-lock example.
3. **Coercing validation.** The reference Bridge accepts NaN (also the string
   `"nan"`), converts the string `"false"` to `true`, and truncates `10.9` to
   `10` for an integer in `[0, 10]`.
4. **Safety lives only in the Bridge.** The spec says devices trust the
   Bridge. Anything that can write to the bus (RS-485, a shared MQTT broker)
   bypasses every check. Hardware limits must be enforced on the device.
5. **Timeouts reported as `busy`.** For a non-idempotent actuation a timeout
   means "may have happened"; there is no idempotency key and no read-back.
6. **A thin MCP mapping.** No tool annotations, `returns` not mapped to
   `outputSchema`, results as JSON text, events not exposed to MCP.
7. **Manifest drift is invisible.** Frames carry no manifest version or
   digest, so a device built from a different manifest is found only when a
   call fails. Intent ids are CRC-16 hashes with no collision check.

DCP's repository has had no commits since May 2026. Rather than fork the
protocol, this proposal brings its good ideas into MCP.

## Specification

The proposal has three layers. Layer C is the extension itself and applies
whatever the transport is.

### Layer A: native MCP on IP-capable devices (guidance, no spec change)

ESP32-class devices can speak MCP 2026-07-28 over Streamable HTTP directly:

- dispatch on `Mcp-Method` / `Mcp-Name` before touching the JSON body;
- serve `tools/list` as a constant rendered at build time, with a long `ttlMs`;
- parse only `params.arguments`, against the tool's own schema;
- keep no per-client state (the core protocol no longer needs any);
- terminate TLS at a gateway on the LAN if the device can't afford it.

### Layer B: a binary binding for non-IP links (gateway-local)

For UART, RS-485, BLE, Thread/Zigbee and LoRa links, a gateway translates
between MCP and a compact binding of the *same* stateless messages. This is
how CoAP relates to HTTP. It is not proposed as a new official MCP
transport; the MCP roadmap explicitly keeps the transport set small.

- Framing: DCP's 6-byte header and COBS + CRC-16 framing are reused as is.
- Body: CBOR. The method is an enum (`tools/call`, `tools/list`,
  `resources/read`, …); the tool is identified by its 16-bit id; arguments
  are a CBOR map.
- **Integrity and confidentiality:** a monotonic counter plus an AEAD (e.g.
  AES-CCM, hardware-accelerated on ESP32), or OSCORE (RFC 8613) directly. No
  bespoke MAC construction. This fixes finding 1.
- Every request and reply carries a **digest of the device's tool table**, so
  drift is detected on the first frame (finding 7).

### Layer C: the device extension

A server declares the extension in `server/discover` capabilities under
`extensions["no.lindfors/device"]`. Everything below degrades gracefully:
a client that ignores the extension still gets valid tools, schemas and
standard annotations.

#### Tool description

Each tool's `_meta["no.lindfors/device"]` carries:

| Field | Meaning |
|---|---|
| `safety` | `observe`, `adjust`, `actuate` or `hazardous` |
| `requiresConfirmation` | `true` for `hazardous`. Calls without confirmation get an `input_required` result (MRTR) asking the human |
| `units` | Map of parameter → UCUM code (`Cel`, `%`, `min`). Units also appear in each parameter's description for models that ignore `_meta` |
| `lease` | `{ maxMs, defaultMs?, required }`. Actuations that end on their own |
| `dryRun` | The device can predict the result without acting |
| `minIntervalMs` | Minimum time between applied calls |
| `id` | 16-bit binary id (CRC-16/CCITT of the name, as in DCP) |

The safety class also sets the standard annotations: `readOnlyHint` for
`observe`, `destructiveHint` for `hazardous`, `idempotentHint` from the tool,
and `openWorldHint: true` for all device tools.

`inputSchema` is closed (`additionalProperties: false`) and every numeric
parameter has `minimum`/`maximum`. `outputSchema` describes the structured result.

#### Device-side enforcement (normative)

A conforming device MUST, before actuating:

- reject unknown or duplicate arguments, non-finite numbers, fractional
  values for integer parameters, and values of the wrong type, **without
  coercion**;
- enforce declared ranges and `minIntervalMs`;
- expire leases itself and revert to the state before the leased call,
  regardless of whether any client or gateway is connected;
- deduplicate requests carrying an idempotency key and answer a duplicate
  from the recorded outcome without acting again.

Gateways SHOULD validate too, for fast feedback, but gateway validation is
not a safety mechanism.

#### Request metadata

`params._meta["no.lindfors/device"]` MAY carry `idempotencyKey` (string) and
`dryRun` (boolean). Confirmation is not a flag the client can set: for a
hazardous tool the server answers with an `input_required` result carrying
an elicitation request and an integrity-protected `requestState` bound to
the tool, the exact arguments and an expiry, and runs the tool only on a
retry that echoes that state with an accepted response. Lease duration is an ordinary tool argument when the model should
choose it (e.g. `for_min`), so it stays visible in the schema.

#### Results: outcome and provenance

`structuredContent` holds the tool's output. The result's `_meta` carries
`outcome`:

| Outcome | Meaning |
|---|---|
| `verified` | Applied and confirmed by a reading |
| `applied` | Applied by the device itself, no independent confirmation |
| `unknown` | Emitted but unobservable (IR, RF, a timeout after sending) |
| `mismatch` | Emitted, but a reading contradicts the expected effect (dead channel, unplugged load, external override) |
| `deferred` | Not done now; includes `retryAfterMs` |
| `rejected` / `failed` | Nothing was emitted (`isError: true`) |

Reported state carries `source` (`measured`, `commanded`, `estimated`) and
its age, so a model doesn't confuse "what I asked for" with "what is true".

Verification is usually asynchronous: an actuator and its sensor need time
to settle. A call returns `applied` with verification `pending`; the device
later moves to `verified` or `mismatch` and emits an event. A device that
keeps checking while idle also catches changes made outside MCP (a wall
switch) and reports the measured state instead of the commanded one.

#### Safety classes are per tool

Some hazards depend on argument values (flashing at 1 Hz is harmless, at
10 Hz it can trigger photosensitive seizures). Rather than value-dependent
safety classes, split such capabilities into separate tools with
non-overlapping ranges (`blink` ≤ 3 Hz, `strobe` 3.5–10 Hz, hazardous).
Models handle a clear split better, and the class stays static, so it can
be shown in `tools/list` and checked before any arguments are parsed.

#### State and events

Device state SHOULD also be exposed as resources with timestamps.
Change notifications use `subscriptions/listen` with `resourceSubscriptions`.
Device-originated events (motion, a lease expiring, a fault) are the natural
use case for the roadmap's server-initiated events work.

#### Authorization

Capabilities map to OAuth scopes (`heatpump.write`, `lock.admin`) on the MCP
authorization flow, not to a custom token format. Absent a grant, the
default is deny.

## Rationale

- **An extension, not a protocol.** MCP's stateless core already does what a
  device needs; what's missing is physical semantics. Keeping one protocol
  means every MCP client can use devices without a bespoke bridge.
- **UCUM, not free-form units.** It's the existing machine-readable standard
  (HL7 FHIR, W3C Web of Things), so units can be converted mechanically.
- **Outcome `unknown` as a first-class result.** Without it, timeouts and
  send-and-hope actuators get reported as success or as `busy`, and agents
  retry non-idempotent actions.
- **Leases on the device.** The only place an expiry can't be lost to a
  crashed gateway or a dropped connection.

## Reference implementation

In this repository (all `no_std`, no heap):

- `mcp-device`: tool descriptors as the single source of truth for strict
  validation, the device-side guard (leases, idempotency, intervals,
  confirmation) and the MCP `tools/list` JSON.
- `rgb-light`: a dimmable RGB light with a light sensor, plus a room
  simulator with fault injection. Exercises asynchronous verification,
  `mismatch`, external-change detection, a hazardous tool, dry-run, leases
  and conflicting arguments.
- `mcp-host`: serves a device over MCP stdio, dual-era (2026-07-28 and
  2025-11-25), including the confirmation round-trip.
- `heatpump`: an IR heat pump (mock IR), exercising `outcome: unknown`,
  commanded-state reporting, leases and compressor protection.
- `mcp-serial`, `mcp-gateway`: Layer B. MCP tool calls carried in DCP v0.3
  frames (6-byte header, CBOR body, COBS + CRC), with a tool-table digest
  checked at connect time, events, and a gateway that reports a silent
  device as outcome `unknown` for actuations. Security for shared buses
  (counter + AEAD or OSCORE) is not implemented yet; the current binding
  assumes a point-to-point link such as USB.
- `firmware/esp32c6-light`: the light on an ESP32-C6 (WS2812 + BH1750).
- `dcp-wire`, `dcp-device`: DCP v0.3, conformance-tested.

## Open questions

1. Should the safety class map to `destructiveHint` only for `hazardous`, or
   also for `actuate`?
2. How should a server tell a modern client about asynchronous verification
   results: a resource update on `subscriptions/listen`, or the roadmap's
   server-initiated events?
3. Leases as a tool argument (model-chosen) versus request `_meta`
   (client-chosen), or both?
4. Layer B security: OSCORE directly, or a lighter counter + AEAD profile?
5. How should a gateway present many devices: one MCP server per device, or
   one aggregated server with namespaced tools?
6. Should `outcome` move from `_meta` into a standard result field, given
   the roadmap item on a standardized `tools/call` result format?

## Next steps

1. Report findings 1–3 to the DCP maintainer; finding 1 privately, as their
   SECURITY.md asks.
2. Validate on hardware: the RGB light with a BH1750 or photoresistor on an
   ESP32.
3. Open a discussion with MCP's Triggers & Events working group (device
   events) and propose the extension through the extensions process.
