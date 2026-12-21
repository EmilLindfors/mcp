"""Run a device-extension smoke test against the built RGB simulator on stdio.

    cargo build -p rgb-light --features sim --example sim_stdio
    python3 interop/device_stdio.py
"""

import json
import os
import subprocess
import time

EXT = "no.lindfors/device"
META = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientInfo": {"name": "device-smoke", "version": "1"},
    "io.modelcontextprotocol/clientCapabilities": {},
}


def exercise(server):
    def exchange(line):
        print(line, file=server.stdin, flush=True)
        return json.loads(server.stdout.readline())

    def request(method, **params):
        request.counter += 1
        msg = {
            "jsonrpc": "2.0",
            "id": request.counter,
            "method": method,
            "params": {"_meta": META, **params},
        }
        reply = exchange(json.dumps(msg))
        assert reply["id"] == msg["id"] and "result" in reply, reply
        return reply["result"]

    request.counter = 0
    caps = request("server/discover")["capabilities"]
    uri = caps["extensions"][EXT]["stateResource"]
    assert uri in [r["uri"] for r in request("resources/list")["resources"]]

    def read():
        result = request("resources/read", uri=uri)
        assert result["ttlMs"] == 0
        return json.loads(result["contents"][0]["text"])

    # Exercise the actual JSON parser. A map constructed in memory would
    # already have discarded the duplicate.
    bad = exchange(
        r'{"jsonrpc":"2.0","id":0,"method":"tools/call","params":{"name":"set_light",'
        r'"arguments":{"brightness":100},"_meta":{"no.lindfors/device":'
        r'{"dryRun":true,"dry\u0052un":false}}}}'
    )
    assert bad["error"]["code"] == -32700, bad
    assert not read()["on"]
    preview = request(
        "tools/call", name="set_light", arguments={"brightness": 100},
        _meta={**META, EXT: {"dryRun": True}},
    )
    assert preview["_meta"][EXT]["dryRun"] and not read()["on"]
    action = request(
        "tools/call", name="set_light", arguments={"brightness": 100},
        _meta={**META, EXT: {"idempotencyKey": "light-test-1"}},
    )
    assert action["_meta"][EXT]["outcome"] == "applied", action
    assert action["structuredContent"]["verification"] == "pending"
    deadline = time.monotonic() + 3
    state = read()
    while state["verification"] == "pending" and time.monotonic() < deadline:
        time.sleep(0.02)
        state = read()
    assert state["verification"] == "mismatch", state
    print(f'{uri} reported {state["verification"]} after an applied command')


if __name__ == "__main__":
    with subprocess.Popen(
        ["target/debug/examples/sim_stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        env={**os.environ, "RGB_SIM_FAULT": "unplugged"},
    ) as server:
        exercise(server)
