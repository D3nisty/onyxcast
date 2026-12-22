//! MessagePack (<https://github.com/msgpack/msgpack/blob/master/spec.md>)
//! for JSON values: what obs-websocket-js speaks by default in Node, and
//! so Companion. Small enough not to need a dependency.

use serde_json::{Map, Number, Value};

/// Deeper than any message is; keeps a hostile one off the stack.
const MAX_DEPTH: usize = 64;

pub(crate) fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    write(&mut out, value);
    out
}

/// A length with the shortest marker for it: `small` ones have it in the
/// marker itself.
fn length(out: &mut Vec<u8>, len: usize, small: (u8, usize), markers: (Option<u8>, u8, u8)) {
    let (in_marker, limit) = small;
    if len < limit {
        out.push(in_marker | len as u8);
    } else if let (Some(marker), Ok(len)) = (markers.0, u8::try_from(len)) {
        out.extend([marker, len]);
    } else if let Ok(len) = u16::try_from(len) {
        out.push(markers.1);
        out.extend(len.to_be_bytes());
    } else {
        out.push(markers.2);
        out.extend((len as u32).to_be_bytes());
    }
}

fn write(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(b) => out.push(0xc2 + u8::from(*b)),
        Value::Number(n) => write_number(out, n),
        Value::String(text) => write_text(out, text),
        Value::Array(list) => {
            length(out, list.len(), (0x90, 16), (None, 0xdc, 0xdd));
            for value in list {
                write(out, value);
            }
        }
        Value::Object(map) => {
            length(out, map.len(), (0x80, 16), (None, 0xde, 0xdf));
            for (key, value) in map {
                write_text(out, key);
                write(out, value);
            }
        }
    }
}

fn write_text(out: &mut Vec<u8>, text: &str) {
    length(out, text.len(), (0xa0, 32), (Some(0xd9), 0xda, 0xdb));
    out.extend(text.as_bytes());
}

fn write_number(out: &mut Vec<u8>, n: &Number) {
    if let Some(n) = n.as_u64() {
        match n {
            0..=0x7f => out.push(n as u8),
            0x80..=0xff => out.extend([0xcc, n as u8]),
            0x100..=0xffff => {
                out.push(0xcd);
                out.extend((n as u16).to_be_bytes());
            }
            0x1_0000..=0xffff_ffff => {
                out.push(0xce);
                out.extend((n as u32).to_be_bytes());
            }
            _ => {
                out.push(0xcf);
                out.extend(n.to_be_bytes());
            }
        }
    } else if let Some(n) = n.as_i64() {
        if let Ok(n) = i32::try_from(n) {
            out.push(0xd2);
            out.extend(n.to_be_bytes());
        } else {
            out.push(0xd3);
            out.extend(n.to_be_bytes());
        }
    } else {
        out.push(0xcb);
        out.extend(n.as_f64().unwrap_or(0.0).to_be_bytes());
    }
}

