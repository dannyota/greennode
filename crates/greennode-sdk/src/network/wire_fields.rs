use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::Error;
use crate::model::wire::Field;
use crate::wire::product::{
    evidence::Evidence,
    guard::{CleanReceipt, Guarded, ReceiptClass, SourceSet},
    output::{FieldScan, PublicOutput},
    sender::Response,
};
use crate::wire::strict_json::{self, field_matches};

use super::wire::PAGING;

#[derive(Deserialize)]
#[serde(transparent)]
pub(super) struct Fields<'a>(#[serde(borrow)] BTreeMap<String, &'a RawValue>);

impl<'a> Fields<'a> {
    pub(super) fn decode(text: &'a str) -> Result<Self, ()> {
        strict_json::validate(text.as_bytes(), &[], text.len()).map_err(|_| ())?;
        serde_json::from_str(text).map_err(|_| ())
    }

    pub(super) fn raw(&self, name: &str) -> Result<Option<&'a RawValue>, ()> {
        if self
            .0
            .keys()
            .any(|key| key != name && field_matches(key, name))
        {
            return Err(());
        }
        Ok(self.0.get(name).copied())
    }

    pub(super) fn check_ack_paging(&self) -> Result<(), ()> {
        for key in ["page", "size", "total", "totalPage"] {
            self.optional::<crate::model::wire::Field<Option<i64>>>(key)?;
        }
        self.raw("data")?;
        Ok(())
    }

    pub(super) fn output_raw(&self, name: &str) -> Result<Option<&'a RawValue>, ()> {
        let variants = self
            .0
            .keys()
            .filter(|key| key.as_str() != name && field_matches(key, name))
            .count();
        let exact = self.0.get(name).copied();
        if variants > 1 || (variants == 1 && exact.is_some()) {
            return Err(());
        }
        Ok(exact)
    }

    pub(super) fn required<T: Deserialize<'a>>(&self, name: &str) -> Result<T, ()> {
        serde_json::from_str(self.raw(name)?.ok_or(())?.get()).map_err(|_| ())
    }

    pub(super) fn optional<T: Deserialize<'a>>(&self, name: &str) -> Result<Option<T>, ()> {
        self.raw(name)?
            .map(|raw| serde_json::from_str(raw.get()).map_err(|_| ()))
            .transpose()
    }

    pub(super) fn only(&self, names: &[&str]) -> bool {
        self.0.keys().all(|key| names.contains(&key.as_str()))
    }

    pub(super) fn has_any(&self, names: &[&str]) -> bool {
        self.0
            .keys()
            .any(|key| names.iter().any(|name| field_matches(key, name)))
    }

    pub(super) fn bandwidth_incomplete(&self, count: usize) -> bool {
        self.has_any(PAGING)
            || self.has_any(&["nextToken", "cursor", "offset", "limit"])
            || ["total", "totalItem", "totalItems"]
                .into_iter()
                .any(|name| {
                    !self
                        .optional::<Field<Option<i64>>>(name)
                        .is_ok_and(|value| {
                            value.is_none_or(|Field(value)| {
                                value.is_some_and(|value| {
                                    usize::try_from(value).is_ok_and(|value| value <= count)
                                })
                            })
                        })
                })
    }
}

#[derive(Clone, Serialize)]
pub(super) struct SelectedId {
    pub(super) uuid: String,
}

crate::error::debug_record!(SelectedId unit);

impl PublicOutput for SelectedId {
    fn public_reflects(&self, scan: &FieldScan<'_>, _: bool) -> bool {
        self.uuid.public_reflects(scan, true)
    }
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn use_selected_id(
    value: Guarded<SelectedId>,
    sources: &mut SourceSet,
    evidence: &Evidence,
) -> Result<String, Error> {
    sources.extend(value.sources().map_err(|error| *error)?);
    value
        .into_checked(evidence)
        .map(|id| id.uuid)
        .map_err(|error| *error)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn bind_source<T: Serialize + PublicOutput>(
    reply: &Response,
    evidence: &Evidence,
    invalid: impl FnOnce() -> Error,
    decode: impl FnOnce(&[u8]) -> Result<T, Error>,
) -> Result<Guarded<T>, Error> {
    require_clean_receipt(reply, invalid)?;
    let guarded = reply
        .decode_source(evidence, |body| decode(body).map_err(Box::new))
        .map_err(|error| *error)?;
    guarded.recheck(evidence).map_err(|error| *error)?;
    Ok(guarded)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn require_clean_receipt(reply: &Response, invalid: impl FnOnce() -> Error) -> Result<(), Error> {
    if reply.clean_receipt().is_some() {
        return Ok(());
    }
    #[cfg(any(test, feature = "test-support"))]
    reply.discard_flow();
    Err(invalid())
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn check_sources(evidence: &Evidence, sources: &SourceSet) -> Result<(), Error> {
    crate::wire::product::guard::decide_with_sources(evidence, sources, |_| ())
        .map_err(|error| *error)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(in crate::network) fn decode_accepted<T: Serialize>(
    reply: &Response,
    evidence: &Evidence,
    decode: impl FnOnce(&[u8], &Evidence) -> Result<T, Error>,
) -> Result<T, Error> {
    reply
        .decode_accepted_projection(|body| decode(body, evidence).map_err(Box::new))
        .map_err(|error| evidence.screen_error(*error))
}

pub(in crate::network) fn decode_clean_accepted<'a, T: Serialize, E>(
    response: &'a Response,
    missing_receipt: impl FnOnce() -> E,
    decode: impl FnOnce(&[u8]) -> Result<T, E>,
) -> Result<(T, CleanReceipt<'a>), E> {
    let Some(receipt) = response.clean_receipt() else {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        return Err(missing_receipt());
    };
    let value = receipt.decode(|body| {
        let value = decode(body)?;
        #[cfg(any(test, feature = "test-support"))]
        response.record_projection(&value);
        Ok(value)
    })?;
    Ok((value, receipt))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(super) fn bind_price_source<T: Serialize + PublicOutput>(
    reply: &Response,
    evidence: &mut Evidence,
    invalid: impl Fn(&Evidence) -> Error,
    decode: impl FnOnce(&[u8], &Evidence) -> Result<T, Error>,
    authorize: impl FnOnce(&T, &mut Evidence) -> Result<(), Error>,
) -> Result<Guarded<T>, Error> {
    require_clean_receipt(reply, || invalid(evidence))?;
    let value = decode_accepted(reply, evidence, decode)?;
    let receipt = reply.clean_receipt().ok_or_else(|| invalid(evidence))?;
    if evidence.guards_reads() {
        let checkpoint = evidence.guard_checkpoint();
        receipt
            .guard(())
            .and_then(|proof| proof.retain(evidence))
            .map_err(|error| *error)?;
        let result = authorize(&value, evidence);
        evidence.discard_guards_after(checkpoint);
        result?;
    }
    let guarded = reply
        .clean_receipt()
        .ok_or_else(|| invalid(evidence))?
        .guard_source(value, ReceiptClass::Ordinary, evidence)
        .map_err(|error| *error)?;
    guarded.recheck(evidence).map_err(|error| *error)?;
    Ok(guarded)
}
