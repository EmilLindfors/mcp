# RP2350 spectral eye

Firmware that runs the [`spectral-eye`](../../crates/spectral-eye) on an RP2350 with an
AS7343 sensor. The board is connected over USB, and `mcp-gateway` on your computer is
the MCP server.

```
Claude ──MCP (stdio)── mcp-gateway ──USB── RP2350 ──I2C── AS7343 with a white LED
```

Status: it builds, but has **not yet run on hardware**. The tests run the same eye,
adapter and [sensor driver](https://github.com/EmilLindfors/as7343-rs) on a computer,
with a fake AS7343 whose registers follow the datasheet.

## Hardware

| Sensor | Pico 2 | Pimoroni Pico Plus 2 |
|---|---|---|
| 3V3, GND | 3V3, GND | Qwiic connector |
| SDA | GP4 | Qwiic connector |
| SCL | GP5 | Qwiic connector |

The white LED has to be next to the sensor and connected to its `LDR` pin, as it
usually is on breakout boards. The firmware lights it with 12 mA, but only while it looks. Change
`LAMP` in `src/lib.rs` if that is too bright or too dark.

Keep the sensor and the LED still, with the space where you hold things about 2–5 cm
in front of them. Calibrate again after you have moved anything.

## Flash

```sh
rustup target add thumbv8m.main-none-eabihf
cd firmware/rp2350-eye
cargo run --release        # with a debug probe and probe-rs. Ctrl-C when it runs
```

Without a probe, hold BOOTSEL while you connect the board, and use `picotool`:

```sh
cargo build --release
picotool load -v -x -t elf target/thumbv8m.main-none-eabihf/release/rp2350-eye
```

## Connect to Claude Code

```sh
cargo build --release -p mcp-gateway   # from the repository root
claude mcp add eye -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
```

On Windows the port is one like `COM5`, and on macOS `/dev/cu.usbmodem…`. Only one
program can use it at a time. After you have unplugged the board, reconnect the server
with `/mcp`.

Then ask Claude to calibrate the eye. See [how](../../crates/spectral-eye/README.md#calibrate),
and what the eye can't notice. It can also [wake
Claude](../../crates/spectral-eye/README.md#wake-an-agent) when the light changes.

If the gateway says that it doesn't know the tools and events, the firmware is from another
version. Build and flash it again.

## Things to check on first run

- **`no_answer`?** Check the wires. The sensor can be connected while the board runs.
- **The LED doesn't flash at `look`?** Some boards have a jumper for it.
  The eye says `self_check: failed` in a dark room, and `inconclusive` in a bright one.
- **`too_bright` with white paper?** Hold it farther away, or lower `LAMP`.
- **No `flicker_hz`?** The datasheet doesn't say how long the sensor needs to find
  flicker. So the detector runs between the measurements, up to a second. The value is
  missing right after a `look`, and when it's dark.
- **Too many `light_changed` events, or none?** The limits are at the top of
  `crates/spectral-eye/src/lib.rs`. They come from the simulator.
- **`lux` is off?** Chips differ by up to a quarter, and a window in front of the sensor
  takes some light away.

## Tests

```sh
cargo test --target x86_64-unknown-linux-gnu   # or your computer's own target
```
