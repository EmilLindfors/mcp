# ESP32-C6 RGB light

Firmware that runs the `rgb-light` device on an ESP32-C6. There are two
programs:

- **`wifi`** joins your network and is an MCP server by itself.
- **`esp32c6-light`** uses the USB port, and `mcp-gateway` on your computer is
  the MCP server.

```
Claude ──MCP (HTTP over WiFi)──────────────────────── ESP32-C6 ── WS2812 LED
Claude ──MCP (stdio)── mcp-gateway ──USB: DCP frames──────┘ └──── BH1750 (I2C)
```

Status: builds against esp-hal 1.2.3, but **not yet run on hardware**. The
protocol, policy and verification logic are tested on the host with the same
crates and a simulated LED and sensor. So is the HTTP server, on two simulated
network stacks. The WiFi connection itself is untested.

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
`src/lib.rs`.

## Flash

```sh
rustup target add riscv32imac-unknown-none-elf
cargo install espflash --locked        # espflash 4.x
cd firmware/esp32c6-light
```

For WiFi, choose a token of at least 16 characters. Clients need it for every
request. The chip supports 2.4 GHz networks only.

```sh
openssl rand -hex 16                   # prints a token you can use
WIFI_SSID=... WIFI_PASSWORD=... MCP_TOKEN=... \
  cargo run --release --features wifi --bin wifi
```

For USB:

```sh
cargo run --release
```

On boot the LED flashes white briefly while it calibrates the sensor
(ambient, then full white).

## Connect to Claude Code

Over WiFi, `espflash monitor` shows the address when the chip has joined the
network. Your router may also list it as `rgb-light`.

```sh
claude mcp add --transport http esp32-light http://<address>/mcp \
  --header "Authorization: Bearer <token>"
```

**Use this at home only, and never open a port to it from the internet.**
Requests aren't encrypted beyond what the WiFi network does, so anyone who can
listen on the network can read the token. The network's password and the token
are also stored readably in the chip's flash memory.

Over USB:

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
  `src/lib.rs`.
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

## Memory over WiFi

The `wifi` program takes 0.7 MB of flash, of which the USB program's 80 KB is
the light and the chip's basics. Of 512 KB RAM, it reserves about 220 KB: 100 KB
of heap for the WiFi driver, 23 KB for three connections, and the rest for the
driver's code and the network stack. MCP itself uses no heap.

## Link memory budget over USB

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
