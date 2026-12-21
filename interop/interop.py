"""Drive the Rust dcp-device lamp with the Python reference Bridge (pydcp 0.3.1).

Usage: python interop.py <path-to-lamp_stdio-binary> <path-to-lamp_manifest.yaml>

The Rust binary speaks UART framing (COBS + CRC) on stdin/stdout, so this
transport is the reference UartTransport with a subprocess instead of a port.
"""
from __future__ import annotations

import asyncio
import os
import sys

from dcp.bridge import Bridge
from dcp.framing import unwrap, wrap
from dcp.manifest import Manifest
from dcp.tokens import mint
from dcp.transports.base import Transport
from dcp.wire import Frame, Kind, intent_id

SECRET_HEX = "616e206578616d706c652077697265207365637265742c203332206279746573"
results: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    results.append((name, ok, detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}  {detail}")


class SubprocessTransport(Transport):
    def __init__(self, binary: str, env: dict | None = None) -> None:
        self.binary, self.env = binary, env
        self.sent: list[bytes] = []

    async def open(self) -> None:
        ctl_r, self.ctl_w = os.pipe()
        self.proc = await asyncio.create_subprocess_exec(
            self.binary, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            env={**os.environ, **(self.env or {}), "DCP_CONTROL_FD": str(ctl_r)},
            pass_fds=(ctl_r,),
        )
        os.close(ctl_r)

    def motion(self) -> None:
        os.write(self.ctl_w, b"!")

    async def send(self, frame: bytes) -> None:
        self.sent.append(frame)
        await self.raw(wrap(frame))

    async def raw(self, data: bytes) -> None:
        self.proc.stdin.write(data)
        await self.proc.stdin.drain()

    async def frames(self):
        buf = bytearray()
        while True:
            b = await self.proc.stdout.read(1)
            if not b:
                return
            if b == b"\x00":
                if buf:
                    yield unwrap(bytes(buf))
                    buf.clear()
            else:
                buf.append(b[0])

    async def close(self) -> None:
        os.close(self.ctl_w)
        self.proc.stdin.close()
        await self.proc.wait()


async def plain(binary: str, manifest: Manifest) -> None:
    tr = SubprocessTransport(binary)
    await tr.open()
    bridge = Bridge(manifest, tr, granted_capabilities={"lamp.write", "lamp.read"})
    events: list[tuple[int, dict]] = []
    bridge.on_event(lambda iid, payload: events.append((iid, payload)))
    await bridge.start()

    r = await bridge.call("set_brightness", {"level": 60})
    check("call: set_brightness(60)", r.status == "ok", repr(r))
    r = await bridge.call("read_brightness")
    check("read: read_brightness == 60.0", r.ok and r.data.get("value") == 60.0, repr(r))
    r = await bridge.call("set_brightness", {"level": 80}, dry_run=True)
    check("dry-run: predicted from/to", r.ok and r.data == {"from": 60.0, "to": 80.0}, repr(r))
    r = await bridge.call("read_brightness")
    check("dry-run left state unchanged", r.data.get("value") == 60.0, repr(r))
    r = await bridge.call("set_brightness", {"level": 150})
    check("bridge rejects range before the wire", r.status == "range", repr(r))
    r = await bridge.call("set_color", {"r": 1, "g": 2, "b": 3})
    check("manifest intent missing in firmware -> unknown_intent", r.status == "unknown_intent", repr(r))

    # Bypass the Bridge's checks: the device must still enforce what it must.
    await tr.send(Frame(Kind.CALL, 900, intent_id("set_brightness"), {"level": 150.0}).encode())
    await asyncio.sleep(0.2)
    r = await bridge.call("read_brightness")
    check("device-side range check holds without the Bridge", r.data.get("value") == 60.0, repr(r))

    tr.motion()  # simulate the motion sensor firing
    await asyncio.sleep(0.2)
    ok = events == [(intent_id("motion_detected"), {"confidence": 0.87})]
    check("event: motion_detected reaches Bridge listeners", ok, repr(events))
    await bridge.stop()


async def tokens(binary: str, manifest: Manifest) -> None:
    secret = os.urandom(32)
    tr = SubprocessTransport(binary)
    await tr.open()
    bridge = Bridge(manifest, tr, token=mint({"lamp.read"}, secret=secret, ttl_seconds=60), secret=secret)
    await bridge.start()
    r = await bridge.call("set_brightness", {"level": 10})
    check("token without lamp.write -> capability_required", r.status == "capability_required", repr(r))
    r = await bridge.call("read_brightness")
    check("token with lamp.read can read", r.ok, repr(r))
    await bridge.stop()


async def signed(binary: str, manifest: Manifest) -> None:
    key = bytes.fromhex(SECRET_HEX)
    env = {"DCP_WIRE_SECRET": SECRET_HEX}

    tr = SubprocessTransport(binary, env)
    await tr.open()
    bridge = Bridge(manifest, tr, granted_capabilities={"lamp.write", "lamp.read"}, wire_secret=key, timeout=0.5)
    await bridge.start()
    r = await bridge.call("set_brightness", {"level": 100})
    check("HMAC: Python-signed call accepted, Rust-signed reply verified", r.ok, repr(r))
    captured = tr.sent[-1]
    r = await bridge.call("set_brightness", {"level": 0})
    check("HMAC: second call", r.ok, repr(r))

    await tr.send(captured)  # attacker replays a frame sniffed from the bus
    await asyncio.sleep(0.2)
    r = await bridge.call("read_brightness")
    check("REPLAY: captured frame re-applied (spec gap, expected)", r.data.get("value") == 100.0, repr(r))
    await bridge.stop()

    tr = SubprocessTransport(binary, env)
    await tr.open()
    bridge = Bridge(manifest, tr, granted_capabilities={"lamp.write"}, timeout=0.5)
    await bridge.start()
    r = await bridge.call("set_brightness", {"level": 5})
    check("HMAC: unsigned Bridge is ignored by signed device", r.status == "busy", repr(r))
    await bridge.stop()


async def main() -> None:
    binary, manifest_path = sys.argv[1], sys.argv[2]
    manifest = Manifest.load(manifest_path)
    await plain(binary, manifest)
    await tokens(binary, manifest)
    await signed(binary, manifest)
    failed = [n for n, ok, _ in results if not ok]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    asyncio.run(main())
