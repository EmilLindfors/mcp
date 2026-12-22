# pH meter

A pH meter as an MCP device, with circuits from Atlas Scientific: an EZO-pH, and
optionally an EZO-RTD that corrects the pH for the temperature. Without one, the
circuit assumes 25 °C.

A pH value is only as good as the calibration of the probe. So the state also says
how far to trust it:

```json
{
  "ph": 6.82, "steady": true,
  "temperature": 21.4, "temperature_compensated": true,
  "source": "measured", "age_s": 1, "verification": "unverified",
  "calibration": {
    "ph": {
      "status": "calibrated", "at": "2026-12-22", "due": "2027-01-21",
      "points": [4, 7, 10], "slope_percent": [99.8, 97.5], "offset_mv": -28.56
    }
  }
}
```

The [device extension](../../extension/device.md#calibration) describes
`calibration`. `slope_percent` and `offset_mv` are the meter's own.

Status: tested with simulated circuits, **not yet with real ones**.

## Calibrate

`calibrate` needs a person's approval. Use fresh solutions, and rinse the probe
before each one:

1. **mid**, usually pH 7. It erases the other points.
2. **low**, usually pH 4.
3. **high**, usually pH 10.

Wait until `steady` is true each time. The meter refuses if the reading is still
moving, or more than 1.5 from the pH you give, which usually means another
solution. The pH of a solution depends on its temperature, as its label shows.

## What the meter knows, and what it doesn't

- **The circuit doesn't know when it was calibrated**, or with which solutions. The
  meter remembers that, and `at` is the date of the oldest point.
- **It never guesses.** The meter leaves out the date if it didn't know the time
  during the calibration. It leaves out the date and the points if:
  - the power failed before they were saved,
  - the circuit stopped answering before the calibration was confirmed,
  - the result of a calibration was unclear,
  - the circuit doesn't report its slope and offset, or
  - the circuit reports another slope than it did then, so it's another circuit or
    someone else has calibrated it. A new calibration with exactly the same slope
    and offset isn't noticed.
- **It can't notice a new probe**, since only the circuit answers. Calibrate again
  after changing the probe.
- **A swapped circuit is noticed within about a minute**, and always before a
  calibration.
- **`at` is a UTC date**, so it can be the day before for a calibration at night. It's
  also left out while the clock says it's in the future.
- **`due` appears only if you set how often to calibrate.** It depends on the use.
  `calibrated` without `due` means that the meter can't tell whether it's too old.
- **`slope_percent`** compares the probe with an ideal one, for acids and bases. It
  falls as the probe ages.
- **A reading older than 10 seconds isn't reported.** Calls then fail instead.
- **`verification` is always `unverified`**, since nothing else measures the pH.

## Try it without hardware

```sh
cargo build -p ph-meter --example ph_stdio
echo "ph 7.00" > /tmp/probes
claude mcp add ph --env PH_SIM_PROBES=/tmp/probes -- \
  "$PWD/target/debug/examples/ph_stdio"
```

To move the probe to another solution, write for example `ph 4.00` to
`/tmp/probes`. The [ESP32-C6 firmware](../../firmware/esp32c6-light#ph-meter) runs the
same meter over WiFi.
