use super::{Error, RawValue, Scalar};
use serde::{Deserialize, Deserializer};
use std::{borrow::Cow, cmp::Ordering, collections::BTreeMap};
use zeroize::Zeroizing;

pub(super) fn wipe_cow(input: Cow<'_, str>) -> Zeroizing<String> {
    Zeroizing::new(input.into_owned())
}

fn shrink_slot(slot: &mut String, length: usize) {
    let tail = Zeroizing::new(slot.split_off(length));
    slot.extend(std::iter::repeat_n('\0', tail.len()));
    slot.truncate(length);
}

pub(super) fn check_json(
    raw: &RawValue,
    slot: &mut String,
    check: &impl Fn(&str, Scalar<'_>) -> Result<(), Box<Error>>,
    depth: usize,
) -> Result<(), Box<Error>> {
    use std::fmt::Write;
    assert!(depth < 128, "flow check request nesting limit exceeded");
    let before = slot.len();
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            for (key, child) in object(raw) {
                slot.push('/');
                for ch in key.0.chars() {
                    match ch {
                        '~' => slot.push_str("~0"),
                        '/' => slot.push_str("~1"),
                        _ => slot.push(ch),
                    }
                }
                check_json(child, slot, check, depth + 1)?;
                shrink_slot(slot, before);
            }
        }
        Some(b'[') => {
            for (index, child) in array(raw).into_iter().enumerate() {
                write!(slot, "/{index}").expect("string write is infallible");
                check_json(child, slot, check, depth + 1)?;
                shrink_slot(slot, before);
            }
        }
        _ => scalar(raw, |value| check(slot, value))?,
    }
    Ok(())
}

pub(super) struct Key(pub(super) Zeroizing<String>);

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Self(Zeroizing::new(text)))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.as_str().cmp(other.0.as_str())
    }
}

pub(super) fn object(raw: &RawValue) -> BTreeMap<Key, &RawValue> {
    serde_json::from_str(raw.get()).unwrap_or_else(|_| panic!("invalid flow check object"))
}

pub(super) fn secret_channel_address(operation: &str, entries: &BTreeMap<Key, &RawValue>) -> bool {
    use crate::wire::strict_json::field_matches;
    operation.starts_with("monitor.")
        && entries
            .keys()
            .any(|name| field_matches("MetricMappingID", &name.0))
        && entries.keys().any(|name| field_matches("Address", &name.0))
        && !entries.iter().any(|(name, value)| {
            field_matches("Type", &name.0)
                && serde_json::from_str::<&str>(value.get())
                    .is_ok_and(|kind| matches!(kind, "Email" | "SMS" | "Telegram"))
        })
}

pub(super) fn array(raw: &RawValue) -> Vec<&RawValue> {
    serde_json::from_str(raw.get()).unwrap_or_else(|_| panic!("invalid flow check array"))
}

pub(super) fn scalar<E>(
    raw: &RawValue,
    check: impl FnOnce(Scalar<'_>) -> Result<(), E>,
) -> Result<(), E> {
    let value = raw.get();
    match value.as_bytes().first() {
        Some(b'"') => {
            let text = Zeroizing::new(
                serde_json::from_str::<String>(value)
                    .unwrap_or_else(|_| panic!("invalid flow check string")),
            );
            check(Scalar::Text(&text))
        }
        Some(b'-' | b'0'..=b'9') => check(Scalar::Number(value)),
        Some(b't' | b'f') => check(Scalar::Boolean(value)),
        _ => Ok(()),
    }
}
