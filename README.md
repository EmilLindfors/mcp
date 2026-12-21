# mcp (rework)

A minimal Rust MCP stack for devices: `no_std`, no heap, sans-IO. It's meant
for microcontrollers (ESP32, RP2040) and small hosts (a Raspberry Pi gateway).

The original tokio-based `mcp_rs` crate is kept unchanged in [`legacy/`](legacy/).

## Crates

| Crate | Purpose |
|---|---|
| [`mcp-device`](crates/mcp-device) | Physical-world semantics for MCP tools: static tool descriptors, strict validation, a device-side guard (leases, idempotency, rate limits, confirmation), outcome/provenance types, and MCP 2026-07-28 `tools/list` JSON generation |
| [`rgb-light`](crates/rgb-light) | Test device: a dimmable RGB light with a light sensor for read-back. Verification (`pending` → `verified`/`mismatch`), external-change detection, a hazardous `strobe` tool, dry-run, leases, fades. Includes a room simulator (`sim` feature) |
| [`mcp-host`](crates/mcp-host) | Serves any `Device` over MCP stdio. Dual-era: 2026-07-28 (stateless, `server/discover`, confirmation via `input_required` with an HMAC-bound `requestState`) and 2025-11-25 (`initialize`) |
| [`mcp-serial`](crates/mcp-serial) | Binary binding of MCP tool calls over DCP v0.3 framing (COBS + CRC + CBOR), for devices on serial links: no JSON on the device, tool-table digest for drift detection |
| [`mcp-gateway`](crates/mcp-gateway) | Serves a serial-attached device as an MCP server on stdio; a silent device yields outcome `unknown` for actions |
| [`firmware/esp32c6-light`](firmware/esp32c6-light) | ESP32-C6 firmware: onboard WS2812 + optional BH1750 over USB-Serial-JTAG (compiles; not yet run on hardware) |
| [`heatpump`](crates/heatpump) | Earlier example device (IR heat pump); exercises outcome `unknown`, leases and compressor protection with a mock IR sink |
| [`dcp-wire`](crates/dcp-wire) | Device Context Protocol v0.3 wire format; passes the upstream conformance suite |
| [`dcp-device`](crates/dcp-device) | Sans-IO DCP device runtime; interoperates with the Python reference Bridge |

See [`crates/README-dcp.md`](crates/README-dcp.md) for DCP measurements and
findings, and [`docs/proposals/0001-device-extension.md`](docs/proposals/0001-device-extension.md)
for the device extension proposal.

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

On real hardware, see [`firmware/esp32c6-light`](firmware/esp32c6-light/README.md).

Fault injection for the simulator: `RGB_SIM_FAULT=unplugged|dead_green|sensor_dead|driver_error`,
`RGB_SIM_SWITCH_OFF_AFTER_S=60` (a wall switch cuts power after 60 s),
`RGB_SIM_AMBIENT_LUX=40`. Device events are logged to stderr.
