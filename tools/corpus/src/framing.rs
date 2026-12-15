use anyhow::Result;
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::io::{BufRead, Read};

// Carry depth explicitly so exactly 128 containers are accepted, including the root.
#[derive(Clone, Copy)]
struct Node(usize);
impl<'de> DeserializeSeed<'de> for Node {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Node {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_f64<E>(self, n: f64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(s.into())
    }
    fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
        Ok(b.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        if self.0 >= 128 {
            return Err(Error::custom("too_deep"));
        }
        let mut items = vec![];
        while let Some(v) = seq.next_element_seed(Node(self.0 + 1))? {
            items.push(v)
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        if self.0 >= 128 {
            return Err(Error::custom("too_deep"));
        }
        let mut obj = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if obj
                .insert(k, map.next_value_seed(Node(self.0 + 1))?)
                .is_some()
            {
                return Err(Error::custom("duplicate_key"));
            }
        }
        Ok(Value::Object(obj))
    }
}
fn parse(raw: &[u8]) -> serde_json::Result<Value> {
    let mut d = serde_json::Deserializer::from_slice(raw);
    d.disable_recursion_limit();
    let v = Node(0).deserialize(&mut d)?;
    d.end()?;
    Ok(v)
}

#[derive(Default, Debug)]
pub(crate) struct Stats {
    pub records: u64,
    pub invalid: u64,
    pub blank: u64,
    pub bytes: u64,
    pub field_errors: u64,
    pub errors: Vec<String>,
}
impl Stats {
    pub fn merge(&mut self, other: Self) {
        self.records += other.records;
        self.invalid += other.invalid;
        self.blank += other.blank;
        self.bytes += other.bytes;
        self.field_errors += other.field_errors;
        self.errors
            .extend(other.errors.into_iter().take(20 - self.errors.len()));
    }
}
pub(crate) struct Record<'a> {
    pub line: u64,
    pub offset: u64,
    pub raw: &'a [u8],
    pub value: Value,
}

pub(crate) fn read(
    mut reader: impl BufRead,
    path: &str,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<Stats> {
    const MAX: usize = 8 << 20;
    let mut stats = Stats::default();
    let mut raw = Vec::new();
    let mut line = 0;
    loop {
        raw.clear();
        let offset = stats.bytes;
        let n = reader
            .by_ref()
            .take((MAX + 2) as u64)
            .read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        stats.bytes += n as u64;
        line += 1;
        if raw.last() == Some(&b'\n') {
            raw.pop();
        } else if n == MAX + 2 {
            stats.bytes += reader.skip_until(b'\n')? as u64
        }
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        let error = if raw.len() > MAX {
            "line_too_long".into()
        } else if raw.iter().all(u8::is_ascii_whitespace) {
            stats.blank += 1;
            continue;
        } else if std::str::from_utf8(&raw).is_err() {
            "not_utf8".into()
        } else {
            match parse(&raw) {
                Ok(value) if value.is_object() => {
                    stats.records += 1;
                    visit(Record {
                        line,
                        offset,
                        raw: &raw,
                        value,
                    })?;
                    continue;
                }
                Ok(_) => "not_an_object".into(),
                Err(e) => format!("invalid_json {e}"),
            }
        };
        stats.invalid += 1;
        if stats.errors.len() < 20 {
            stats
                .errors
                .push(format!("{path}:{line} offset={offset} {error}"))
        }
    }
    Ok(stats)
}
