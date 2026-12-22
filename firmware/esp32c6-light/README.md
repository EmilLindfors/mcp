# ESP32-C6 RGB light

Firmware that runs the `rgb-light` device on an ESP32-C6 and speaks the
`mcp-serial` binary binding over the chip's built-in USB port. `mcp-gateway`
on your computer turns it into an MCP server for Claude Code or any other
MCP client.

```
Claude ──MCP (stdio)── mcp-gateway ──USB: DCP frames── ESP32-C6 ── WS2812 LED
                                                              └──── BH1750 (I2C)
```

Status: compiles against esp-hal 1.2.3, but **not yet run on hardware**.
The protocol, policy and verification logic are tested on the host with the
same crates and a simulated LED and sensor.

## Hardware

| Part | Connection |
|---|---|
| Onboard RGB LED (WS2812-type) | GPIO8 on ESP32-C6-DevKitC-1 and DevKitM-1. Check your board |
| BH1750 light sensor (optional) | VCC → 3V3, GND → GND, SDA → GPIO6, SCL → GPIO7, ADDR → GND or unconnected |

Point the sensor at the LED and shield it from room light if you can (a
short paper tube works). Without the sensor everything works, but results
stay `unverified` and external changes aren't detected.

Use the USB port that's connected to the chip's **native USB**. On the
DevKitC-1 that's the one labelled `USB`, not `UART`. Pins are set in
`src/main.rs`.

## Flash

```sh
rustup target add riscv32imac-unknown-none-elf
cargo install espflash --locked        # espflash 4.x
cd firmware/esp32c6-light
cargo run --release                    # builds and flashes
```

On boot the LED flashes white briefly while it calibrates the sensor
(ambient, then full white).

## Connect to Claude Code

```sh
cargo build --release -p mcp-gateway   # from the repository root
claude mcp add esp32-light -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
```

On macOS the port is `/dev/cu.usbmodem…` (`ls /dev/cu.usbmodem*`). Close
any serial monitor first; only one program can hold the port.

The gateway asks the device for its tool-table digest on start and refuses
to run if the firmware was built from a different tool description.

## Things to check on first run

- **Colours swapped?** Change `color_order::Rgb` to `color_order::Grb` in
  `src/main.rs`.
- **Board resets when the gateway starts?** Some hosts toggle DTR/RTS on
  open, which resets the C6 through its USB-Serial-JTAG. The gateway opens
  the port with DTR off; if it still happens, start the gateway, wait a
  second, and retry.
- **Light goes off for an instant after each command?** That's intended. The
  sensor measures how much darker it gets, to check that the LED really shines.
- **Light goes off for an instant when the room gets darker?** That's
  intended too. The sensor reading dropped as if someone had cut the power, so the
  device turns the LED off for about 200 ms to see whether it was still lit.
  It can happen repeatedly at dusk with a dim setting in a bright room. If
  another lamp is switched on in that instant, the device can wrongly conclude
  that the power was cut, and stays off. Shielding the sensor avoids both.
- **Always `mismatch` with the sensor fitted?** The LED adds more or less light
  than during calibration, often because the sensor or the LED has moved. Reset
  the board to recalibrate.

## Link memory budget

The light uses `DeviceLink<1024, 256>`. Each row counts bytes reserved for
arrays, excluding bookkeeping, the device itself, HAL buffers and stack
temporaries.

| Buffer | Previously | Now |
|---|---:|---:|
| Incoming COBS packet including CRC | 1024 | 256 |
| Outgoing frame before COBS | 1024 | 1024 |
| Separate JSON scratch | 1024 | 0 |
| Caller output, also used to stage JSON | 1033 | 1033 |
| **Total** | **4105** | **2313** |

The serial tests check the longest encoded light request against the receive
budget. Recheck that bound when adding parameters. The device drops oversized
packets until the next delimiter. A missing reply after a write still means
the effect is unknown.
