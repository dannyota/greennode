use std::collections::HashMap;

use serde_json::{Map, Value, value::RawValue};

use crate::cli::input::{
    InputError, JsonChecks, JsonNormalization, JsonObject, JsonShape, NestedField, decode_integer,
    decode_list, decode_member, decode_strings, decode_struct, document_fields,
};

const INVALID: InputError = InputError("--cli-input-json: invalid nested Monitor input");

enum Field {
    Text,
    Bool,
    Integer,
    TextList,
}

type ObjectFields = &'static dyn NormalizeObject;

trait NormalizeObject: JsonObject {
    fn decode(&self, raw: &RawValue) -> Result<Value, ()>;
}

impl<const N: usize> NormalizeObject for [NestedField<Map<String, Value>>; N] {
    fn decode(&self, raw: &RawValue) -> Result<Value, ()> {
        decode_struct(raw, Map::new(), self).map(Value::Object)
    }
}

macro_rules! field {
    ($name:literal, TextList) => {
        NestedField::nullable($name, |output, raw| {
            set_field(output, $name, Field::TextList, raw)
        })
    };
    ($name:literal, $kind:ident) => {
        NestedField::scalar($name, |output, raw| {
            set_field(output, $name, Field::$kind, raw)
        })
    };
}

const HEADERS: [NestedField<Map<String, Value>>; 2] = [field!("Key", Text), field!("Value", Text)];
const ASSERTIONS: [NestedField<Map<String, Value>>; 3] = [
    field!("type", Text),
    field!("operator", Text),
    field!("target", Text),
];
const NOTIFICATIONS: [NestedField<Map<String, Value>>; 3] = [
    field!("In-alarm", TextList),
    field!("Up", TextList),
    field!("Undetermined", TextList),
];
const RESEND: [NestedField<Map<String, Value>>; 4] = [
    field!("Enabled", Bool),
    field!("Statuses", TextList),
    field!("Period", Integer),
    field!("Times", Integer),
];

enum Shape {
    Object(ObjectFields),
    List(ObjectFields),
    TextMap,
    Integer,
}

type FieldShape = (&'static str, Shape);

const CHECK_FIELDS: &[FieldShape] = &[
    ("Assertions", Shape::List(&ASSERTIONS)),
    ("Notifications", Shape::Object(&NOTIFICATIONS)),
    ("Headers", Shape::TextMap),
    ("Query", Shape::TextMap),
    ("Timeout", Shape::Integer),
    ("TestFrequency", Shape::Integer),
    ("Tests", Shape::Integer),
    ("FailedLocations", Shape::Integer),
];
const CHANNEL_FIELDS: &[FieldShape] = &[("Headers", Shape::List(&HEADERS))];
const ALARM_FIELDS: &[FieldShape] = &[
    ("Resend", Shape::Object(&RESEND)),
    ("TimeFrame", Shape::Integer),
];

pub(super) const CHECK: JsonChecks = checks(JsonNormalization {
    normalize: |bytes| normalize(bytes, CHECK_FIELDS),
    field_shape: |name| field_shape(name, CHECK_FIELDS),
});
pub(super) const CHANNEL: JsonChecks = checks(JsonNormalization {
    normalize: |bytes| normalize(bytes, CHANNEL_FIELDS),
    field_shape: |name| field_shape(name, CHANNEL_FIELDS),
});
pub(super) const ALARM: JsonChecks = checks(JsonNormalization {
    normalize: |bytes| normalize(bytes, ALARM_FIELDS),
    field_shape: |name| field_shape(name, ALARM_FIELDS),
});

const fn checks(normalize: JsonNormalization) -> JsonChecks {
    JsonChecks {
        custom_keys: false,
        validate: |_| Ok(()),
        read_error: |error| error,
        normalize: Some(normalize),
    }
}

fn field_shape(name: &str, shapes: &[FieldShape]) -> JsonShape {
    match shapes.iter().find(|(field, _)| *field == name) {
        Some((_, Shape::Object(fields))) => JsonShape::Object(*fields),
        Some((_, Shape::List(fields))) => JsonShape::ObjectArray(*fields),
        _ => JsonShape::Any,
    }
}

fn normalize(bytes: &[u8], shapes: &[FieldShape]) -> Result<Vec<u8>, InputError> {
    let mut root = document_fields(bytes).map_err(|_| INVALID)?.map(|fields| {
        fields
            .into_iter()
            .map(|(name, raw)| (name, raw.to_owned()))
            .collect::<HashMap<_, _>>()
    });
    if let Some(root) = &mut root {
        for (name, shape) in shapes {
            if let Some(raw) = root.get_mut(*name).filter(|raw| raw.get() != "null") {
                let decoded = match shape {
                    Shape::List(fields) => Value::Array(
                        decode_list(raw, |item| fields.decode(item)).map_err(|_| INVALID)?,
                    ),
                    Shape::Object(fields) => fields.decode(raw).map_err(|_| INVALID)?,
                    Shape::Integer if raw.get() == "-0" => Value::from(0),
                    Shape::Integer => continue,
                    Shape::TextMap => {
                        let fields: HashMap<String, Option<String>> =
                            decode_member(raw).map_err(|_| INVALID)?;
                        Value::Object(
                            fields
                                .into_iter()
                                .map(|(name, value)| {
                                    (name, Value::String(value.unwrap_or_default()))
                                })
                                .collect(),
                        )
                    }
                };
                *raw = serde_json::value::to_raw_value(&decoded).map_err(|_| INVALID)?;
            }
        }
    }
    serde_json::to_vec(&root).map_err(|_| INVALID)
}

fn set_field(
    output: &mut Map<String, Value>,
    name: &str,
    kind: Field,
    raw: &RawValue,
) -> Result<(), ()> {
    if raw.get() == "null" {
        output.remove(name);
        return Ok(());
    }
    let value = match kind {
        Field::Text => Value::String(decode_member(raw)?),
        Field::Bool => Value::Bool(decode_member(raw)?),
        Field::Integer => Value::from(decode_integer(raw)?),
        Field::TextList => Value::Array(
            decode_strings(raw)?
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    };
    output.insert(name.to_owned(), value);
    Ok(())
}
