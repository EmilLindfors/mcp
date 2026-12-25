# Device extension

| | |
|---|---|
| Identifier | `no.lindfors/device` |
| Status | Experimental and unofficial. It can change without notice |
| Protocol revision | 2026-07-28 |
| Author | Emil Lindfors |
| Schema | [`device.schema.json`](device.schema.json), with [examples](examples) |
| AI disclosure | The text, schema and reference implementation were written largely by Claude Code |

## Abstract

A tool that switches a heater, light or lock can succeed as software while
nothing happens in the room. This extension lets a client find out what a
physical action did, and how the device knows. A client can preview an
action, tell "sent" from "confirmed", read the state back, and retry without
acting twice. A device can also say how its sensors were calibrated.

It adds metadata to `tools/list` and `tools/call`, and names one resource. It
adds no methods. A client that ignores it still sees ordinary tools.

## Motivation

`isError: false` says that a tool ran. For physical devices that leaves three
questions open.

- **Did it work?** An infrared remote gets no acknowledgement. A lamp driver
  accepts writes while the lamp is unplugged. A model told "success" will
  report that the heating is on.
- **Can I try again?** After a lost reply, the action may or may not have
  happened. Repeating it can be harmless or can feed the cat twice.
- **What will it do?** Some actions are worth checking first, by a person or a
  model, without moving anything.

The core hints (`readOnlyHint`, `destructiveHint`, `idempotentHint`) describe a
tool before a call. Nothing describes the effect after one.

