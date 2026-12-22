# Proposal: an MCP device extension for physical-world tools

| | |
|---|---|
| Status | Draft, not yet submitted anywhere |
| Author | Emil Lindfors |
| Implementation targets | 2026-07-28 stateless profile and 2025-11-25 clients using `initialize` |
| Builds on | Device Context Protocol (DCP) v0.3, github.com/device-context-protocol/dcp |
| Extension id | `no.lindfors/device` (would become `io.modelcontextprotocol/device` if adopted) |
| Reference implementation | `mcp-device`, `mcp-host`, `mcp-serial`, `mcp-gateway` and `rgb-light` |

## Abstract

An MCP tool can successfully send a command to a heater, lock or pump while
the physical device remains unchanged. This proposal gives clients a common
way to discover limits, request previews, interpret outcomes and read back
evidence. Devices enforce those limits locally, even when a gateway fails.
The serial implementation shows how to do this on a microcontroller.

### What to standardize first

Start with one interoperable operation. After a client commands a physical
change, it can read back the current state and tell what evidence supports
the result. This needs only tool calls, a resource and a small set of
namespaced metadata fields. Keep transport selection, firmware memory
budgets and the gateway's internal device IDs local to each implementation.

A client can implement this in stages.

1. An ordinary MCP client lists tools, calls one and reads the JSON state
   resource. It can ignore the extension.
2. An extension-aware client discovers `stateResource`, understands the
   difference between `applied` and `verified`, and can request a preview.
3. A client with a trusted confirmation UI can approve hazardous actions.
   A device continues to enforce local limits regardless of client support.

## Motivation

### Separating protocol versions from firmware

The host implements two request shapes. In its 2026-07-28 profile the client
sends version and capabilities in request metadata, discovers the server
with `server/discover` and can receive `input_required`. Older clients use
`initialize`. Both paths reach the same typed call and the same device guard.
A future revision should be implementable by changing this mapping alone.
A request that declares the stateless version carries a protocol version,
client identity and client capabilities. The host rejects malformed context
before calling a device. Form confirmation requires form support.

An MCP session and physical state have different lifetimes. Lease deadlines,
sensor observations and recent command keys live on the device. Disconnecting
a client must never cancel a pending restoration. The host can independently
keep short-lived confirmation state.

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

The reference implementation keeps the DCP framing and uses MCP for the
client-facing interface.

## Specification

Only Layer C is proposed for MCP standardization. Layers A and B describe
deployment options. Either can implement the same observable behavior.

### Layer A: native MCP on IP-capable devices (guidance, no spec change)

A native implementation can pre-render its tool table in flash and stream
responses through bounded buffers. Validate the complete request envelope,
including duplicate keys and extension controls, before acting. Routing
headers are hints. Check them against the body. The current firmware uses
the serial binding below. Native HTTP and TLS are future work.

### Layer B: a binary binding for non-IP links (gateway-local)

The reference binding reuses DCP v0.3 framing. It carries tool calls, replies,
errors, discovery and events. A state resource read becomes the ordinary
read-only tool call on this link. Firmware has no MCP version negotiation,
resource registry or JSON parser.

- The header carries a kind, sequence and 16-bit tool ID. A CBOR map
  contains scalar arguments. The host encodes a preview in the frame kind.
  The binding reserves `_idem` (integer) and `_confirmed`
  (boolean) for the trusted gateway. Names starting with `_` are reserved on this binding.
  Reject unknown, duplicated or mistyped controls before dispatch.
