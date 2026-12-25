# Implementation notes

How this repository implements the [device extension](../extension/device.md).
The extension defines what a client sees. Everything here is a choice made by
this implementation.

## Structure

| Part | Crates | Runs on |
|---|---|---|
| MCP over JSON-RPC and HTTP, confirmation, resources | `mcp_rs` | Device or host (`no_std`, no heap) |
| Its stdio and sockets on a computer | `mcp_rs`, feature `std` | Host |
| The same on the official Rust SDK | `interop/rmcp-server` | Host (`std`) |
| Serial link to a device | `mcp-gateway`, `mcp-serial` | Host, device |
| Starting an agent when a device has an event | `mcp-wake` | Host |
| Tool descriptions, validation, policy | `mcp-device` | Device (`no_std`, no heap) |
| Devices | `rgb-light`, `heatpump`, `ph-meter`, `spectral-eye`, `whiskers`, `camera` | Device or simulator |

One static tool table drives argument checking, the policy guard and the
`tools/list` JSON. The device writes its structured result once, as JSON text.
The server adds the metadata.

An MCP session and the physical state have different lifetimes. Leases, sensor
readings and recent keys live on the device. A device behind the serial link
therefore ends its leases without a client. A device inside a stdio server, such
as the simulators, stops with that server when the client leaves. **Its leases
don't end and its effects stop halfway**, so don't connect real hardware this
way.

## On the chip

`mcp_rs` reads a message where it was received, and writes a reply only as
it is sent. A reply is formatted from the start for each piece that fits the
send buffer, which costs time but needs no memory for it. `tools/list` for the
light is 9 KB. Each connection needs one buffer for the request and one for the
device's state.

- Each HTTP connection carries one request. Replies are never event streams, and
  there are no sessions.
- Requests from web pages, which have an `Origin`, are refused.
- The device is polled while a slow client receives its reply. After connecting,
  a client has 10 seconds in all, but only 5 to set up TLS and show that it has
  the token.
- The ESP32 serves three clients at a time and refuses others. So anyone on the
  network, also without the token, can keep others out by connecting again and
  again. The light itself goes on.

The server with the light takes 108 KB of flash on the ESP32-C6's processor and 87 KB
on a Cortex-M0+, without WiFi and TLS. To measure it:

```sh
cd footprint
cargo build --release --target riscv32imac-unknown-none-elf --features mcp
size target/riscv32imac-unknown-none-elf/release/dcp-footprint   # the column "text"
```

### TLS

