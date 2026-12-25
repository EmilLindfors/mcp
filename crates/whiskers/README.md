# Whiskers

Whiskers for agents, as an MCP device: a depth sensor (VL53L5CX) that feels how far
things are in 8×8 directions, without touching them. It feels shapes, not what or who
they are.

- **`read_state`** tells what is nearest, where, and how much of the view it fills.
- **`read_map`** gives the distance in all 64 directions.
- **`something_moved`** is an event. It can [wake an agent](#wake-an-agent) when something
  comes, goes or moves.

There is nothing to calibrate, and nothing that a person has to approve. This is
`read_map` with something 15 cm wide, 35 cm away and a bit to the left, in front of a
wall:

```json
{
  "feels": "something", "nearest_cm": 35, "where": "left", "zones": 16,
  "map_cm": [
    "120 119 121 120 121 120 119 119",
    "120 121 120 120 120 119 119 122",
    "35 35 35 35 121 119 119 121",
    "35 35 35 35 120 121 120 121",
    "35 35 35 35 120 120 119 120",
    "35 35 35 35 121 119 120 120",
    "120 121 120 120 120 119 120 122",
    "119 120 119 121 120 120 121 121"
  ],
  "still_s": 1, "source": "measured", "age_s": 0, "verification": "unverified"
}
```

Left and right are as the whiskers look, not as someone who looks at them. `.` in the
map is nothing, and `?` is unsure.

Status: tested with a simulated sensor, **not yet with a real one**. There is
[firmware for the RP2350](../../firmware/rp2350-whiskers). Another board or sensor needs
an implementation of the `Sensor` trait.

## Knowing what it can't feel

| | `feels` | |
|---|---|---|
| Light came back | `something` | |
| Too little came back to tell the distance | `unknown` | `unsure_zones`, and a hint |
| None came back | `nothing` | `last_felt_s`: when there last was something |
| None has come back since the start | `nothing` | A hint that it may be broken |
| Something lies on the sensor | `something` | A hint that it's covered |

**`nothing` doesn't mean empty.** An empty room and a broken laser give the same reading.
And things can be out of reach. By the datasheet, this is always within it:

| | In the dark | In bright daylight indoors (5000 lux) |
|---|---|---|
| White | 1.7 m | 80 cm |
| Grey (reflects 17 %) | 60 cm | 40 cm |

The sun outdoors is much brighter than that. Black things have a shorter reach, and glass
and mirrors may not be felt at all.

## How far to trust it

- **Distances are good to 1.5 cm** up to 20 cm, and beyond that to 5 %, or 11 % in
  daylight. Closer than 2 cm, the datasheet promises nothing.
- **It looks 45° wide and high.** Each of the 64 directions covers about a tenth of the
  distance: 5 cm at 50 cm. Anything much smaller can be missed, or seem farther away.
- **A window in front of the sensor** sends light back too. That needs a calibration,
  which there isn't yet.

## Wake an agent

```json
{"change": "closer", "where": "left", "zones": 16, "distance_cm": 35, "previous_cm": 120}
```

`something_moved` fires when something within 1.5 m comes, goes or moves by at least a
fifth of its distance and 5 cm, in at least three neighbouring directions.

- **Someone who sits down or a cup that is taken away counts.** Someone who walks past
  doesn't, since things have to stay for about two seconds. If they keep moving, the
  event comes after five.
- **At most one event every 10 seconds**, because each may cost a turn of the agent. If
  everything is back in its place by then, there is none.
- **It compares with the last event**, not with an empty room. So it works anywhere, but
  something that comes closer very slowly may take several events.
- **A wall at the end of its reach** comes and goes by itself. So a direction with doubtful
  readings has to be sure for up to three seconds before it counts.

The eye has the [requirements in Claude
Code](../spectral-eye/README.md#wake-an-agent). Then say what you want, for example:
*Subscribe to something_moved of the whiskers. When something comes closer than 50 cm,
read the map and tell me what shape it has.* **This hasn't been tried with Claude Code
yet**, only with a test client.

An event has only numbers and fixed words in it.

**Without anyone there,** [`mcp-wake`](../mcp-wake/README.md) starts an agent for each
event, for example to take a picture of what came closer.

## Try it without hardware

```sh
cargo build -p whiskers --features sim --example whiskers_stdio
printf 'object none\n' > /tmp/room
claude mcp add whiskers --env WHISKERS_SIM_ROOM=/tmp/room -- \
  "$PWD/target/debug/examples/whiskers_stdio"
```

It starts with a wall 120 cm away. To put something in front of it, write this to
`/tmp/room` and ask Claude what it feels:

```
object grey
distance 35
size 15
right -8
```

Then try `object black` with `distance 80`, `light sunny`, `covered yes`, `wall none` or
`fault no_laser`.