/// The value `bytes` hold; `None` if they aren't exactly one, or have
/// something JSON doesn't (binary data, a key that is no text).
pub(crate) fn decode(bytes: &[u8]) -> Option<Value> {
    let mut reader = Reader { rest: bytes };
    let value = reader.value(0)?;
    reader.rest.is_empty().then_some(value)
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn byte(&mut self) -> Option<u8> {
        self.array::<1>().map(|[b]| b)
    }

    fn len16(&mut self) -> Option<usize> {
        self.array().map(|b| usize::from(u16::from_be_bytes(b)))
    }

    fn len32(&mut self) -> Option<usize> {
        self.array()
            .and_then(|b| usize::try_from(u32::from_be_bytes(b)).ok())
    }

    fn text(&mut self, len: usize) -> Option<String> {
        std::str::from_utf8(self.take(len)?).ok().map(str::to_owned)
    }

    fn list(&mut self, len: usize, depth: usize) -> Option<Value> {
        // Not reserved ahead: the length is only a claim. Every value
        // takes a byte at least, so a false one ends soon.
        let mut list = Vec::new();
        for _ in 0..len {
            list.push(self.value(depth + 1)?);
        }
        Some(Value::Array(list))
    }

    fn map(&mut self, len: usize, depth: usize) -> Option<Value> {
        let mut map = Map::new();
        for _ in 0..len {
            let Value::String(key) = self.value(depth + 1)? else {
                return None;
            };
            map.insert(key, self.value(depth + 1)?);
        }
        Some(Value::Object(map))
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        let float = |n: f64| Number::from_f64(n).map(Value::Number);
        Some(match self.byte()? {
            n @ 0x00..=0x7f => n.into(),
            m @ 0x80..=0x8f => self.map(usize::from(m & 0x0f), depth)?,
            m @ 0x90..=0x9f => self.list(usize::from(m & 0x0f), depth)?,
            m @ 0xa0..=0xbf => Value::String(self.text(usize::from(m & 0x1f))?),
            0xc0 => Value::Null,
            0xc2 => false.into(),
            0xc3 => true.into(),
            0xca => float(f32::from_be_bytes(self.array()?).into())?,
            0xcb => float(f64::from_be_bytes(self.array()?))?,
            0xcc => self.byte()?.into(),
            0xcd => u16::from_be_bytes(self.array()?).into(),
            0xce => u32::from_be_bytes(self.array()?).into(),
            0xcf => u64::from_be_bytes(self.array()?).into(),
            0xd0 => i8::from_be_bytes(self.array()?).into(),
            0xd1 => i16::from_be_bytes(self.array()?).into(),
            0xd2 => i32::from_be_bytes(self.array()?).into(),
            0xd3 => i64::from_be_bytes(self.array()?).into(),
            0xd9 => {
                let len = usize::from(self.byte()?);
                Value::String(self.text(len)?)
            }
            0xda => {
                let len = self.len16()?;
                Value::String(self.text(len)?)
            }
            0xdb => {
                let len = self.len32()?;
                Value::String(self.text(len)?)
            }
            0xdc => {
                let len = self.len16()?;
                self.list(len, depth)?
            }
            0xdd => {
                let len = self.len32()?;
                self.list(len, depth)?
            }
            0xde => {
                let len = self.len16()?;
                self.map(len, depth)?
            }
            0xdf => {
                let len = self.len32()?;
                self.map(len, depth)?
            }
            n @ 0xe0..=0xff => (n as i8).into(),
            // Binary data and extension types.
            0xc1 | 0xc4..=0xc9 | 0xd4..=0xd8 => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn values_come_back() {
        let long = "x".repeat(300);
        let longer = "ü".repeat(40_000);
        let many: Vec<u32> = (0..70_000).collect();
        for value in [
            json!(null),
            json!([true, false]),
            json!([0, 127, 128, 255, 256, 65_535, 65_536, u64::MAX]),
            json!([-1, -32, -33, -40_000, i64::MIN]),
            json!([0.5, -1.25e300]),
            json!({"op": 1, "d": {"rpcVersion": 1, "ü": ["a", {}]}}),
            json!(long),
            json!(longer),
            json!(many),
            Value::Object((0..20).map(|i| (i.to_string(), json!(i))).collect()),
        ] {
            assert_eq!(decode(&encode(&value)), Some(value));
        }
    }

    #[test]
    fn uses_the_short_forms() {
        assert_eq!(encode(&json!({"op": 6})), b"\x81\xa2op\x06");
        assert_eq!(encode(&json!(["a"])), b"\x91\xa1a");
        // Other encoders' forms.
        assert_eq!(decode(b"\xff"), Some(json!(-1)));
        assert_eq!(decode(b"\xca\x3f\x00\x00\x00"), Some(json!(0.5)));
        assert_eq!(decode(b"\xd1\xff\xfe"), Some(json!(-2)));
    }

    #[test]
    fn broken_bytes_are_refused() {
        for bytes in [
            &b""[..],
            b"\xa5abc",
            // A list that claims four billion entries.
            b"\xdd\xff\xff\xff\xff",
            // A key that is no text.
            b"\x81\x01\x01",
            // Binary data, and something after the value.
            b"\xc4\x01a",
            b"\x01\x01",
            // Text that isn't UTF-8, and a number JSON doesn't have.
            b"\xa1\xff",
            b"\xcb\x7f\xf8\x00\x00\x00\x00\x00\x00",
        ] {
            assert_eq!(decode(bytes), None, "{bytes:x?}");
        }
        assert_eq!(decode(&[0x91; 10_000]), None, "nested too deep");
    }
}
