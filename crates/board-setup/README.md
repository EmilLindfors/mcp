# Set up a board

Gives a board its WiFi network over USB. The board makes its own TLS key and token,
so the firmware file contains no secrets, and new firmware keeps the settings.

Status: tested against a simulated board, **not yet with a real one**.

```sh
cargo run -p board-setup --features cli -- \
  /dev/ttyACM0 "$HOME/ph-meter" 192.168.1.50 ph-meter
```

| Argument | Meaning |
|---|---|
| `/dev/ttyACM0` | The board's USB port. On macOS `/dev/cu.usbmodem…`, on Windows `COM3` or similar |
| `$HOME/ph-meter` | A new directory for the certificate and the token |
| `192.168.1.50 ph-meter` | Every address and name that clients will use, up to four |

It asks for the network's name and password. The network must use WPA2 or newer with
a password. Then it shows how to connect Claude Code.

Run it again with a new directory to change anything. The board then makes a new
key and token, so clients need the new ones.

`NODE_EXTRA_CA_CERTS` takes one file. If you have several boards, put their
certificates in the same one:

```sh
cat "$HOME/rgb-light/cert.pem" "$HOME/ph-meter/cert.pem" > "$HOME/boards.pem"
NODE_EXTRA_CA_CERTS="$HOME/boards.pem" claude
```

## Who can read what

| | On the board | On your computer |
|---|---|---|
| WiFi password | Yes | No, it's only passed on |
| Token | Yes | In `token`, which only you can read on Linux and macOS. Claude Code also stores it in its settings |
| Private key | Yes, it never leaves the board | No |
| Certificate | Yes | In `cert.pem`. It isn't secret |

**Whoever holds the board can still read its flash memory**, unless the chip encrypts
it. This program doesn't turn that on, since it can't be undone. Before you give a
board away, erase it with `espflash erase-flash`. If you lose it, change the WiFi
password.

Any program on the computer that the board is plugged into can also set it up again.
It could just as well flash other firmware.

## In the firmware

The library is `no_std`. `Request::parse` reads the computer's line, `make` (with the
feature `make`) creates the key, certificate and token with Mbed TLS, and `Settings`
is what to store. [The ESP32-C6 firmware](../../firmware/esp32c6-light/src/setup.rs)
shows how they fit together.

`make` needs clang, cmake and ninja on a computer. The tests also need `openssl`.
