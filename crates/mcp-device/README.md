# mcp-device

Describes a physical device and its tools for the
[Model Context Protocol](https://modelcontextprotocol.io) (MCP). It's `no_std`, needs
no heap and has no dependencies, so it runs on the device itself.

- **One description of each tool** gives strict argument checks on the device and the
  JSON Schema that clients see, with units and a safety class.
- **A guard** stops the device from acting too often, or twice when a client repeats a
  request with the same key. Dangerous actions need a person's approval. An action can
  also have a time limit, after which the device undoes it.
- **Results say how sure the device is.** Many can't tell whether something happened,
  such as an infrared remote. Then the outcome is `unknown`, not success.

```rust
use mcp_device::validate::{Reject, validate};
use mcp_device::{ArgValue, Param, ParamKind, SafetyClass, Tool, units};

static SET_HEAT: Tool = Tool {
    params: &[Param {
        name: "target",
        description: "Temperature to hold.",
        kind: ParamKind::Number { min: 5.0, max: 30.0, unit: units::CELSIUS },
        required: true,
    }],
    safety: SafetyClass::Actuate,
    ..Tool::observe("set_heat", "Set the heating", "Heat the room to a temperature.")
};

let args = validate(&SET_HEAT, [("target", ArgValue::Number(21.5))]).unwrap();
assert_eq!(args.number("target"), Some(21.5));
let too_hot = validate(&SET_HEAT, [("target", ArgValue::Int(90))]);
assert_eq!(too_hot, Err(Reject::Range("target")));
```

A device implements the trait `Device`. [`mcp_rs`](https://crates.io/crates/mcp_rs)
serves it to MCP clients, and has a complete example.

The metadata follows an
[experimental MCP extension](https://github.com/EmilLindfors/mcp/blob/master/extension/device.md).
**It hasn't been tested with real hardware yet, and may still change.**
