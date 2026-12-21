# mcp (rework)

A minimal Rust MCP stack for devices: `no_std`, no heap, sans-IO. It's meant
for microcontrollers (ESP32, RP2040) and small hosts (a Raspberry Pi gateway).

The original tokio-based `mcp_rs` crate is kept unchanged in [`legacy/`](legacy/).

## Crates

| Crate | Purpose |
|---|---|
| [`mcp-device`](crates/mcp-device) | Physical-world semantics for MCP tools: static tool descriptors, strict validation, a device-side guard (leases, idempotency, rate limits, confirmation), outcome/provenance types, and MCP 2026-07-28 `tools/list` JSON generation |
| [`heatpump`](crates/heatpump) | First test device: a Panasonic heat pump over IR, with real frames via [`panasonic-ac`](https://github.com/EmilLindfors/panasonic-ac) behind the `panasonic` feature |
| [`dcp-wire`](crates/dcp-wire) | Device Context Protocol v0.3 wire format; passes the upstream conformance suite |
| [`dcp-device`](crates/dcp-device) | Sans-IO DCP device runtime; interoperates with the Python reference Bridge |

See [`crates/README-dcp.md`](crates/README-dcp.md) for DCP measurements and
findings, and [`docs/proposals/0001-device-extension.md`](docs/proposals/0001-device-extension.md)
for the device extension proposal.

## Try it

```sh
cargo test --workspace --all-features
cargo run -p heatpump --example tools_list
cargo run -p heatpump --features panasonic --example ir_frames
```

## Known issue: panasonic-ac frames

Compared with IRremoteESP8266's `ir_Panasonic.h`, `panasonic-ac` 0.2.1:

- writes the temperature byte unshifted (21 °C → `0x15`), where the
  reference uses bit offset 1 with a 5-bit width (→ `0x2a`);
- uses fan codes Auto=0, Min..Max=1..5, where the reference uses Min..Max=0..4
  and Auto=7 (both add 3), so "auto" would be sent as "min";
- leaves timer bytes 19–20 as `0x00 0x00` in its known-good state, where the
  reference has `0x0E 0xE0`.

Confirm against a capture from the real remote before driving the unit.
The heat pump device's policy logic doesn't depend on these bytes.
