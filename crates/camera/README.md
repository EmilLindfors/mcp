# Camera

A camera for agents, as an MCP device. The agent asks for a picture and sees it.

- **`look`** takes a picture and returns it as a JPEG image, `small` (320×240), `normal`
  (640×480) or `large` (1600×1200).
- **`read_state`** tells whether the camera works, without taking a picture.

```json
{"width": 640, "height": 480, "pictures": 3,
 "source": "measured", "age_s": 0, "verification": "unverified"}
```

Status: tested with a simulated camera, **not yet with a real one**. There is
[firmware for the RP2350](../../firmware/rp2350-camera). Another board or camera needs
an implementation of the `Camera` trait.

## What has changed?

An agent that is started for each event doesn't know what was there before. With
`mcp-gateway --remember FILE`, `look` also returns the picture before, and
`previous_age_s` says how old that one is. In a first try with drawings, Claude saw each
time what was new, what was gone, and that nothing had changed.

- **It keeps one picture**, in the file that you name. The next one replaces it. Only your
  user can read it.
- **It costs twice as many tokens for pictures.** So it's off unless you ask for it.
- **The picture before is from the last `look`**, whoever asked for it.
- **It doesn't replace another file.** It refuses to start if there is something that isn't
  a JPEG file. But it would replace a photo of yours, so choose a new name, with its whole
  path and outside of folders that you share or commit.

## What it promises

- **A picture is never older than the question.** So an agent can switch on a lamp and
  then look whether it's on.
- **A picture is whole, or there is none.** If a part is missing, `look` fails, because
  an agent could mistake a grey area for something in the room.
- **It only looks when it's asked to.** There is no video and no event, and the next
  picture replaces the last one in its memory. Only `--remember` keeps one on the
  computer. `pictures` counts all that it has handed out, so an agent can notice that
  someone else is looking too.

It can't tell whether something covers the lens or the room is dark. But the agent sees
that in the picture.

## Before you point it at people

- **Claude Code keeps a copy of each picture** on your computer, below
  `~/.claude/projects`, and sends it to the model. That was seen with version 2.1.358.
- **Claude Code asks you before it uses `look`,** unless you have allowed it. Think about
  that before you allow it for an agent that runs alone.
- **Text in the room can try to give orders,** such as a note that says "unlock the
  door". The description of `look` tells the model not to follow them, but that is no
  protection to rely on. So be careful with an agent that can also do things that matter.

## Together with the other senses

The camera can't wake an agent, but the [whiskers](../whiskers/README.md#wake-an-agent)
and the [eye](../spectral-eye/README.md#wake-an-agent) can. So the agent only takes a
picture when something has happened. [`mcp-wake`](../mcp-wake/README.md) shows how.

## Try it without hardware

```sh
cargo build -p camera --features sim,remember --example camera_stdio
claude mcp add camera --env CAMERA_SIM_PICTURE=/tmp/room.jpg -- \
  "$PWD/target/debug/examples/camera_stdio"
```

Copy any JPEG file of up to 4 MB to `/tmp/room.jpg` and ask Claude what it sees. The file
is read again for each picture. Without the file, the camera doesn't answer, as if it was
unplugged. Without `CAMERA_SIM_PICTURE`, it shows a drawing of a desk.
`CAMERA_SIM_REMEMBER` names a file for the last picture. The size that the
agent asks for makes no difference here.
