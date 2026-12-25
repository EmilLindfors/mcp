# Spectral eye

An eye for agents, as an MCP device: a spectral sensor (AS7343) with its own white
lamp next to it. It sees one spot, not a picture. A reading is a few numbers, so any
model can use it.

- **`read_state`** tells how bright the room is, whether the light resembles daylight,
  a light bulb or an LED, and whether it flickers like a lamp on mains power.
- **`look`** flashes the lamp and compares. Whatever the lamp adds comes back from
  something in front of the eye. That gives its colour, whatever the light in the room.
- **`calibrate`** teaches the eye what "nothing" and white look like. A person must
  approve it.
- **`light_changed`** is an event. It can [wake an agent](#wake-an-agent) when the light
  in the room changes.

```json
{
  "lux": 97, "light": "incandescent", "flicker_hz": 100,
  "source": "measured", "age_s": 0, "verification": "unverified",
  "look": {
    "status": "done", "seen": "object", "color": "#cc4f45",
    "reflectance": {"425": 9, "475": 6, "515": 5, "550": 7, "600": 37, "640": 71, "690": 79},
    "self_check": "passed", "age_s": 2
  },
  "calibration": {"look": {"status": "calibrated", "points": [0, 100]}}
}
```

Status: tested with a simulated sensor, **not yet with a real one**. There is
[firmware for the RP2350](../../firmware/rp2350-eye). Another board or sensor needs an
implementation of the `Sensor` trait.

## Knowing when it can't see

A dark room, a covered eye and a broken sensor all give the same reading: no light.
The flash tells them apart, since the housing always sends back a little of it:

| | `self_check` | `seen` |
|---|---|---|
| Dark room, nothing in front | `passed` | `nothing` |
| Something right in front, or covered | `passed` | `object`, and a hint that the room may not be dark |
| Lamp or sensor broken | `failed`, or `inconclusive` in a bright room | `unknown` |
| Room so bright that the lamp hardly shows | `passed` or `inconclusive` | `unknown` or `object`, with a hint to shade the eye |

If the housing sends nothing back, a dark room and a broken eye give the same result:
`inconclusive`.

`nothing` means that white paper would have been seen, and anything a tenth as bright.
Something black or far away can still be missed.

## Calibrate

1. **empty**, with nothing within half a metre in front of the eye. It erases white.
2. **white**, with white paper where objects will be.

The eye refuses white if too little light comes back. **It can't notice** if something
was in front of it during the first step, or if the paper wasn't white. It forgets the
calibration when it restarts.

## How far to trust it

- **Hue is reliable, brightness depends on the distance.** Something closer than the
  paper was looks brighter, and something farther away darker.
- **Strong colours look a bit weaker** than they are. With measured spectra of the 24
  colours on a ColorChecker, four white LEDs as the lamp and rooms up to 500 lux, the
  mean error was 3.0 and 95 % were within 6.5 (ΔE2000, where less than about 2 is
  hard to see). That was calculated with the datasheet's typical channels and noise. Gloss,
  angle and a real housing will add to it.
- **`lux` is good to about a quarter**, since chips differ that much.
- **`light` is a guess from the infrared.** Some coated windows keep that out, and then
  daylight looks like an LED.

The lamp flashes at most every 0.4 seconds, which is below the usual safety limit of
three flashes a second. Only `look` and `calibrate` use it.

## Wake an agent

```json
{"lux": 0.0, "light": "dark", "previous_lux": 200, "previous_light": "daylight"}
```

`light_changed` fires when the light gets three times brighter or darker, or comes from
another kind of source, and stays like that for about two seconds.

- **A lamp that goes on or off counts.** So does dusk, about once each time the light has
  fallen to a third. Clouds usually don't, nor does someone who walks past.
- **At most one event every 10 seconds**, because each may cost a turn of the agent. If
  the light changes back sooner, there is none.
- **It only notices light.** The lamp stays off until someone asks for a `look`. So an
  object in front is noticed only if it shades the eye, and `look` then tells what it is.

This is the MCP extension for [events](https://github.com/modelcontextprotocol/ext-events),
which is in beta. In Claude Code it needs version 2.1.345 or later, a Pro, Max or Ultra
plan and a session in a terminal on your own computer:

```sh
CLAUDE_CODE_EXPERIMENTAL_MCP_EVENTS=1 claude
```

Then say what you want, for example: *Subscribe to light_changed of the eye. When it gets
dark, look at what is in front.* See [the
requirements](https://code.claude.com/docs/en/mcp#mcp-events) if Claude finds no events.
**This hasn't been tried with Claude Code yet**, only with a test client.

Claude acts on an event with the permissions that the session has. An event from the eye
has only numbers and fixed words in it.

**Without anyone there,** [`mcp-wake`](../mcp-wake/README.md) can start an agent for each
event.

## Try it without hardware

```sh
cargo build -p spectral-eye --features sim --example eye_stdio
printf 'light daylight\nlux 200\nobject none\n' > /tmp/room
claude mcp add eye --env EYE_SIM_ROOM=/tmp/room -- \
  "$PWD/target/debug/examples/eye_stdio"
```

Ask Claude to calibrate the eye. When it needs white paper, write `object white` to
`/tmp/room`. Then try `object red`, `covered yes`, `lux 0` or `fault lamp`, and ask what
it sees. `lux 0` is also a change that wakes a subscriber, after about three seconds.
