use std::collections::HashMap;

use serde_json::{Map, Value, value::RawValue};

use crate::cli::input::{
    InputError, JsonChecks, JsonNormalization, NestedField, decode_integer, decode_list,
    decode_member, decode_struct,
};

const INVALID: InputError = InputError("--cli-input-json: invalid nested Monitor input");

enum Field {
    Text,
    Bool,
    Integer,
    TextList,
}

type ObjectFields = &'static [NestedField<Map<String, Value>>];

macro_rules! field {
    ($name:literal, TextList) => {
        NestedField::collection($name, |output, raw| {
            set_field(output, $name, Field::TextList, raw)
        })
    };
    ($name:literal, $kind:ident) => {
        NestedField::scalar($name, |output, raw| {
            set_field(output, $name, Field::$kind, raw)
        })
    };
}

const HEADERS: ObjectFields = &[field!("Key", Text), field!("Value", Text)];
const ASSERTIONS: ObjectFields = &[
    field!("type", Text),
    field!("operator", Text),
    field!("target", Text),
];
const NOTIFICATIONS: ObjectFields = &[
    field!("In-alarm", TextList),
    field!("Up", TextList),
    field!("Undetermined", TextList),
];
const RESEND: ObjectFields = &[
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

pub(super) const CHECK: JsonChecks = checks(|bytes| {
    normalize(
        bytes,
        &[
            ("Assertions", Shape::List(ASSERTIONS)),
            ("Notifications", Shape::Object(NOTIFICATIONS)),
            ("Headers", Shape::TextMap),
            ("Query", Shape::TextMap),
            ("Timeout", Shape::Integer),
            ("TestFrequency", Shape::Integer),
            ("Tests", Shape::Integer),
            ("FailedLocations", Shape::Integer),
        ],
    )
});
pub(super) const CHANNEL: JsonChecks =
    checks(|bytes| normalize(bytes, &[("Headers", Shape::List(HEADERS))]));
pub(super) const ALARM: JsonChecks = checks(|bytes| {
    normalize(
        bytes,
        &[
            ("Resend", Shape::Object(RESEND)),
            ("TimeFrame", Shape::Integer),
        ],
    )
});

const fn checks(normalize: JsonNormalization) -> JsonChecks {
    JsonChecks {
        validate: |_| Ok(()),
        read_error: |error| error,
        normalize: Some(normalize),
    }
}

type FieldShape = (&'static str, Shape);

fn normalize(bytes: &[u8], shapes: &[FieldShape]) -> Result<Vec<u8>, InputError> {
    let mut root: Option<HashMap<String, Box<RawValue>>> =
        serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if let Some(root) = &mut root {
        for (name, shape) in shapes {
            if let Some(raw) = root.get_mut(*name).filter(|raw| raw.get() != "null") {
                let decoded = match shape {
                    Shape::List(fields) => Value::Array(
                        decode_list(raw, |item| object(item, fields)).map_err(|_| INVALID)?,
                    ),
                    Shape::Object(fields) => object(raw, fields).map_err(|_| INVALID)?,
                    Shape::Integer if raw.get() == "-0" => Value::from(0),
                    Shape::Integer => continue,
                    Shape::TextMap => {
                        let fields: HashMap<String, Option<String>> =
                            serde_json::from_str(raw.get()).map_err(|_| INVALID)?;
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

fn object(raw: &RawValue, fields: ObjectFields) -> Result<Value, ()> {
    if raw.get() == "null" {
        return Ok(Value::Object(Map::new()));
    }
    decode_struct(raw, Map::new(), fields).map(Value::Object)
}

fn set_field(
    output: &mut Map<String, Value>,
    name: &str,
    kind: Field,
    raw: &RawValue,
) -> Result<(), ()> {
    if raw.get() == "null" {
        if matches!(kind, Field::TextList) {
            output.remove(name);
        }
        return Ok(());
    }
    let value = match kind {
        Field::Text => Value::String(decode_member(raw)?),
        Field::Bool => Value::Bool(decode_member(raw)?),
        Field::Integer => Value::from(decode_integer(raw)?),
        Field::TextList => Value::Array(
            decode_member::<Vec<Option<String>>>(raw)?
                .into_iter()
                .map(|value| Value::String(value.unwrap_or_default()))
                .collect(),
        ),
    };
    output.insert(name.to_owned(), value);
    Ok(())
}
