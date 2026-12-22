# Set up I2C sensors over MCP

Tools that let Claude, or another MCP client, help you connect a sensor to a
microcontroller. It can find the sensor, see whether it reacts and calibrate it,
without new firmware for each attempt.

Status: tested with simulated circuits, **not yet with real ones**.

| Tool | What it does |
|---|---|
| `i2c_scan` | Lists the addresses that answer. If none do, it says what to check |
| `i2c_read` | Reads up to 32 bytes |
| `i2c_read_register` | Reads up to 32 bytes from a register. A person must approve, because choosing the register sends a byte, and some chips take that as a command |
| `i2c_write` | Writes one byte to a register. A person must approve |
| `ezo_ask` | Asks an Atlas circuit for a reading, its version, supply voltage, calibration or slope |
| `ezo_watch` | Takes up to 60 readings, to see whether they are steady |
| `ezo_calibrate` | Sets or clears a calibration point. A person must approve |
| `read_state` | Returns the answer to the latest `ezo_*` call |

On the ESP32, a transfer may take at most 20 ms. Some sensors can hold the clock
line for longer while they measure, and then look like a `bus_error`. Use their
commands that don't hold it.

## Atlas Scientific circuits

The `ezo_*` tools know the pH, conductivity (EC), dissolved oxygen (DO) and
temperature (RTD) EZO circuits at their default addresses.

- **They come in UART mode.** Switch each one to I2C mode first, as Atlas'
  datasheet describes. The LED is then blue instead of green.
- **Power them from 3.3 V**, so that the data lines don't go above that.
- **Several probes in the same water can disturb each other.** Compare a reading with
  only one probe in the water. If they differ, use Atlas' isolated carrier boards.
- **Let readings settle before you calibrate.** Use `ezo_watch` until
  `trend_per_min` is close to zero. For pH, start with `mid`, which erases the
  other points.
- **Conductivity:** the circuit must know the K of your probe. `ezo_ask` can show it
  as `probe_constant`, but the tools can't change it yet.
- **Dissolved oxygen:** calibrate with temperature, salinity and pressure at their
  defaults, and in zero-oxygen solution before air.
- **After a failed calibration**, check with `ezo_ask` what the circuit has kept.

The tools don't offer `Sleep`, a factory reset, or a change of address or mode. A
pH circuit with firmware 2.15 didn't wake from `Sleep` until its power was cut.

The commands come from [Atlas' own library](https://github.com/Atlas-Scientific/Ezo_I2c_lib)
and the documentation and logs of
[ezo-driver](https://github.com/feastorg/ezo-driver).

## Try it without hardware

```sh
cargo build -p i2c-bench --features sim --example bench_stdio
echo "ph 7.00" > /tmp/probes
claude mcp add bench --env BENCH_SIM_PROBES=/tmp/probes -- \
  "$PWD/target/debug/examples/bench_stdio"
```

To move the pH probe to another solution, write for example `ph 4.00` to
`/tmp/probes`. `BENCH_SIM_FAULT=uart_mode`, `bus_stuck`, `worn_probe` or `loose_wire` breaks
something.
