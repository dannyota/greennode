use std::collections::BTreeMap;

use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;

const PORTAL_NUMBER_NEWTYPE: &str = "$greennode::portal-number";

/// Dynamic JSON value from a portal response, preserving exact number text.
#[derive(Clone, Default, PartialEq)]
pub enum PortalValue {
    /// JSON `null`.
    #[default]
    Null,
    /// JSON `true` or `false`.
    Bool(bool),
    /// JSON string decoded with Go-compatible UTF-8 and surrogate normalization.
    String(String),
    /// JSON number keeping its wire spelling, or its Go float64 spelling in quota lists.
    Number(PortalNumber),
    /// JSON array in wire element order.
    Array(Vec<PortalValue>),
    /// JSON object in ascending key order; sensitive keys redact when serialized.
    Object(BTreeMap<String, PortalValue>),
}

impl PortalValue {
    /// Returns the string payload when this value is a JSON string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Returns the preserved number when this value is a JSON number.
    pub fn as_number(&self) -> Option<&PortalNumber> {
        match self {
            Self::Number(value) => Some(value),
            _ => None,
        }
    }
}

crate::error::debug_record!(PortalValue => |self, f| {
    f.write_str("PortalValue([REDACTED])")
});

/// Preserved JSON number text from a portal response; equality compares exact spelling.
#[derive(Clone)]
pub struct PortalNumber(Box<RawValue>);

impl PortalNumber {
    pub(super) fn from_raw(raw: &RawValue) -> Self {
        Self(raw.to_owned())
    }

    pub(super) fn from_normalized(text: String) -> Result<Self, &'static str> {
        let bytes = text.as_bytes();
        if !matches!(bytes.first(), Some(b'-' | b'0'..=b'9'))
            || bytes.last().is_some_and(u8::is_ascii_whitespace)
        {
            return Err("invalid number");
        }
        RawValue::from_string(text)
            .map(Self)
            .map_err(|_| "invalid number")
    }

    /// Returns the exact JSON number spelling with no surrounding whitespace.
    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    /// Rounds to binary64, keeping negative zero and returning `None` on overflow; underflow may round to zero.
    pub fn as_f64(&self) -> Option<f64> {
        self.0
            .get()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
    }
}

impl PartialEq for PortalNumber {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

crate::error::debug_record!(PortalNumber => |self, f| {
    f.write_str("PortalNumber([REDACTED])")
});

impl Serialize for PortalNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_newtype_struct(PORTAL_NUMBER_NEWTYPE, self.0.as_ref())
    }
}

impl Serialize for PortalValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ProjectedValue {
            value: self,
            redact: true,
        }
        .serialize(serializer)
    }
}

pub(super) fn serialize_fields<S: Serializer>(
    fields: &BTreeMap<String, PortalValue>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    ProjectedMap {
        fields,
        redact: true,
    }
    .serialize(serializer)
}

pub(super) fn unredacted_fields(fields: &BTreeMap<String, PortalValue>) -> impl Serialize + '_ {
    ProjectedMap {
        fields,
        redact: false,
    }
}

struct ProjectedMap<'a> {
    fields: &'a BTreeMap<String, PortalValue>,
    redact: bool,
}

impl Serialize for ProjectedMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.fields.len()))?;
        for (key, value) in self.fields {
            if self.redact && super::sensitive(key) {
                map.serialize_entry(key, "<redacted>")?;
            } else {
                map.serialize_entry(
                    key,
                    &ProjectedValue {
                        value,
                        redact: self.redact,
                    },
                )?;
            }
        }
        map.end()
    }
}

struct ProjectedValue<'a> {
    value: &'a PortalValue,
    redact: bool,
}

impl Serialize for ProjectedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            PortalValue::Null => serializer.serialize_unit(),
            PortalValue::Bool(value) => serializer.serialize_bool(*value),
            PortalValue::String(value) => serializer.serialize_str(value),
            PortalValue::Number(value) => value.serialize(serializer),
            PortalValue::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&ProjectedValue {
                        value,
                        redact: self.redact,
                    })?;
                }
                seq.end()
            }
            PortalValue::Object(fields) => ProjectedMap {
                fields,
                redact: self.redact,
            }
            .serialize(serializer),
        }
    }
}
