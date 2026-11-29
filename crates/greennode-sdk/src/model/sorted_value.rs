use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;

pub(crate) fn sorted(value: &Value) -> SortedValue<'_> {
    SortedValue {
        value,
        dynamic: false,
        marked: false,
        floats: false,
    }
}

pub(crate) fn to_vec(value: &Value) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&sorted(value))
}

pub(crate) fn floats(value: &Value) -> SortedValue<'_> {
    SortedValue {
        value,
        dynamic: false,
        marked: false,
        floats: true,
    }
}

pub(crate) fn dynamic(value: &Value) -> SortedValue<'_> {
    SortedValue {
        value,
        dynamic: true,
        marked: false,
        floats: true,
    }
}

pub(crate) struct SortedValue<'a> {
    value: &'a Value,
    dynamic: bool,
    marked: bool,
    floats: bool,
}

impl Serialize for SortedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            Value::Object(_) if self.dynamic && !self.marked => serializer
                .serialize_newtype_struct(
                    "$greennode::dynamic-map",
                    &Self {
                        marked: true,
                        ..*self
                    },
                ),
            Value::Object(fields) => {
                let mut entries: Vec<_> = fields.iter().collect();
                entries.sort_unstable_by_key(|(key, _)| *key);
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(
                        key,
                        &Self {
                            value,
                            marked: self.marked,
                            ..*self
                        },
                    )?;
                }
                map.end()
            }
            Value::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&Self { value, ..*self })?;
                }
                seq.end()
            }
            Value::Number(number) if self.floats => number
                .as_f64()
                .ok_or_else(|| serde::ser::Error::custom("invalid number"))?
                .serialize(serializer),
            value => value.serialize(serializer),
        }
    }
}

impl Copy for SortedValue<'_> {}
impl Clone for SortedValue<'_> {
    fn clone(&self) -> Self {
        *self
    }
}