- The device writes structured JSON once. The binding carries that string
  inside CBOR. The firmware reuses its outgoing wire buffer while formatting.
  See [the light's memory budget](../../firmware/esp32c6-light/README.md#link-memory-budget).
- Discovery compares a tool-table digest at connection time. It covers
  names, IDs, safety, dry-run, idempotence and input constraints. It omits
  lease policy, minimum intervals and outputs. A matching digest does not
  authenticate firmware or detect a later device swap.
- COBS and CRC protect framing against line noise. Anyone able to write to
  the bus can assert confirmation. Use a trusted point-to-point connection.
  Shared links need authenticated transport with replay protection, such
  as OSCORE, before deployment.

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
| `id` | Optional gateway-local ID. The reference binding uses CRC-16/CCITT of the name |

The safety class also sets the standard annotations: `readOnlyHint` for
`observe`, `destructiveHint` for `hazardous`, `idempotentHint` from the tool,
and `openWorldHint: true` for all device tools.

`inputSchema` is closed (`additionalProperties: false`) and every numeric
parameter has `minimum`/`maximum`. `outputSchema` describes the structured result.

#### Device-side enforcement (normative)

A conforming device MUST meet these requirements.

- Reject unknown or duplicate arguments, non-finite numbers, fractional
  values for integer parameters, and values of the wrong type, **without
  coercion**.
- Enforce declared ranges and `minIntervalMs`.
- Refuse an action if the device cannot track its lease, interval or
  requested deduplication key (`policy_capacity`). Check the default lease
  against the same bounds as an explicit lease. A mismatch still counts as
  an emission for cooldown and lease purposes.
- Expire leases locally and restore the previous state even when the
  gateway disconnects. Renewing a temporary setting preserves the original
  restoration target. An explicit stop supersedes it.
- Keep a restoration pending if the driver fails when the lease expires, and
  try again until it succeeds, or a newer command or a detected local
  override (a person using the wall switch) supersedes it. A stop that
  fails supersedes nothing. The reference devices retry every five seconds
  and emit `restore_failed` for each failed attempt.
- Never report a state whose write failed as if it had landed. If a later
  step of an accepted action fails, such as the end of a fade, retry it and
  verify against the reported state, not against the last successful write.
- Deduplicate keyed commands within the device's retention window. Answer
  a duplicate from the recorded outcome without acting again. Don't record
  a call that emitted nothing, so its key can be used to try again.

Gateways SHOULD validate too, for fast feedback, but gateway validation is
not a safety mechanism.

#### Request metadata

`params._meta["no.lindfors/device"]` is an optional object. This draft
accepts two controls.

| Field | Type | Meaning |
|---|---|---|
| `dryRun` | Boolean | Predict without writing hardware, starting a lease or consuming a key |
| `idempotencyKey` | Nonempty string | Reuse only for the same logical actuation |

Reject malformed controls, duplicate object keys and unknown fields inside
this object before dispatch. A misspelled preview option must never start
a live action. Other MCP metadata remains extensible. Negotiate new controls
before sending them. A client MUST establish support before requesting a
preview, since an unrelated MCP server could ignore this metadata entirely.
A model-chosen lease duration remains an ordinary schema argument, e.g.
`for_min`.

The light and heat pump remember the last eight keyed outcomes in RAM, in
insertion order. The key is a 64-bit FNV-1a hash. Reusing it for a different
tool is rejected. Reusing it with different arguments on the same tool can
return the old outcome. The response can include a **current** state
snapshot. Keys are lost on reboot or eviction. A portable client MUST
reconcile uncertain effects before retrying. Durable exactly-once execution
is outside this draft.

#### Confirmation

A hazardous tool requests confirmation through `input_required`. Show the
tool's warning and arguments to the person. The trusted client returns an
accepted form response with `approve: true` and the opaque `requestState`.
A valid challenge is consumed on response, including decline, before any
actuation. A changed tool, arguments, preview flag or key needs fresh
approval. A legacy client without a confirmation channel gets a tool error.

The reference host signs the challenge with a per-process key and keeps at
most 32 outstanding IDs for five minutes. Eviction or restart invalidates
outstanding approvals. This costs no extra device RAM. The signature binds
the request. It cannot prove that a human saw the UI. Deployments must
trust the client and gateway or require a local physical interlock.

#### Results: outcome and provenance

`structuredContent` holds the tool's output. The result's `_meta` carries
`outcome`:

| Outcome | Meaning |
|---|---|
| `verified` | Applied and confirmed by a reading |
| `applied` | Applied by the device itself, no independent confirmation |
| `unknown` | The effect is unobservable or delivery is uncertain |
| `mismatch` | Emitted, but a reading contradicts the expected effect (dead channel, unplugged load, external override) |
| `deferred` | Not done now; includes `retryAfterMs` |
| `rejected` / `failed` | Nothing was emitted (`isError: true`) |

Reported state carries `source` (`measured`, `commanded`, `estimated`) and
its age, so a model doesn't confuse "what I asked for" with "what is true".

If a gateway cannot obtain a conclusive reply, it reports `outcome: unknown`
with `isError: true`, a text diagnostic and no `structuredContent`. An
indeterminate delivery cannot supply state that satisfies the tool's output
schema. A device with a valid result of its own can use `unknown` for an
unobservable effect, such as a command emitted via IR.

On a preview the result metadata contains `dryRun: true` and omits the
actuation outcome. Successful previews must still satisfy `outputSchema`.
The light returns the required current state fields alongside `would_set`
and predicted RGB and illuminance values. The prediction fields (`dry_run`,
`admitted`, `would_set`) are not part of the declared schema yet, so schema
validation covers only the state fields.

Verification is usually asynchronous. An actuator and its sensor need time
to settle. A call can return `applied` with verification `pending`. The light
later moves to `verified` or `mismatch`, emitting an event on mismatch. It
also checks for external changes, such as a wall switch, while idle.

#### Safety classes are per tool

Some hazards depend on argument values. For example, flashing lights can
trigger photosensitive seizures. The example uses separate tools with
non-overlapping ranges (`blink` ≤ 3 Hz, `strobe` 3.5–10 Hz, hazardous).
Models handle a clear split better, and the class stays static, so it can
be shown in `tools/list` and checked before any arguments are parsed.
The example thresholds are illustrative. A real interlock must account
for the combined effect of rapid calls across tools.

#### State and events

A device with a readable state SHOULD publish a JSON resource via
`resources/list` and `resources/read`. The modern discovery capability
`extensions["no.lindfors/device"].stateResource` gives its URI. Treat the URI
as opaque and scoped to the connected server. The reference host maps
`device://local/state` only to a parameterless, read-only `read_state` tool.

The host MUST fetch state on each read and report a read failure if the
device is unavailable. The modern response uses `ttlMs: 0`. A URI that the
server does not serve returns JSON-RPC `-32602` in 2026-07-28 and `-32002`
in the legacy profile. A fresh
snapshot can still contain an older observation. Report its source and
age, including the age of sensor evidence separately from the age of the
command.

State fields are device-specific, but a client can only compare evidence
across devices if some names are shared. A state object SHOULD contain these.

| Field | Meaning |
|---|---|
| `source` | `measured`, `commanded` or `estimated`. Use `estimated` for a state assumed after a restart, before any command |
| `age_s` | Seconds since that state was measured, commanded or assumed |
| `verification` | `pending`, `verified`, `mismatch` or `unverified` |

A client reads until `verification` leaves `pending`. `unverified` means that
no check is under way, so it should stop waiting. Commanding again won't
produce evidence either. The output schema SHOULD list only the values a
device can report for these fields. The heat pump lists `unverified` alone, so
a client can know before acting that success can't be confirmed. The light
adds `measured_lux` and `measured_age_s`.

State describes the device now. A later command or a wall
switch can change it, so it cannot prove which command caused the change.

The reference host logs events to stderr. Subscription support, event
replay and command-specific verification receipts are future work.

#### Example and conformance checks

A modern client discovers the URI and calls `set_light`. These are the
relevant request fields, omitting the JSON-RPC envelope.

```json
{
  "method": "tools/call",
  "params": {
    "name": "set_light",
    "arguments": {"brightness": 100},
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientInfo": {"name": "device-smoke", "version": "1"},
      "io.modelcontextprotocol/clientCapabilities": {},
      "no.lindfors/device": {"idempotencyKey": "light-test-1"}
    }
  }
}
```

If the driver succeeds, the light reports `outcome: applied` and
`verification: pending`. Read the discovered URI with `resources/read` using
the same protocol metadata. With an unplugged lamp the sensor later reports
`verification: mismatch`. A client should surface that discrepancy and stop
automatic retries.

Run [the stdio example](../../interop/device_stdio.py) from the workspace.

```sh
cargo build -p rgb-light --features sim --example sim_stdio
python3 interop/device_stdio.py
```

The standalone Rust harness uses `rmcp` 3.16.0 over stdio with two simulated
devices. The unplugged light ends in `mismatch`. The heat pump's IR is
blocked, which it can't detect, so it must stay `unverified` with outcome
`unknown`. The same client code reads both back. The harness validates every
structured result, previews and state reads included, against the advertised
output schema, which doesn't describe the prediction fields. It exercises both protocol lifecycles, modern form
confirmation and the missing-resource error in each version.

```sh
cargo build -p heatpump --example heatpump_stdio
cargo run --manifest-path interop/rmcp/Cargo.toml
```

| Case | Expected observation |
|---|---|
| Preview with a valid tool | No physical write and no outcome claiming application |
| Duplicate or malformed controls | Request rejected before any write |
| Repeat an accepted confirmation after cooldown | No second actuation |
| Disconnect or report a flush error during an action | Unknown effect if no conclusive reply arrives |
| Read after a lost reply | Current state or explicit read failure |
| Lose the gateway during a lease | Device still attempts restoration at expiry |
| Driver fails when a lease expires | Restoration stays pending and succeeds once the driver recovers |
| Driver fails during a fade or effect | State shows `mismatch` or `pending`, never `verified`, until the write lands |
| Command a device without a sensor | State stays `commanded` and `unverified`, whatever the physical effect |
| Client ignores all extension metadata | Tools and resource remain usable, hazardous actions require approval |

#### Authorization

For a network deployment, map capabilities to OAuth scopes such as
`heatpump.write` or `lock.admin` on the MCP authorization flow. Deny an
action without the appropriate grant. The stdio demonstration relies on
local access controls and implements no OAuth grants.

## Rationale

- **MCP extension.** Standard tools and resources let clients read device
  state even if they ignore all extension metadata.
- **UCUM.** It's an existing machine-readable standard
  (HL7 FHIR, W3C Web of Things), so units can be converted mechanically.
- **Outcome `unknown` as a first-class result.** Without it, timeouts and
  send-and-hope actuators get reported as success or as `busy`, and agents
  retry non-idempotent actions.
- **Leases on the device.** The only place an expiry can't be lost to a
  crashed gateway or a dropped connection.

## Reference implementation

The embedded crates build with `no_std` and use no heap. The stdio host,
gateway and simulator use `std`.

- `mcp-device`: tool descriptors as the single source of truth for strict
  validation, the device-side guard (leases, idempotency, intervals,
  confirmation) and the MCP `tools/list` JSON.
- `rgb-light`: a dimmable RGB light with a light sensor, plus a room
  simulator with fault injection. Exercises asynchronous verification,
  `mismatch`, external-change detection, a hazardous tool, dry-run, leases
  and conflicting arguments.
- `mcp-host`: serves a device over MCP stdio, dual-era (2026-07-28 and
  2025-11-25), including confirmation and live state resources.
- `heatpump`: an IR heat pump (mock IR), exercising `outcome: unknown`,
  state that can never be verified, previews, leases and compressor
  protection. Served over stdio by the `heatpump_stdio` example.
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
2. How should a resource update identify the exact command being verified
   when several clients can change the same device?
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
2. Validate on hardware with the RGB light with a BH1750 or photoresistor on an
   ESP32.
3. Open a discussion with MCP's Triggers & Events working group (device
   events) and propose the extension through the extensions process.
