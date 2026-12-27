//! Do not let conversion to serde_json::Value silently overwrite a condition.
use super::*;
use serde::de::{MapAccess, SeqAccess, Visitor};

struct Unique;

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Unique)
    }
}

impl<'de> Visitor<'de> for Unique {
    type Value = Unique;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unique JSON keys")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            map.next_value::<Unique>()?;
        }
        Ok(Unique)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        while seq.next_element::<Unique>()?.is_some() {}
        Ok(Unique)
    }
    fn visit_unit<E>(self) -> Result<Unique, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Unique, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Unique, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Unique, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Unique, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Unique, E> {
        Ok(self)
    }
}

pub(in crate::bootstrap) fn strict(bytes: &[u8]) -> R<()> {
    serde_json::from_slice::<Unique>(bytes)
        .map(|_| ())
        .map_err(|_| "查询字段重复或格式错误".into())
}
