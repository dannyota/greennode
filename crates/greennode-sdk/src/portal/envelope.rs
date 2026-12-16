use super::UserInfo;
use super::value::{PortalNumber, PortalValue, unredacted_fields};
use crate::error::SafeText;
use crate::wire::product::{
    operation::{self, Operation, Output},
    sender::Response,
};
use crate::wire::strict_json::{Shape, field_matches};
use crate::{ApiError, Error, ErrorClass};
use http::StatusCode;
use serde::{Deserialize, Deserializer, de};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, btree_map};

const ENVELOPES: &[&str] = &["data", "user", "userInfo", "quota"];
pub(super) const MAX_WIRE_CONTAINERS: usize = 127;
const MAX_RETAINED_CONTAINERS: usize = 125;

#[derive(Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct Envelope(pub(super) UserInfo);

impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = <&RawValue>::deserialize(deserializer)?;
        validate_wire_depth(raw.get(), MAX_WIRE_CONTAINERS).map_err(de::Error::custom)?;
        let mut fields = serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())
            .map_err(de::Error::custom)?;
        let mut envelope = None;
        for key in fields.keys() {
            if let Some(name) = ENVELOPES
                .iter()
                .copied()
                .find(|name| field_matches(key, name))
                && (key != name || envelope.replace(name).is_some())
            {
                return Err(de::Error::custom("invalid portal envelope"));
            }
        }
        let fields = if let Some(raw) = envelope.and_then(|name| fields.remove(name)) {
            decode_object(raw).map_err(de::Error::custom)?
        } else {
            decode_fields(fields).map_err(de::Error::custom)?
        };
        Ok(Self(UserInfo { fields }))
    }
}

pub(super) fn validate_wire_depth(text: &str, max_containers: usize) -> Result<(), &'static str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut index = 0usize;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b'"' => {
                index += 1;
                loop {
                    index += crate::go_json::ordinary_string_prefix(&bytes[index..]);
                    match bytes.get(index) {
                        Some(b'"') => break,
                        Some(b'\\') if index + 1 < bytes.len() => index += 2,
                        _ => return Err("invalid portal response"),
                    }
                }
            }
            b'{' | b'[' => {
                depth += 1;
                if depth > max_containers {
                    return Err("portal response nesting limit exceeded");
                }
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1).ok_or("invalid portal response")?;
            }
            _ => {}
        }
        index += 1;
    }
    if depth != 0 {
        return Err("invalid portal response");
    }
    Ok(())
}

pub(super) fn decode_object(raw: &RawValue) -> serde_json::Result<BTreeMap<String, PortalValue>> {
    let fields = serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())?;
    decode_fields(fields)
}

enum DecodeFrame<'a> {
    Object {
        pending: btree_map::IntoIter<String, &'a RawValue>,
        key: Option<String>,
        built: BTreeMap<String, PortalValue>,
    },
    Array {
        pending: std::vec::IntoIter<&'a RawValue>,
        built: Vec<PortalValue>,
    },
}

fn attach(frame: &mut DecodeFrame<'_>, value: PortalValue) -> serde_json::Result<()> {
    match frame {
        DecodeFrame::Object { key, built, .. } => {
            let key = key
                .take()
                .ok_or_else(|| de::Error::custom("missing portal object key"))?;
            built.insert(key, value);
        }
        DecodeFrame::Array { built, .. } => built.push(value),
    }
    Ok(())
}

fn decode_scalar(raw: &RawValue) -> serde_json::Result<PortalValue> {
    match raw.get().as_bytes().first() {
        Some(b'-' | b'0'..=b'9') => Ok(PortalValue::Number(PortalNumber::from_raw(raw))),
        Some(b'"') => serde_json::from_str(raw.get()).map(PortalValue::String),
        Some(b't') if raw.get() == "true" => Ok(PortalValue::Bool(true)),
        Some(b'f') if raw.get() == "false" => Ok(PortalValue::Bool(false)),
        Some(b'n') if raw.get() == "null" => Ok(PortalValue::Null),
        _ => Err(de::Error::custom("invalid portal value")),
    }
}

