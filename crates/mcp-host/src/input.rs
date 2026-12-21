//! JSON objects must have unique decoded names. Deserializing straight to
//! serde_json::Value would silently keep the last of two conflicting controls.
use std::fmt;

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

pub(crate) struct Message(pub Value);

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Json).map(Message)
    }
}

struct Json;

impl<'de> Visitor<'de> for Json {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom("duplicate object key"));
            }
            object.insert(key, map.next_value::<Message>()?.0);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut array = Vec::new();
        while let Some(Message(v)) = seq.next_element()? {
            array.push(v);
        }
        Ok(Value::Array(array))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
        Ok(b.into())
    }

    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(s.into())
    }

    fn visit_i64<E>(self, i: i64) -> Result<Value, E> {
        Ok(i.into())
    }

    fn visit_u64<E>(self, u: u64) -> Result<Value, E> {
        Ok(u.into())
    }

    fn visit_f64<E>(self, f: f64) -> Result<Value, E> {
        Ok(f.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicates_before_value_construction() {
        for raw in [
            r#"{"arguments":{"brightness":1,"brightness":2}}"#,
            r#"{"_meta":{"no.lindfors/device":{"dryRun":true,"dry\u0052un":false}}}"#,
            r#"{"params":{},"params":{}}"#,
        ] {
            assert!(serde_json::from_str::<Value>(raw).is_ok());
            assert!(serde_json::from_str::<Message>(raw).is_err());
        }
        let raw = r#"{"arguments":{"a":1,"b":[true,-10,2.5,"yes",null]},"_meta":{"a":1}}"#;
        assert_eq!(
            serde_json::from_str::<Message>(raw).unwrap().0,
            serde_json::from_str::<Value>(raw).unwrap()
        );
    }
}
