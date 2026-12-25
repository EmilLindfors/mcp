# RP2350 camera

Firmware that runs the [`camera`](../../crates/camera) on an RP2350 with an
[Arducam Mega](https://docs.arducam.com/Arduino-SPI-camera/MEGA-SPI/MEGA-SPI-Camera/).
The board is connected over USB, and `mcp-gateway` on your computer is the MCP server.

```
Claude ──MCP (stdio)── mcp-gateway ──USB── RP2350 ──SPI── Arducam Mega
```

Status: it builds, but has **not yet run on hardware**. The tests run the same camera
code and driver on a computer, with a fake Mega that checks what is sent to it. The real
gateway and Claude Code have received pictures from a simulated board.

## Hardware

The Mega makes JPEG files itself and keeps them until the board has read them. That is
why a board without much memory or a camera connector is enough.

| Arducam Mega | Pico 2, Pimoroni Pico Plus 2 |
|---|---|
| VCC, GND | 3V3, GND |
| SCK | GP18 |
| MOSI | GP19 |
| MISO | GP16 |
| CS | GP17 |

| | 3 MP (B0400) | 5 MP (B0401) |
|---|---|---|
| Sharp from | 60 cm | 8 cm |
| Focus | Fixed | Automatic |

**Take the 5 MP one to look at things on a desk.** The other is for a room. Both see 69°
from corner to corner.

The LED on the board is on while it takes a picture. On a Pico 2 W, the LED is connected
in another way and stays dark.

## Flash

```sh
rustup target add thumbv8m.main-none-eabihf
cd firmware/rp2350-camera
cargo run --release        # with a debug probe and probe-rs. Ctrl-C when it runs
```

Without a probe, hold BOOTSEL while you connect the board, and use `picotool`:

```sh
cargo build --release
picotool load -v -x -t elf target/thumbv8m.main-none-eabihf/release/rp2350-camera
```

## Connect to Claude Code

```sh
cargo build --release -p mcp-gateway   # from the repository root
claude mcp add camera -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
```

Add `--remember "$HOME/last-picture.jpg"` to let Claude [see what has
changed](../../crates/camera/README.md#what-has-changed).

On Windows the port is one like `COM5`, and on macOS `/dev/cu.usbmodem…`. Only one
program can use it at a time. After you have unplugged the board, reconnect the server
with `/mcp`.

## Things to check on first run

- **`no_answer`?** Check the wires, MISO and MOSI first. The camera can be connected while
  the board runs.
- **Is the first picture too dark or too bright?** After the start and after a new size,
  the camera gets half a second for its exposure. That is a guess: `SETTLE_MS` in
  `src/mega.rs`.
- **Does `large` fail?** There is room for 440 KB. How large the files are depends on the
  room, and Arducam gives no numbers.
- **Is everything green?** The author of
  [another driver](https://docs.rs/arducam-mega) saw that on the 5 MP camera with its
  automatic white balance. This firmware leaves the camera's default.
- **Is the 5 MP camera sharp?** Its focus is also left at the default.
- **How long does a picture take?** Reading 100 KB from the camera takes at least 0.1
  seconds, plus the time over USB.

## Tests

```sh
cargo test --target x86_64-unknown-linux-gnu   # or your computer's own target
```
