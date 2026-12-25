# mcp (rework)

A minimal Rust MCP stack for devices: `no_std`, no heap, sans-IO. A
microcontroller with a network can serve MCP by itself. One without can be
reached through a small host, such as a Raspberry Pi.

`mcp_rs` 0.2 and `mcp-device` are meant for crates.io, but aren't published yet. The
other crates are only for use here. `mcp_rs` 0.1 was a different library, based on
tokio. It's kept unchanged in [`legacy/`](legacy/).

## Design direction

Whatever serves MCP, a device accepts typed calls and owns its limits, timers
and evidence about what happened.
The [device extension](extension/device.md) starts with
one question a client needs answered after a write. Did the physical state
actually change?

The server exposes a parameterless, read-only `read_state` tool as the JSON
resource `device://local/state`. Both supported MCP profiles can list and
read it. An extension-aware client can find the URI in the modern discovery
capability `extensions["no.lindfors/device"].stateResource`. A read fetches
the current snapshot. Check its source, age and verification status before
retrying an uncertain action.

The serial binding assumes a trusted point-to-point connection. Over HTTP every
request needs a token. The ESP32 encrypts the connection with TLS. The simulated
light doesn't, so use that only on your own computer. The client showing confirmation prompts must also be trusted. The
experimental stack has no shared-bus authentication or durable deduplication
across resets.

## Crates

| Crate | Purpose |
|---|---|
| [`mcp-device`](crates/mcp-device) | Physical-world semantics for MCP tools: static tool descriptors, strict validation, a device-side guard (leases, idempotency, rate limits, confirmation), outcome/provenance types, and MCP 2026-07-28 `tools/list` JSON generation |
| [`rgb-light`](crates/rgb-light) | Test device: a dimmable RGB light with a light sensor for read-back. Verification (`pending` → `verified`/`mismatch`), external-change detection, a hazardous `strobe` tool, dry-run, leases, fades. Includes a room simulator (`sim` feature) |
| [`mcp_rs`](crates/mcp_rs) | The MCP server, for microcontrollers and computers: `no_std`, no heap, no `unsafe`. Serves any `Device` over JSON-RPC and Streamable HTTP. Supports 2026-07-28 (stateless, `server/discover`, confirmation via `input_required`) and older clients (`initialize`), with live state resources. Feature `embassy-net` adds a ready network loop, and `std` serves over stdio or HTTP on a computer |
| [`mcp-serve`](crates/mcp-serve) | A small server for ordinary tools on a computer, not devices: Streamable HTTP, fixed tokens and OAuth, with few dependencies |
| [`mcp-serial`](crates/mcp-serial) | Binary binding of MCP tool calls over DCP v0.3 framing (COBS + CRC + CBOR), for devices on serial links: no JSON parser on the device, tool-table digest for drift detection |
| [`mcp-gateway`](crates/mcp-gateway) | Serves a serial-attached device as an MCP server on stdio; a silent device yields outcome `unknown` for actions |
| [`mcp-wake`](crates/mcp-wake) | Starts an agent when a device has an event, for example to take a picture when the whiskers feel something |
| [`atlas-ezo`](crates/atlas-ezo) | Atlas Scientific EZO circuits over I2C, without waiting for them. Has simulated ones for tests |
| [`board-setup`](crates/board-setup) | Gives a board its WiFi network over USB, and lets it make its own TLS key and token |
| [`ph-meter`](crates/ph-meter) | A pH meter that also says when its probe was calibrated, and how |
| [`spectral-eye`](crates/spectral-eye) | An eye: sees the light in the room, and with its own lamp the colour of what is in front of it. Knows when it can't see, and can wake an agent when the light changes |
| [`whiskers`](crates/whiskers) | Whiskers: feel how far things are in 8×8 directions, without touching them. Know what they can't feel, and can wake an agent when something comes, goes or moves |
| [`camera`](crates/camera) | A camera: takes a picture when asked, never an old or damaged one |
| [`i2c-bench`](crates/i2c-bench) | Tools for setting up I2C sensors over MCP: find them, watch their readings and calibrate them. Knows the Atlas Scientific EZO circuits |
| [`firmware/esp32c6-light`](firmware/esp32c6-light) | ESP32-C6 firmware: onboard WS2812 + optional BH1750, by itself over WiFi or through `mcp-gateway` over USB (builds; not yet run on hardware) |
| [`firmware/rp2350-eye`](firmware/rp2350-eye) | RP2350 firmware: the eye with an AS7343 sensor, through `mcp-gateway` over USB (builds; not yet run on hardware) |
| [`firmware/rp2350-whiskers`](firmware/rp2350-whiskers) | The same for the whiskers with a VL53L5CX sensor (builds; not yet run on hardware) |
| [`firmware/rp2350-camera`](firmware/rp2350-camera) | The same for the camera with an Arducam Mega (builds; not yet run on hardware) |
| [`heatpump`](crates/heatpump) | Second test device: an IR heat pump that never acknowledges. Exercises outcome `unknown`, state that stays `unverified`, dry-run, leases and compressor protection with a mock IR sink |
| [`dcp-wire`](crates/dcp-wire) | Device Context Protocol v0.3 wire format; passes the upstream conformance suite |
| [`dcp-device`](crates/dcp-device) | Sans-IO DCP device runtime; interoperates with the Python reference Bridge |

See [`crates/README-dcp.md`](crates/README-dcp.md) for DCP measurements and
findings, [`extension/device.md`](extension/device.md) for the MCP extension with
its [JSON Schema](extension/device.schema.json), and
[`docs/implementation.md`](docs/implementation.md) for how the crates implement it.

## Try it

```sh
cargo test --workspace --all-features
cargo run -p heatpump --example tools_list
```

Run the simulated light as an MCP server and connect a client to it, for
example Claude Code:

```sh
cargo build -p rgb-light --features sim --example sim_stdio
claude mcp add rgb-light -- "$PWD/target/debug/examples/sim_stdio"
```

Or over HTTP, as the ESP32 does on WiFi, but without TLS:

```sh
RGB_SIM_HTTP=127.0.0.1:8080 RGB_SIM_TOKEN=choose-a-secret target/debug/examples/sim_stdio
claude mcp add --transport http rgb-light http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer choose-a-secret"
```

To exercise the simulator without an MCP client, run the following after
building `sim_stdio`. It checks preview behavior, then simulates an unplugged
light. The driver reports `applied` and the read-back reports `mismatch`.

```sh
python3 interop/device_stdio.py
```

The heat pump runs the same way. With `HEATPUMP_SIM_FAULT=blocked` its
commands never reach the unit, and a client can't tell the difference: the
outcome is `unknown` either way.

```sh
cargo build -p heatpump --example heatpump_stdio
```

Run the SDK compatibility harness after building both simulators. It uses
`rmcp` 3.16.0 to exercise both MCP `2026-07-28` and `2025-11-25`, over stdio
and for the light also over HTTP. It validates every structured result against the advertised output schema and
the extension's own schema.

```sh
cargo run --manifest-path interop/rmcp/Cargo.toml
```

[`interop/rmcp-server`](interop/rmcp-server) serves the same two devices with
the official Rust SDK. See [the notes](docs/implementation.md#on-the-official-sdk).

On real hardware, see [`firmware/esp32c6-light`](firmware/esp32c6-light/README.md).

Fault injection for the simulator: `RGB_SIM_FAULT=unplugged|dead_green|sensor_dead|driver_error`,
`RGB_SIM_SWITCH_OFF_AFTER_S=60` (a wall switch cuts power after 60 s),
`RGB_SIM_AMBIENT_LUX=40`. Device events are logged to stderr.