## Specification

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are to be interpreted
as described in [BCP 14](https://www.rfc-editor.org/info/bcp14) when, and only
when, they appear in all capitals.

"The device" means the server together with whatever it controls. This
extension doesn't define how the two communicate.

Names inside `_meta` use camelCase, as in MCP. Names in the device's JSON state
use snake_case, because the model reads them next to fields the device defines.

### Negotiation

A server advertises the extension in `capabilities.extensions`:

```json
{ "no.lindfors/device": { "stateResource": "device://local/state" } }
```

| Setting | Meaning |
|---|---|
| `stateResource` | Optional URI of a resource with the [device state](#state) |
| `revision` | Absent in this first revision. A peer SHOULD NOT use the extension with a `revision` it doesn't know |

A client that understands the extension SHOULD advertise it too, with an empty
object. A server MAY send the metadata below to every client, since clients
ignore `_meta` keys they don't know.

A client MUST NOT send [request controls](#request-controls) to a server that
doesn't advertise the extension. Such a server ignores `dryRun` and acts.

### Tool metadata

A tool that reads or changes the device carries this object in
`_meta["no.lindfors/device"]`:

| Field | Meaning |
|---|---|
| `safety` | Required. `observe` (reads only), `adjust` (easily reversed), `actuate` (starts or stops a physical process) or `hazardous` (can cause harm or loss, so each call needs [confirmation](#confirmation)) |
| `dryRun` | The tool supports [previews](#previews) |
| `minIntervalMs` | Shortest time between two actions of this tool |
| `lease` | `{ maxMs, defaultMs?, required? }`. The action can end by itself, see [Leases](#leases) |
| `units` | [UCUM](https://ucum.org/) code for each input parameter that has a unit |

The metadata doesn't replace the core annotations. `readOnlyHint` MUST be
`true` exactly for `observe`, and `destructiveHint` MUST be `true` for
`hazardous`. The safety class applies to every call of the tool. If the hazard
depends on an argument, use separate tools.

Clients MUST treat this metadata as a claim by the server. It isn't proof
that a tool is safe.

### Request controls

A client MAY add `_meta["no.lindfors/device"]` to a `tools/call` request:

| Field | Meaning |
|---|---|
| `dryRun` | `true` asks for a [preview](#previews) |
| `idempotencyKey` | Nonempty string that identifies one intended action, see [Retries](#retries) |

A client MUST NOT send a key together with `dryRun: true`, since a preview is
not an action. A key has no effect on `observe` tools.

A server MUST reject unknown, malformed or conflicting controls with error
`-32602`, before anything is actuated. A misspelled `dryRun` must not become a
live action.

### Results

Each complete result of a `tools/call` that can change the device MUST carry an
`outcome` in `_meta["no.lindfors/device"]`:

| Outcome | Meaning | `isError` |
|---|---|---|
| `verified` | Done, and a reading confirms it | `false` |
| `applied` | Done or started by the device itself, not checked by a reading | `false` |
| `unknown` | Sent, but the effect can't be observed | `false` |
| `unknown` | No conclusive reply, so it may have happened. The `reason` is `delivery_unknown` | `true` |
| `mismatch` | Sent, but a reading contradicts it | `true` |
| `deferred` | Not done now. `retryAfterMs` says when to try again | `true` |
| `rejected` | Refused by a check. Nothing was actuated | `true` |
| `failed` | Attempted, but nothing was actuated | `true` |

A server MUST NOT report `verified` without a reading taken after the action.
It MUST NOT report `rejected` or `failed` if something may have been actuated.

An action that takes time, such as a fade, returns `applied` when it starts. If
it fails later, the device MUST show that in its [state](#state).

Results of `observe` tools and [previews](#previews) MUST NOT carry an
`outcome`. An error SHOULD carry a machine-readable `reason`, a nonempty
string. If several checks fail, the server MAY report any one of them. These
reasons have a defined meaning; servers MAY use others:

| `reason` | Meaning |
|---|---|
| `deferred` | Too soon, for example within `minIntervalMs`. `retryAfterMs` is required |
| `delivery_unknown` | The device didn't answer conclusively |
| `dry_run_unsupported` | The tool has no preview |
| `idempotency_key_reused` | The key belongs to another call |
| `needs_confirmation`, `confirmation_declined` | See [Confirmation](#confirmation) |
| `transmit_failed` | The driver or link failed and nothing was actuated |

With `delivery_unknown`, the server MUST leave out `structuredContent`, because
it has no state to vouch for.

### State

A device whose state can be read SHOULD publish it as a JSON resource and name
it in `stateResource`. The server MUST fetch the state on each read, and MUST
return an error rather than an old state if the device is unavailable.

The JSON object, and the `structuredContent` of tools that return the state,
MUST contain these fields next to those the device defines:

| Field | Meaning |
|---|---|
| `source` | `measured`, `commanded` (what was last asked for) or `estimated` (assumed, for example after a restart) |
| `age_s` | Seconds since that state was measured, commanded or assumed |
| `verification` | Whether a reading agrees with the current setting, which is the last one the device accepted: `pending` (a check is coming), `verified`, `mismatch` or `unverified` (no useful check is possible) |
| `checked_age_s` | Seconds since the reading behind `verified` or `mismatch`. Required with those two |

A call that ends in `failed` doesn't change the current setting. Neither does a
[lease](#leases) that has ended until the old state is back.

`source: measured` with `verification: mismatch` means that the device reports
what it measured, and that this isn't what it was set to. Someone may have used
a wall switch.

A reading only counts if it could have come out differently:

- The device MUST NOT report `verified` if the reading would also have fitted
  equipment that did nothing, or that still shows an earlier setting. A lamp at
  1% may be too dim for the sensor to tell from one that is unplugged. That is
  `unverified`. Repeating a command doesn't turn such a reading into evidence.
- If a later reading no longer agrees, or the sensor stops answering, the device
  MUST stop reporting `verified`. `checked_age_s` MUST only restart when a new
  reading has been compared with the setting.
- If a later step of an action fails, such as the end of a fade, the device
  MUST NOT report `verified` until the setting has been reached.

Checking usually takes time, so an action often returns `applied` with
`verification: pending`. The client then reads the state until `verification`
is no longer `pending`. It SHOULD stop waiting after a time limit of its own.

The output schema SHOULD list only the values the device can report. If it
lists `unverified` alone, a client knows before acting that success can never
be confirmed.

State describes the device now. Another client or a person can change it at any
time, so it doesn't prove which command caused it.

### Calibration

A sensor can drift without its readings looking any different. The state MAY have
a `calibration` object that says how the measured values were calibrated. Each
key is the name of a field next to `calibration`:

```json
{
  "ph": 6.82, "temperature": 21.4,
  "source": "measured", "age_s": 1, "verification": "unverified",
  "calibration": {
    "ph": {
      "status": "calibrated", "at": "2026-12-22", "due": "2027-01-21",
      "points": [4, 7, 10]
    }
  }
}
```

| Field | Meaning |
|---|---|
| `status` | Required. `calibrated` (compared with a known reference, here or by the maker), `overdue` (calibrated, but `due` has passed), `uncalibrated` (never compared with one, or erased) or `unknown` (the device can't tell) |
| `at` | UTC date of the calibration, as `YYYY-MM-DD`. If its points were calibrated on different days, that of the oldest one |
| `due` | Last UTC date that the calibration is good for, in the same format, if the maker or owner has set one. Required with `overdue` |
| `points` | Reference values that were used, at least one, in the unit of the measured field |

- With `uncalibrated` or `unknown`, the server MUST leave out the other three.
- **The device MUST NOT guess.** An entry describes the calibration behind the
  value shown, as far as the device knows. It MUST leave out each of `at`, `due`
  and `points` that it has reason to doubt, such as `at` if the clock wasn't set.
- If the device notices that the sensor was replaced, it MUST NOT report the old
  calibration any more. The status is `unknown` unless it knows that of the new
  sensor.
- While a calibration is running, `status` MUST be `unknown`. After one with an
  unclear result, it MUST stay `unknown` until the device knows what the sensor
  has.
- A device that doesn't know today's date can't report `overdue`. It reports
  `calibrated`, and the client SHOULD compare `due` with its own date.
- A value computed from several sensors only has an entry if the result itself
  was compared with a reference.

A measured field without an entry has the status `unknown`. Without `at`, the age
is unknown. Without `due`, the device doesn't say whether the calibration is too
old. Values far outside `points` are less certain.

An entry MAY have more fields that only fit that sensor, such as the slope of a
pH probe. If a tool replaces the old calibration, a mistake can't be undone, so
the tool SHOULD be `hazardous`. Setting a scale to zero before weighing isn't a
calibration.

### Previews

A `tools/call` with `dryRun: true` predicts the result. The server MUST NOT
actuate anything or start a lease. The result
MUST carry `dryRun: true` in place of an `outcome`, also if it is an error.

Invalid arguments give an error, as in a real call. With valid arguments the
preview succeeds with `isError: false`, even if the device would refuse the
call now. `admitted` then says so. A preview never asks for confirmation. For a
`hazardous` tool, `admitted` is `false` with reason `needs_confirmation`.

`structuredContent` holds the *current* state, so it still satisfies the output
schema, plus a `preview` object:

| Field | Meaning |
|---|---|
| `admitted` | Required. Whether the device would accept the call now |
| `reason` | Required if not admitted, otherwise absent. Same codes as in results |
| `retry_after_ms` | Required if the reason is `deferred`. When to try again |
| `would_set` | Required. Predicted state, with the field names of the current state where they exist |

A tool with `dryRun` SHOULD declare `preview` as an optional property of its
output schema. A preview is no promise, since the device can change before the
real call. The server MUST repeat every check then.

If the tool has no preview, the server MUST return an error with reason
`dry_run_unsupported`, and MUST NOT act.

### Retries

An `idempotencyKey` stands for one intended action. The part that controls the
hardware MUST record the key of every call that may have actuated something,
and MUST NOT act again on a key it has recorded.

- If the tool and arguments are the same, the server returns the recorded
  outcome. The state in the result MAY be the current one.
- Otherwise it returns `rejected`, normally with reason
  `idempotency_key_reused`. Arguments are compared by value: `10` and `10.0`
  are the same.
- If the first call is still running, the second MUST NOT act. The server MAY
  wait and return the same result.

A call that actuated nothing MUST NOT be recorded, including one that ends in
`input_required`. The client can use its key again.

What to do after `unknown` depends on `isError`:

- **`true`: the reply was lost.** The client SHOULD read the state, then repeat
  the call with the *same* key. The device acts only if the first call never
  arrived.
- **`false`: it was sent, but nothing can confirm it.** The same key returns
  `unknown` again and sends nothing. Sending again is a new action and needs a
  *new* key.

The same goes for `mismatch`. After fixing the cause, such as plugging in the
lamp, the client needs a new key to try again.

A key applies to the whole server, across tools and connections. Servers
remember a limited number of keys and may forget them in a restart, so a client
SHOULD repeat a call soon or not at all.

### Leases

A tool with `lease` can make a change that ends by itself. The tool takes the
duration as an ordinary argument. When the time is up, the device returns to
the state from before the change.

- The part that controls the hardware MUST end the lease itself, so that a
  lost connection or a crashed client can't prevent it.
- Renewing a lease MUST keep the original state to return to.
- If returning fails, the device MUST keep trying until it succeeds, or until
  a newer command or a person at the device overrides it. A command that fails
  overrides nothing.

### Confirmation

A server MUST NOT run a `hazardous` tool until a person has approved that call.
It asks with a core `input_required` result that contains a form elicitation
showing the tool's warning and arguments.

- An approval MUST apply to one call, and only with the same tool, arguments
  and controls. It MUST expire.
- If the person declines or cancels, the result is `rejected` with reason
  `confirmation_declined`.
- If a retry has no answer to the question, the server SHOULD ask again.
- If the client doesn't support form elicitation, the result is `rejected`
  with reason `needs_confirmation`.

### Checks

The server MUST enforce the ranges, intervals and lease limits it declares. It
MUST reject arguments of the wrong type, and MUST NOT convert them: `"false"`
isn't `false`, and `10.9` isn't an integer.

Limits that protect people or equipment SHOULD be enforced where the hardware
is controlled. A gateway in between can fail or be bypassed.

### Out of scope

The producer, model and serial number of the equipment, and when it was last
serviced, don't change what a client can conclude about an action. A device can
add them to its state or publish them as a separate resource. Serial numbers
can identify a household, so a server shouldn't send them by default.

## Example

A light is unplugged. The client doesn't know that. The JSON-RPC envelope and
the required core metadata are left out.

```json
{
  "method": "tools/call",
  "params": {
    "name": "set_light",
    "arguments": { "brightness": 100 },
    "_meta": { "no.lindfors/device": { "idempotencyKey": "evening-1" } }
  }
}
```

The driver accepts the command:

```json
{
  "structuredContent": {
    "on": true, "brightness": 100,
    "source": "commanded", "age_s": 0, "verification": "pending"
  },
  "isError": false,
  "_meta": { "no.lindfors/device": { "outcome": "applied" } }
}
```

A moment later the client reads `device://local/state`. The light sensor saw
no change, so the client can say that the lamp didn't come on:

```json
{
  "on": true, "brightness": 100,
  "source": "commanded", "age_s": 1,
  "verification": "mismatch", "checked_age_s": 0,
  "measured_lux": 39.5, "expected_lux": 327.7
}
```

## Compatibility

The extension only adds optional metadata and one resource. Without it, a
client sees normal tools, schemas, annotations and results, and hazardous
tools still ask for confirmation. It loses the difference between `applied`
and `verified`, except where a model reads it in the state.

A server without the extension works as before. The client must not send it
controls, and must not assume that a success was checked.

## Security considerations

- **Claims aren't proof.** A server can lie about its safety class, outcome or
  calibration. Clients should rely on them only as far as they trust the server.
- **Dates depend on a clock.** A device that gets the time from the network
  without protection can be given a wrong date, and then a calibration looks
  newer or older than it is.
- **Confirmation depends on the client.** The server can bind an approval to a
  call, but can't tell whether a person saw the question. Where that isn't
  enough, use a physical interlock.
- **Keys aren't secrets.** An idempotency key prevents accidents, not attacks.
  A server shared by several users should scope keys to the user.
- **State can be private.** It can reveal whether anyone is at home. Apply the
  same access control to reading it as to the tools.
- **Combined effects.** Per-tool limits don't cover several tools used
  together. The device has to check the combination where it matters.

## Relation to other MCP work

Checked in December 2026. The drafts can change.

- **[Runtime Annotations](https://github.com/modelcontextprotocol/experimental-ext-tool-annotations/pull/9)**
  (`tools/resolve`) narrows a tool's hints for given arguments. A preview here
  predicts the physical state and whether the device would accept the call now.
  They can be used together.
- **[Primitive Annotations](https://github.com/modelcontextprotocol/experimental-ext-tool-annotations)**
  could carry the tool metadata as a scheme, and **Action Metadata** overlaps
  with `safety`. **Data Labels** in the same repository puts labels on results,
  but they classify the data. They don't say whether an action worked.
- **[Tasks](https://github.com/modelcontextprotocol/ext-tasks)** follow work
  that takes a long time. Here the call is finished and the evidence comes
  later. A device can use both.
- **[Events](https://github.com/modelcontextprotocol/ext-events)** can tell
  the client when `verification` or the state changes. This extension only
  covers reading. A server can support both, as the eye below does.
- **[Request idempotency (SEP-3182)](https://github.com/modelcontextprotocol/modelcontextprotocol/pull/3182)**
  was closed without being adopted. If the core gets a key, this extension
  should use it.

Outside MCP, the
[Device Context Protocol](https://github.com/device-context-protocol/dcp)
covers the link between a gateway and a microcontroller, and also has dry-run
and units.

## Reference implementation

This repository has six devices: a light with a sensor, a heat pump that can
never confirm anything, a pH meter that reports its calibration, an eye that
tells colours, whiskers that feel distances, and a camera. All run as simulators.
There are two servers for 2026-07-28, and the last four only run behind the second. See
[the implementation notes](../docs/implementation.md).

- `interop/rmcp-server` is built on `rmcp`, the official Rust SDK, without
  changing the SDK. The SDK's parser keeps the last of two equal names in a JSON
  object, so this server can't refuse a `dryRun` that is sent twice with
  different values.
- `crates/mcp_rs` is small enough for a microcontroller, and needs neither
  an SDK nor a heap. It also runs on a computer, over stdio or HTTP.
  Tests compare its replies with those of the SDK server.
- `crates/mcp_rs/tests/extension_schema.rs` validates the examples and what
  the devices send against the schema.
- `interop/rmcp` does the same from a client built with `rmcp`, and can run
  against either server.

Nothing has run on real hardware yet.

## Open questions

1. Should `outcome` be a standard field of the tool result? In `_meta` it needs
   no core change, but models don't normally see it.
2. How can a client tell which command a reading confirms, when several clients
   change the same device?
3. Should `safety`, `lease` and `units` become a Primitive Annotations scheme?
4. Are the snake_case state fields right, or should `source`, `age_s` and
   `verification` be one camelCase object?
5. Should a reading state its accuracy? `calibration` says when and with what the
   sensor was compared, but not how far off it may be. The pH meter here has no
   way to know that.
6. Should a server say how many keys it remembers, and for how long?
7. How should one server present many devices, each with its own state?
