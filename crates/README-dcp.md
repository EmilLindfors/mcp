# dcp-rs

`no_std`, allocation-free Rust implementation of the
[Device Context Protocol](https://github.com/device-context-protocol/dcp) (DCP) v0.3,
written as groundwork for a minimal MCP device stack.

| Crate | What it is |
|---|---|
| `dcp-wire` | Frame header, kinds, status codes, const-fn CRC-16 intent ids, CBOR map subset (zero-copy reader, fixed-buffer writer), COBS + CRC framing with an incremental in-place `Deframer`, optional wire HMAC (`hmac` feature). |
| `dcp-device` | Sans-IO device runtime. Implement the `Device` trait (static intent table, `call`, `dry_run`) and feed it bytes or frames. |
| `footprint/` | Bare-metal probe used to measure flash/RAM on MCU targets. |

## Status

- Passes the upstream language-neutral conformance suite (`golden_frames.yaml`): encode, decode, UART framing and CRC.
- Interoperates with the Python reference Bridge (`pydcp` 0.3.1) over UART framing: calls, reads, dry-run, device- and bridge-side range errors, unknown intents, events, capability tokens, and wire HMAC in both directions (14/14 checks).
- `cargo clippy --all-features --all-targets` is clean.

## Footprint

DCP layer measured over a bare-metal baseline, `opt-level = "z"`, LTO, the reference lamp device, 256-byte frame budget (the same as the reference firmware's `MAX_FRAME_BYTES`):

| Target | Flash | Flash with wire HMAC | Static RAM |
|---|---|---|---|
| Cortex-M0+ (`thumbv6m-none-eabi`, RP2040 class) | 6.2 KB | 10.2 KB | 0.8 KB (0.9 KB) |
| RV32IMC (`riscv32imc-unknown-none-elf`, ESP32-C3 class) | 6.6 KB | 11.7 KB | 0.8 KB (0.9 KB) |

All buffers are static: no large stack buffers during frame handling (COBS is decoded in place, and replies are written straight into the output frame). The reference C++ firmware reports 27.6 KB of flash / 0.6 KB static RAM on Xtensa with Arduino. That is a different ISA and toolchain, so treat the comparison as indicative only.

Reproduce:

```sh
cd footprint
cargo build --release --target thumbv6m-none-eabi --features dcp   # or: hmac, or no features for the baseline
```

## Design choices that differ from the reference firmware

- `dry_run` takes `&self` and is only invoked for intents declared `dry_run`. Other dry-runs are refused with `denied` before any user code runs. In the C++ firmware the handler receives `kind` and must remember to check it.
- `Value::as_f64` promotes integers, so a Bridge sending `50` instead of `50.0` works. (A float/int mismatch caused a real bug fixed in upstream 0.3.1.)
- `find_collision` checks an intent table for CRC-16 id collisions in a test or `const` assert.
- The reader accepts more CBOR than the spec's subset requires (half/single floats, 64-bit ints, longer strings, `null`); half floats are widened with integer operations only, so no soft-float code gets linked.

## Spec findings

Verified by tests here or by running the reference package:

1. **Wire HMAC is replayable** (SPEC §7 has no counter or nonce). `signed::replayed_frame_is_accepted` and the interop run both re-apply a captured, signed `set_brightness(100)`.
2. **The reference CLI fails open:** `dcp serve` without `--grant` grants every capability in the manifest (`cli._resolve_capabilities`), including `lock.admin` for the door-lock example.
3. **Reference Bridge validation** (`dcp.safety.check_call`, pydcp 0.3.1) accepts `NaN` (and the string `"nan"`), turns the string `"false"` into `True`, and truncates `10.9` to `10` for an `int` in range `[0, 10]`. Out-of-range defaults *are* rejected, but only when a call omits the parameter, not when the manifest loads.
4. **Manifest drift shows up only at call time:** the reference lamp manifest declares `set_color` and `blink`, and a device without them answers `unknown_intent`. Frames carry no manifest digest.
5. Intents and events share one 16-bit CRC namespace, with no collision check upstream.
6. The spec has devices trust the Bridge, so anything that can write to the bus bypasses every check.
7. A timeout is reported as `busy`, although the action may have happened. There is no idempotency key.
8. The MCP mapping has no tool annotations, doesn't map `returns` to `outputSchema` and doesn't expose events.
