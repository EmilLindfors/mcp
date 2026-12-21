"""Execute the handoff's code-reading claims about dcp.safety against pydcp 0.3.1."""
import math
from dcp.manifest import Manifest
from dcp.safety import check_call, SafetyError

m = Manifest.from_dict({"intents": [
    {"name": "set_level", "params": {"level": {"type": "float", "range": [0, 100]}}, "capability": "x.w"},
    {"name": "set_on", "params": {"on": {"type": "bool"}}, "capability": "x.w"},
    {"name": "set_count", "params": {"n": {"type": "int", "range": [0, 10]}}, "capability": "x.w"},
    {"name": "set_delay", "params": {"d": {"type": "int", "range": [1, 5], "default": 99}}, "capability": "x.w"},
]})
caps = {"x.w"}
def run(label, intent, params):
    try:
        out = check_call(m.intents[intent], params, granted_capabilities=caps)
        print(f"ACCEPTED  {label:38} -> {out}")
    except SafetyError as e:
        print(f"rejected  {label:38} -> {e.status}: {e.message}")
run("NaN level", "set_level", {"level": float("nan")})
run("'nan' string level", "set_level", {"level": "nan"})
run("bool from string 'false'", "set_on", {"on": "false"})
run("int 9.99 (range 0..10)", "set_count", {"n": 9.99})
run("int 10.9 (range 0..10)", "set_count", {"n": 10.9})
run("default 99 outside range 1..5", "set_delay", {})
