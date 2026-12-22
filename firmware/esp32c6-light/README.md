# ESP32-C6 RGB light

Firmware that runs the `rgb-light` device on an ESP32-C6. There are two
programs:

- **`wifi`** joins your network and is an MCP server by itself.
- **`esp32c6-light`** uses the USB port, and `mcp-gateway` on your computer is
  the MCP server.

```
Claude ──MCP (HTTPS over WiFi)─────────────────────── ESP32-C6 ── WS2812 LED
Claude ──MCP (stdio)── mcp-gateway ──USB: DCP frames──────┘ └──── BH1750 (I2C)
```

Status: builds against esp-hal 1.2.3, but **not yet run on hardware**. The
protocol, policy and verification logic are tested on the host with the same
crates and a simulated LED and sensor. So is the HTTPS server, on two simulated
network stacks. The WiFi connection itself is untested, and so is TLS with the
chip's accelerators.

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

For WiFi you also need a token and a certificate. The chip supports 2.4 GHz
networks only.

1. Reserve an IP address for the board in your router, or find out which name the
   router gives it. The board asks for the name `rgb-light`.
2. Make a certificate for that address, that name, or both. It's valid only for
   what you list. You need `openssl`.

   ```sh
   ./make-cert.sh "$HOME/rgb-light" 192.168.1.50 rgb-light
   ```

3. Choose a token of at least 16 characters. Clients need it for every request.
   Then build and flash:

   ```sh
   openssl rand -hex 16                # prints a token you can use
   WIFI_SSID=... WIFI_PASSWORD=... MCP_TOKEN=... TLS_DIR="$HOME/rgb-light" \
     cargo run --release --features wifi --bin wifi
   ```

If you don't know the board's address yet, flash it with any certificate first.
`espflash monitor` shows the address. Then make a new certificate in another
directory and flash again.

For USB:

```sh
cargo run --release
```

On boot the LED flashes white briefly while it calibrates the sensor
(ambient, then full white).

## Connect to Claude Code

Over WiFi, `espflash monitor` shows the address when the chip has joined the
network. Use an address or name that the certificate is valid for:

```sh
claude mcp add --transport http esp32-light https://192.168.1.50/mcp \
  --header "Authorization: Bearer <token>"
NODE_EXTRA_CA_CERTS="$HOME/rgb-light/cert.pem" claude
```

Claude Code has to be started with `NODE_EXTRA_CA_CERTS` every time, so you may
want to set it in your shell's startup file. Other clients have their own way to
trust a certificate, such as `curl --cacert`.

TLS hides the token and the requests from others on the network, and the
certificate shows that it's your board. But:

- **The WiFi password, the token and the certificate's key are stored readably** in
  the chip's flash memory and in the firmware file. Whoever gets hold of
  either can read them.
- **Don't open a port to it from the internet.** Anyone who can reach the board can
  keep others out by connecting again and again.

Over USB:

```sh
cargo build --release -p mcp-gateway   # from the repository root
claude mcp add esp32-light -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
```

On macOS the port is `/dev/cu.usbmodem…` (`ls /dev/cu.usbmodem*`). Close
any serial monitor first; only one program can hold the port.

The gateway asks the device for its tool-table digest on start and refuses
to run if the firmware was built from a different tool description.

## Set up a sensor

To connect a new I2C sensor, flash the tools for that instead of the light. The
steps are the same as for WiFi, but with `--features bench`:

```sh
WIFI_SSID=... WIFI_PASSWORD=... MCP_TOKEN=... TLS_DIR="$HOME/rgb-light" \
  cargo run --release --features bench --bin wifi
```

Then ask Claude to find the sensor. [`i2c-bench`](../../crates/i2c-bench) describes the
tools. Connect the sensor to 3V3, GND, SDA (GPIO6) and SCL (GPIO7), with pull-up
resistors to 3.3 V if its board has none. **Don't power it from 5 V if that also
pulls SDA and SCL up to 5 V**: the chip's pins only tolerate 3.3 V.

Flash the normal program again afterwards. With these tools, a client can write to
every chip on the bus.

## pH meter

With `--features ph`, the board is a [pH meter](../../crates/ph-meter) instead of the
light. The steps are the same as for WiFi, but the board asks for the name
`ph-meter`, so use that in the certificate:

```sh
WIFI_SSID=... WIFI_PASSWORD=... MCP_TOKEN=... TLS_DIR="$HOME/ph-meter" \
  CALIBRATE_EVERY_DAYS=30 cargo run --release --features ph --bin wifi
```

- Connect the Atlas circuits as above, in I2C mode and powered from 3.3 V.
- `CALIBRATE_EVERY_DAYS` is optional. Without it, a calibration never becomes
  overdue.
- **The date comes from the network.** The board asks `pool.ntp.org` once a day. Set
  `NTP_SERVER` to use another server, such as your router. If the board can't reach
  it, calibrating still works, but without a date. The answer isn't protected, so
  someone on your network could give the board a wrong date.
- **The date is stored in the last 4 KB of the `nvs` partition.** The first
  calibration erases what another program may have stored there.

## Things to check on first run

- **No WiFi?** The program sends at 15 dBm. Some routers may need more, and some
  boards fail to log in with more than about 16 dBm. Change `set_max_tx_power` in
  `src/bin/wifi.rs`.
- **The client doesn't trust the certificate?** Check that the address in its URL is
  one that you gave to `make-cert.sh`.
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

The `wifi` program takes 1.1 MB of flash. Of 512 KB RAM, it reserves about
400 KB, and the rest is for the stack:

| Use | RAM |
|---|---:|
| Heap for TLS, 56 KB for each of three connections | 168 KB |
| Heap for the WiFi driver | 100 KB |
| Buffers for three connections | 28 KB |
| Code that runs from RAM, the driver's data and the network stack | about 100 KB |

MCP itself uses no heap.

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