The `tls` feature of `mcp_rs` adds TLS 1.3 with
[`mbedtls-rs`](https://github.com/esp-rs/mbedtls-rs), a wrapper around the C
library Mbed TLS. The rest of the crate still has no heap and no `unsafe`.

- **Trust:** the board makes its key and certificate itself, when
  [`board-setup`](../crates/board-setup) sets it up over USB. Clients must be told
  to trust it. It can't sign others, so a key read from a stolen board can only
  imitate that board.
- **Memory:** each connection needs up to 56 KB of heap, mostly for two buffers of
  16 KB. That was measured on a 64-bit computer, and a 32-bit chip should need less.
- **Time:** every request sets up a new connection, because each carries one
  request. The chip has accelerators for AES, SHA and P-256, but clients usually
  choose X25519, which it has to calculate in software. How long that takes hasn't
  been measured on a chip.
- **The device goes on meanwhile:** the firmware polls it from an interrupt, and
  the server is locked only while a request is handled.
- **Building it for a computer**, as the tests do, needs `clang`, `cmake` and
  `ninja`. For the ESP32-C6, `mbedtls-rs` includes a compiled library.

## Protocol versions

The server supports 2026-07-28 and, through `initialize`, 2025-11-25,
2025-06-18 and 2025-03-26. All reach the same device call and the same guard. Differences for older clients:

- The extension isn't advertised, but tool and result metadata are still sent.
- Hazardous tools are refused, because the server doesn't send requests to the
  client.
- An unknown resource gives `-32002` instead of `-32602`.

`device://local/state` maps to a parameterless, read-only `read_state` tool.
There are no resource subscriptions. Device events go to stderr, and those that a
device declares also to clients that ask for them:

## Events

An agent doesn't have to keep looking. The server supports the
[events extension](https://github.com/modelcontextprotocol/ext-events) (beta) for
2026-07-28. The client polls, and the agent only wakes when something has happened.

- **Only polling**, not `events/stream` or webhooks. A poll is a normal request, so it
  needs no open connection and works the same over stdio, HTTP and USB. The server
  suggests one every second, or every five over HTTP, where each needs a connection.
- **The last 4 events are kept**, for all clients together. The cursor says how far a
  client has read. One that falls behind, or comes back after a restart, gets
  `truncated: true` and what is left.
- **Silence means that nothing happened.** Each poll also reads the state. If the device
  doesn't answer, the poll fails, so an agent doesn't wait for a device that is broken.
- **Events need a date.** On a microcontroller, the server only offers them if it's
  given a clock with `Server::with_clock`.
- **Older firmware is refused** by `mcp-gateway` if it doesn't have the events that the
  gateway would offer.

The [eye](../crates/spectral-eye/README.md#wake-an-agent) and the
[whiskers](../crates/whiskers/README.md#wake-an-agent) declare one event each.
The messages were checked against the extension's JSON schema. Claude Code 2.1.358
connects with 2026-07-28, but nobody has subscribed with it yet: it only offers that
in a local terminal session. For agents that run alone, [`mcp-wake`](../crates/mcp-wake)
polls instead, and starts one for each event.

## On the official SDK

`interop/rmcp-server` serves the same devices with `rmcp`, the official Rust
MCP SDK. The SDK handles the protocol, and the server adds only what the
extension defines. It needs no change to the SDK.

The device has its own thread, so slow hardware doesn't block the protocol, and
leases end without a request. While the hardware blocks, nothing else happens on
that thread, so a lease can then end late.

- If the thread dies during an action, or the device describes its state in
  invalid JSON, the outcome is `unknown` with reason `delivery_unknown`. Without
  a device, the server exits.
- When the client leaves, a tool call that has started is finished. Calls that
  are still waiting are started for up to five more seconds, then dropped. A call
  that is cancelled before it starts does nothing.
- Events are logged to stderr. Lines are lost if the client doesn't read them.

Its tests send the same requests to both servers and compare the replies. Known
differences from `mcp_rs`:

- **A repeated name in a JSON object isn't noticed.** The SDK's parser keeps the
  last value, so `"dryRun": true, "dryRun": false` acts. `mcp_rs` refuses such
  a message with `-32700`.
- The SDK is stricter about the envelope. It gives `-32600` for a wrong
  `jsonrpc` version or `id`, and `-32602` for a client that sends neither
  `initialize` nor `_meta`. It gives no reply to invalid JSON or a cancelled
  call, and has no `ping` on 2026-07-28.
- After `initialize`, the SDK accepts `_meta: null`.
- `resources/read` without a `uri` gives `-32601` instead of `-32602`. Malformed
  confirmation fields give `-32602`, also on tools that need no confirmation.
- Clients on older versions also see the extension advertised, and the SDK
  accepts `2024-11-05` too.
- Closing stdin before the first request is an error.

## Limits

| What | Value |
|---|---|
| Remembered idempotency keys | The last 8 per device, in RAM. Lost on restart |
| Key and argument comparison | 64-bit FNV-1a hashes |
| Outstanding confirmations | The last 4 (32 on the official SDK), valid for 5 minutes. Lost on restart |
| Request over HTTP, with its headers | 4 KB on the ESP32, 8 KB on a computer |
| Picture | 4 MB on a computer. On a chip, what fits into the buffer after the state |
| JSON message | 32 levels deep, 64 object members in all |
| Retry after a failed write or restoration | Every 5 seconds |

A confirmation is kept on the server under a random ID. It approves one call
with the same arguments and controls, once.

## Behaviour of the devices

- **Light:** the only evidence is how much darker it gets when the LED goes off,
  measured within half a second. So after each command that leaves it lit, the
  light goes off for 200 ms, and you see a short blink. `off` is `verified` if
  the light drops as much as it should. A fade to dark, an `off` that changes
  nothing and a setting too dim to measure are `unverified`. Daylight, late
  replies and earlier readings never count as evidence.

  While idle, a reading that no longer agrees ends `verified`. If the room goes
  dark, the light uses the same blink to tell a power cut from fading daylight,
  and emits `external_change`.

  The light checks itself at most once a second, and flashes at most three times
  a second. A flash is coming on from dark, or a colour channel getting at least
  10% brighter after getting that much darker. A `set_light` that would exceed
  the limit is `deferred`. Only a confirmed `strobe` may flash faster. `strobe` (3.5–10 Hz, hazardous) and
  `blink` (at most 3 Hz) are separate tools, so the safety class stays static.

  If a write fails, the light retries until the LED shows the reported state.
  The thresholds are illustrative. A lamp that is stuck on while daylight falls
  suddenly can be mistaken for a power cut.
- **Heat pump:** sends infrared and never gets an answer, so every action ends
  in `unknown` and the state stays `unverified`. It waits three minutes after
  each power-off before it starts again, but forgets this on restart.
- **[pH meter](../crates/ph-meter):** only measures, so `verification` is always
  `unverified`. It reports how its probe was calibrated, and forgets the date if
  it can't be sure that it still applies.
- **[Eye](../crates/spectral-eye):** only measures too. It checks itself with the
  flash of its own lamp, and says `nothing` only if it would have seen something.
  `look` counts as `observe`, although it lights that lamp for a moment.
- **[Whiskers](../crates/whiskers):** only measure as well. They can't check themselves:
  an empty room and a broken laser look the same. So they say when they last felt
  something, and directions with too little light are `unsure`, not empty.
- **[Camera](../crates/camera):** `look` counts as `observe`, although others may care
  that it looks. A call is `deferred` until its picture is ready, and one that didn't
  arrive whole is an error. A chip has memory for one picture, so the one before is kept in
  a file by `mcp-gateway`. It follows the new one, after a text block that says which it is.

The light and the heat pump emit `lease_expired` when a lease ends and `restore_failed` for each
failed attempt.

## Serial link

The link uses the frame format of the Device Context Protocol (DCP) v0.3: a
6-byte header, a CBOR body, COBS and a CRC. Measurements and notes on DCP are
in [`crates/README-dcp.md`](../crates/README-dcp.md). The firmware needs no MCP
version negotiation, resource registry or JSON parser.

- The header carries a kind, a sequence number and a 16-bit tool ID (CRC-16 of
  the name). A preview is its own kind. Argument names starting with `_` are
  reserved: `_idem` (integer) and `_confirmed` (boolean) come from the gateway.
- At connection time the gateway compares a digest of the tool table: names,
  IDs, safety, dry-run, idempotence and input limits, and the names of the events, but not lease policy,
  intervals or outputs. It knows the light, the eye, the whiskers and the camera. A match doesn't
  authenticate the firmware or detect a later swap.
- If no conclusive reply arrives, an action ends as `unknown`. A read or
  preview fails instead, since it can't have had an effect.
- A picture is announced with its size in the result, and the gateway fetches it in
  pieces of up to 2 KB, as CBOR byte strings, which DCP doesn't have. It asks again
  for a lost piece. While a read is `deferred`, the gateway waits for up to 10 seconds.
- Anyone who can write to the bus can claim that a call was confirmed. Use a
  trusted point-to-point connection such as USB. A shared bus first needs
  authenticated transport with replay protection.

See [the light's memory budget](../firmware/esp32c6-light/README.md#link-memory-budget-over-usb).

## Trying it

```sh
cargo build -p rgb-light --features sim --example sim_stdio
cargo build -p heatpump --example heatpump_stdio
python3 interop/device_stdio.py
cargo run --manifest-path interop/rmcp/Cargo.toml
```

`cargo test --workspace` runs the tests, except those for the server on
`embassy-net`. These need `--all-features`, and that needs the tools for
[TLS](#tls) and `openssl`.

The harness can also test the server on the official SDK:

```sh
cargo build --manifest-path interop/rmcp-server/Cargo.toml
cargo run --manifest-path interop/rmcp/Cargo.toml -- \
  interop/rmcp-server/target/debug/{light,heat_pump}
```

[`mcp-serve`](../crates/mcp-serve), the server for ordinary tools, is tested with the
SDK's client too:

```sh
cargo test --manifest-path interop/rmcp/Cargo.toml
```

`device_stdio.py` previews and sends a command to an unplugged light, and reads
back `mismatch`. The Rust harness does this with both devices and both protocol
versions, and with the light also over HTTP. The heat pump's infrared is blocked, which it can't detect, so it
must stay `unverified`. The harness checks every result against the tool's
output schema and the extension's schema.

## Next steps

1. Run the light on an ESP32 with a BH1750 or photoresistor, over WiFi and USB.
2. Run the [eye](../firmware/rp2350-eye) on an RP2350 with an AS7343, and let it
   wake Claude Code. Then the [whiskers](../firmware/rp2350-whiskers) with a VL53L5CX,
   and the [camera](../firmware/rp2350-camera) with an Arducam Mega.
3. Measure how long TLS takes on the chip. If it's too slow, let a connection
   carry several requests.
4. Discuss the extension with an MCP working or interest group. Tool
   Annotations and Triggers & Events are closest. Every official extension
   needs such a group.
5. If it becomes official: move to the `io.modelcontextprotocol` prefix and the
   Apache 2.0 licence. This repository uses MIT.