pub(super) fn decode_fields(
    fields: BTreeMap<String, &RawValue>,
) -> serde_json::Result<BTreeMap<String, PortalValue>> {
    let mut stack = vec![DecodeFrame::Object {
        pending: fields.into_iter(),
        key: None,
        built: BTreeMap::new(),
    }];
    loop {
        let next = match stack.last_mut() {
            Some(DecodeFrame::Object { pending, key, .. }) => match pending.next() {
                Some((name, raw)) => {
                    *key = Some(name);
                    Some(raw)
                }
                None => None,
            },
            Some(DecodeFrame::Array { pending, .. }) => pending.next(),
            None => return Err(de::Error::custom("invalid portal value")),
        };
        if let Some(raw) = next {
            match raw.get().as_bytes().first() {
                Some(b'{') => {
                    if stack.len() >= MAX_RETAINED_CONTAINERS {
                        return Err(de::Error::custom("portal value nesting limit exceeded"));
                    }
                    let fields = serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())?;
                    stack.push(DecodeFrame::Object {
                        pending: fields.into_iter(),
                        key: None,
                        built: BTreeMap::new(),
                    });
                }
                Some(b'[') => {
                    if stack.len() >= MAX_RETAINED_CONTAINERS {
                        return Err(de::Error::custom("portal value nesting limit exceeded"));
                    }
                    let values = serde_json::from_str::<Vec<&RawValue>>(raw.get())?;
                    let built = Vec::with_capacity(values.len());
                    stack.push(DecodeFrame::Array {
                        pending: values.into_iter(),
                        built,
                    });
                }
                _ => {
                    let value = decode_scalar(raw)?;
                    let parent = stack
                        .last_mut()
                        .ok_or_else(|| de::Error::custom("invalid portal value"))?;
                    attach(parent, value)?;
                }
            }
            continue;
        }
        let finished = stack
            .pop()
            .ok_or_else(|| de::Error::custom("invalid portal value"))?;
        match (stack.last_mut(), finished) {
            (None, DecodeFrame::Object { built, .. }) => return Ok(built),
            (Some(parent), DecodeFrame::Object { built, .. }) => {
                attach(parent, PortalValue::Object(built))?;
            }
            (Some(parent), DecodeFrame::Array { built, .. }) => {
                attach(parent, PortalValue::Array(built))?;
            }
            (None, DecodeFrame::Array { .. }) => {
                return Err(de::Error::custom("invalid portal value"));
            }
        }
    }
}

impl Output for Envelope {
    const SCHEMA: Shape<'static> = Shape::Object(&[]);

    fn reflected_response(operation: &Operation, response: &Response) -> Box<Error> {
        Box::new(invalid_response(operation, response))
    }

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        if response.status != StatusCode::OK
            || (!response.empty_body() && response.malformed_json())
        {
            return operation::decode_response(operation, response);
        }
        let output: Self = operation::decode_response(operation, response)
            .map_err(|_| Box::new(invalid_response(operation, response)))?;
        let evidence =
            crate::wire::product::evidence::Evidence::from_credentials(&response.credentials);
        if evidence.serialized_output_reflects(&unredacted_fields(&output.0.fields)) {
            return Err(Box::new(invalid_response(operation, response)));
        }
        Ok(output)
    }
}

pub(super) fn invalid_response(operation: &Operation, response: &Response) -> Error {
    Error::from_api(ApiError::without_fallback(
        operation.id,
        Some(response.status.as_u16()),
        SafeText::new("InvalidResponse", &[]),
        SafeText::new("invalid portal response; body withheld", &[]),
        false,
    ))
}

pub(super) fn withheld(operation: &Operation, error: Error) -> Error {
    let api = error.api_error();
    if error.has_class(ErrorClass::InvalidConfig)
        || error.has_class(ErrorClass::InvalidInput)
        || api.is_some_and(ApiError::is_invalid_response)
    {
        return error;
    }
    let status = api.and_then(ApiError::status);
    let retryable = api.is_some_and(ApiError::retryable);
    Error::from_api(ApiError::new(
        operation.id,
        status,
        SafeText::new("", &[]),
        SafeText::new("portal response withheld", &[]),
        retryable,
    ))
    .with_cause(error)
}
