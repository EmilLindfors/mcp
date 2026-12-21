//! Print the heat pump's MCP `tools/list` result (pretty-printed).
fn main() {
    let mut s = String::new();
    heatpump::write_tools_list(&mut s).unwrap();
    let v: serde_json::Value = serde_json::from_str(&s).expect("valid JSON");
    println!("{}", serde_json::to_string_pretty(&v).unwrap());
    eprintln!("{} bytes compact", s.len());
}
