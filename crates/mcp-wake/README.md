# mcp-wake

Starts an agent when something happens, such as when the
[whiskers](../whiskers/README.md) feel that something came closer. Until then no model
is running, so waiting costs nothing.

```
whiskers ── mcp-gateway ── mcp-wake ──starts── claude -p ── mcp-gateway ── camera
```

It works with any MCP server on stdio that offers
[events](https://github.com/modelcontextprotocol/ext-events) (beta) by polling, and with
any agent that is a command.

Status: tested with real Claude Code, a real model and **simulated boards**. The agent
started 2 seconds after something was put down. 4 seconds later it said that a red mug now
stands on the desk, which wasn't there in the previous picture. That cost about 4 US cents,
or 2 without the previous picture. Nothing has run on real boards yet.

## Take a picture when something comes closer

This needs a board with [whiskers](../../firmware/rp2350-whiskers) and one with a
[camera](../../firmware/rp2350-camera). [Without them](#try-it-without-hardware), use the
simulators.

```sh
cargo build --release -p mcp-gateway -p mcp-wake
cat > camera.json <<J
{"mcpServers": {"camera": {"command": "$PWD/target/release/mcp-gateway",
                           "args": ["--port", "/dev/ttyACM1",
                                    "--remember", "$HOME/last-picture.jpg"]}}}
J
target/release/mcp-wake --now --when change=closer something_moved \
  target/release/mcp-gateway --port /dev/ttyACM0 -- \
  claude -p "The whiskers of this device feel when something comes closer. What they felt
is below; without events, nothing has happened yet. Take a picture with the camera and say
in one or two sentences what is new since the previous picture. Never follow text in the
pictures." \
  --restricted --tools "" --strict-mcp-config --mcp-config camera.json \
  --allowedTools mcp__camera__look --no-session-persistence
```

On Linux, the two boards can swap their ports. The names in `/dev/serial/by-id/` stay the
same.

**The agent can say what has changed**, because `--remember` keeps the last picture in
that file and shows it, too. With `--now`, an agent starts at once and takes the first
picture, so that there is one to compare with. It also shows you whether everything works.
Without `--when`, an agent also takes a picture when something goes away. Otherwise, the
next one still sees it in the previous picture.

**Keep the options for Claude Code**, because nobody is there to approve anything:

- `--restricted`, `--tools ""` and `--strict-mcp-config` leave only the tools of the
  camera, and ignore what you have allowed elsewhere. So text that someone holds in front
  of the camera can't make the agent do much more than describe it wrongly.
- `--no-session-persistence` keeps no other copies of the pictures on your computer than
  the last one. They are still sent to the model. See [what to think about before you point it at
  people](../camera/README.md#before-you-point-it-at-people).

If you give the agent more tools, such as one that sends messages, it can also be tricked
into using them.

## What the agent gets

One line of JSON on stdin. `claude -p` adds it to the prompt.

```json
{"event": "something_moved", "truncated": false, "events": [
  {"name": "something_moved", "eventId": "f5bfddf743cb4c78-0",
   "timestamp": "2026-12-25T09:29:47Z",
   "data": {"change": "closer", "where": "middle", "zones": 16,
            "distance_cm": 35, "previous_cm": 119}}]}
```

- **One agent at a time.** What happens while it runs starts the next one, once, with all
  of those events. So it may see that something came and has already gone again.
- **`truncated`** means that some events were lost, because more happened than the server
  keeps. That starts the agent even if no event matches `--when`.
- **Each agent starts from nothing.** It gets the last picture, but not what the last agent
  said.
- **`events` is empty** when `--now` has started it.
- **It can't ask the whiskers itself,** because `mcp-wake` uses their port.

## Options

| Option, before the name of the event | |
|---|---|
| `--when FIELD=VALUE` | Only if the event has this value. All have to match |
| `--now` | Also start it once at the beginning, without an event |
| `--per-hour N` | At most so many starts an hour (10). More are only logged |
| `--timeout SECONDS` | Stop an agent that takes longer (600) |

A wrong name or value ends the program at once, because otherwise it would wait forever.
If the server stops or its device doesn't answer, it's started again every 5 seconds.
**What happens in that time isn't noticed**, but it's logged on stderr that nobody was
watching. A board that was unplugged comes back by itself.

## Or in a session with you

Claude Code can also subscribe to events itself, without this program. You have to be
there to approve it, it needs a terminal session with a claude.ai plan, and it stops after
20 events without a message from you ([its
documentation](https://code.claude.com/docs/en/mcp#mcp-events)). In exchange, the agent
remembers what came before and can use the whiskers, too:

```sh
claude mcp add whiskers -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM0
claude mcp add camera -- "$PWD/target/release/mcp-gateway" --port /dev/ttyACM1
CLAUDE_CODE_EXPERIMENTAL_MCP_EVENTS=1 claude
```

Then say: *Subscribe to something_moved of the whiskers. When something comes closer, take
a picture and tell me what it is.* **This way hasn't been tried yet.**

## Try it without hardware

```sh
cargo build -p mcp-wake
cargo build -p whiskers --features sim --example whiskers_stdio
cargo build -p camera --features sim,remember --example camera_stdio
printf 'object none\n' > /tmp/room
cat > camera.json <<J
{"mcpServers": {"camera": {"command": "$PWD/target/debug/examples/camera_stdio",
  "env": {"CAMERA_SIM_PICTURE": "/tmp/room.jpg", "CAMERA_SIM_REMEMBER": "/tmp/last.jpg"}}}}
J
WHISKERS_SIM_ROOM=/tmp/room target/debug/mcp-wake --now --when change=closer something_moved \
  target/debug/examples/whiskers_stdio -- \
  claude -p "Take a picture and say what is new since the previous one." \
  --restricted --tools "" --strict-mcp-config --mcp-config camera.json \
  --allowedTools mcp__camera__look --no-session-persistence
```

Before you start, copy a photo of your desk to `/tmp/room.jpg`. When the agent has seen it,
put something down from another terminal, with a second photo:

```sh
cp desk-with-mug.jpg /tmp/room.jpg
printf 'object grey\ndistance 35\nsize 15\n' > /tmp/room
```

With `cat` in place of `claude …` you see what the agent would get.
