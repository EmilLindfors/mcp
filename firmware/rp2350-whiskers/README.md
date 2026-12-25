# RP2350 whiskers

Firmware that runs the [`whiskers`](../../crates/whiskers) on an RP2350 with a VL53L5CX
sensor. The board is connected over USB, and `mcp-gateway` on your computer is the MCP
server.

```
Claude ──MCP (stdio)── mcp-gateway ──USB── RP2350 ──I2C── VL53L5CX
```

Status: it builds, but has **not yet run on hardware**. The tests run the same whiskers,
adapter and [sensor driver](https://github.com/petegibson/vl53-8x8-rs) on a computer, with
a fake VL53L5CX that checks what is sent to it.

## Hardware

| Sensor | Pico 2 | Pimoroni Pico Plus 2 |
|---|---|---|
| 3V3, GND | 3V3, GND | Qwiic connector |
| SDA | GP4 | Qwiic connector |
| SCL | GP5 | Qwiic connector |

Most breakout boards need nothing else. If yours has a pin `LPn` without a pull-up,
connect it to 3V3, or the sensor doesn't answer. Remove the protective film, and don't put
a window in front of the sensor.

Its laser is invisible and in class 1, which is safe for eyes. Don't look at it through a
lens.

The VL53L7CX (60° wide) and VL53L8CX should work too, since the driver knows them. But
directions and reach in the descriptions are those of the VL53L5CX.

## Flash

```sh
rustup target add thumbv8m.main-none-eabihf
cd firmware/rp2350-whiskers
cargo run --release        # with a debug probe and probe-rs. Ctrl-C when it runs
```

Without a probe, hold BOOTSEL while you connect the board, and use `picotool`:

```sh
cargo build --release
picotool load -v -x -t elf target/thumbv8m.main-none-eabihf/release/rp2350-whiskers
```

## Connect to Claude Code

```sh
cargo build --release -p mcp-gateway   # from the repository root
claude mcp add whiskers -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
```

On Windows the port is one like `COM5`, and on macOS `/dev/cu.usbmodem…`. Only one
program can use it at a time. After you have unplugged the board, reconnect the server
with `/mcp`.

## Which way is up

The directions depend on how the sensor sits on its board and how that is turned. Ask
Claude to read the map while you hold a hand in the upper left part of the view, **as the
sensor looks**. If it is somewhere else in the map, change `MOUNT` in `src/board.rs` and
flash again:

| The hand is at the | `turns` | `mirrored` |
|---|---|---|
| top left | 0 | `false` |
| bottom left | 1 | `false` |
| bottom right | 2 | `false` |
| top right | 3 | `false` |

Then move the hand to the upper right. If that comes out at the bottom left, set
`mirrored: true` and `turns` to 1 more, or to 0 if it was 3. It shouldn't be needed: it
would mean that figure 3 in ST's manual UM2884 was read the wrong way here.

## Things to check on first run

- **No answer?** Each time the sensor gets power, it needs 84 KB of firmware, which takes
  about 3 seconds. After that, check the wires. The sensor can be connected while the
  board runs.
- **Distances of a flat wall** should be the same in all directions, and agree with a tape
  measure to 1.5 cm or 5 %.
- **Something near in every direction, although there is nothing?** That is the
  protective film, or a window.
- **Too many `something_moved` events, or none?** The limits are at the top of
  `crates/whiskers/src/lib.rs`. They come from the simulator.
- **How well does it reach** in your room, by day and in the evening? The state says
  `nothing` if a wall is too far away.

## Tests

```sh
cargo test --target x86_64-unknown-linux-gnu   # or your computer's own target
```

## Licence

The built firmware contains ST's firmware for the sensor. It has a BSD licence, so if you
pass on the built file, add the
[notices of the driver](https://github.com/petegibson/vl53-8x8-rs/tree/main/vl53-8x8).
