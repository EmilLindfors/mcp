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
acting twice.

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
| `safety` | Required. `observe` (reads only), `adjust` (easily reversed), `actuate` (starts or stops a physical process) or `hazardous` (can cause harm or loss) |
| `requiresConfirmation` | `true` if and only if `safety` is `hazardous` |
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

A server MUST reject unknown or malformed controls with error `-32602`, before
anything is actuated. A misspelled `dryRun` must not become a live action.

### Results

The result of a `tools/call` that can change the device MUST carry an
`outcome` in `_meta["no.lindfors/device"]`:

| Outcome | Meaning | `isError` |
|---|---|---|
| `verified` | Done, and a reading confirms it | `false` |
| `applied` | Done by the device itself, not checked by a reading | `false` |
| `unknown` | Sent, but the effect can't be observed | `false` |
| `unknown` | No conclusive reply, so it may have happened | `true` |
| `mismatch` | Sent, but a reading contradicts it | `true` |
| `deferred` | Not done now. `retryAfterMs` says when to try again | `true` |
| `rejected` | Refused by a check. Nothing was actuated | `true` |
| `failed` | Attempted, but nothing was actuated | `true` |

A server MUST NOT report `verified` without a reading taken after the action.
It MUST NOT report `rejected` or `failed` if something may have been actuated.

Results of `observe` tools and [previews](#previews) MUST NOT carry an
`outcome`. An error SHOULD carry a machine-readable `reason`. These have a
defined meaning; servers MAY use others:

| `reason` | Meaning |
|---|---|
| `deferred` | Too soon, for example within `minIntervalMs` |
| `delivery_unknown` | The device didn't answer conclusively |
| `dry_run_unsupported` | The tool has no preview |
| `idempotency_key_reused` | The key belongs to another call |
| `needs_confirmation`, `confirmation_declined` | See [Confirmation](#confirmation) |
| `transmit_failed` | The driver or link failed and nothing was actuated |

If delivery is uncertain, the server MUST leave out `structuredContent`,
because it has no state to vouch for.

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
| `verification` | `pending` (a check is coming), `verified`, `mismatch` or `unverified` (no check is under way) |

`verification` MUST describe the state being reported. If a later step of an
action fails, such as the end of a fade, the device MUST NOT report `verified`
until the state it reports is real.

Checking usually takes time, so an action often returns `applied` with
`verification: pending`. The client then reads the state until `verification`
is no longer `pending`. It SHOULD stop waiting after a time limit of its own.

The output schema SHOULD list only the values the device can report. If it
lists `unverified` alone, a client knows before acting that success can never
be confirmed.

State describes the device now. Another client or a person can change it at any
time, so it doesn't prove which command caused it.

### Previews

A `tools/call` with `dryRun: true` predicts the result. The server MUST NOT
actuate anything, start a lease, or record the idempotency key. The result
MUST carry `dryRun: true` in place of an `outcome`, also if it is an error.

`structuredContent` holds the *current* state, so it still satisfies the output
schema, plus a `preview` object:

| Field | Meaning |
|---|---|
| `admitted` | Whether the device would accept the call now |
| `reason` | Required if not admitted. Same codes as in results |
| `retry_after_ms` | When to try again, if the reason is `deferred` |
| `would_set` | Predicted state, with the field names of the current state |

A tool with `dryRun` SHOULD declare `preview` as an optional property of its
output schema. A preview is no promise, since the device can change before the
real call. The server MUST repeat every check then.

If the tool has no preview, the server MUST return an error with reason
`dry_run_unsupported`, and MUST NOT act.

### Retries

A server that receives an `idempotencyKey` it has recorded MUST NOT act again.

- If the tool and arguments are the same, it returns the recorded outcome. The
  state in the result MAY be the current one.
- Otherwise it returns `rejected` with reason `idempotency_key_reused`.
  Arguments are compared by value: `10` and `10.0` are the same.

A server MUST record the key of every call that may have actuated something. It
MUST NOT record a call that actuated nothing, including one that ends in
`input_required`, so the client can use the key again.

Servers keep keys for a limited time, and may lose them in a restart. A client
that gets `unknown` SHOULD read the state before trying again, and reuse the
key when it does.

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
- If the person declines, the result is `rejected` with reason
  `confirmation_declined`.
- If the client doesn't support form elicitation, the result is `rejected`
  with reason `needs_confirmation`.

### Checks

The server MUST enforce the ranges, intervals and lease limits it declares. It
MUST reject arguments of the wrong type, and MUST NOT convert them: `"false"`
isn't `false`, and `10.9` isn't an integer.

Limits that protect people or equipment SHOULD be enforced where the hardware
is controlled. A gateway in between can fail or be bypassed.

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
  "source": "commanded", "age_s": 1, "verification": "mismatch",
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

- **Claims aren't proof.** A server can lie about its safety class or outcome.
  Clients should rely on them only as far as they trust the server.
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
  with `safety` and `requiresConfirmation`. Results and state have no
  counterpart there.
- **[Tasks](https://github.com/modelcontextprotocol/ext-tasks)** follow work
  that takes a long time. Here the call is finished and the evidence comes
  later. A device can use both.
- **[Events](https://github.com/modelcontextprotocol/ext-events)** could tell
  the client when `verification` or the state changes. This revision only
  supports reading.
- **[Request idempotency (SEP-3182)](https://github.com/modelcontextprotocol/modelcontextprotocol/pull/3182)**
  was closed without being adopted. If the core gets a key, this extension
  should use it.

Outside MCP, the
[Device Context Protocol](https://github.com/device-context-protocol/dcp)
covers the link between a gateway and a microcontroller, and also has dry-run
and units.

## Reference implementation

This repository has a server for 2026-07-28 and two devices: a light with a
sensor, and a heat pump that can never confirm anything. Both run as simulators
over stdio. See [the implementation notes](../docs/implementation.md).

- `crates/mcp-host/tests/extension_schema.rs` validates the examples and what
  both devices send against the schema.
- `interop/rmcp` does the same from a client built with `rmcp`, the official
  Rust SDK. The server doesn't use an official SDK yet.

Nothing has run on real hardware yet.

## Open questions

1. Should `outcome` be a standard field of the tool result? In `_meta` it needs
   no core change, but models don't normally see it.
2. How can a client tell which command a reading confirms, when several clients
   change the same device?
3. Should `safety`, `lease` and `units` become a Primitive Annotations scheme?
4. Are the snake_case state fields right, or should `source`, `age_s` and
   `verification` be one camelCase object?
5. How should one server present many devices, each with its own state?
