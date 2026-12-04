use serde::Deserialize;
use serde_json::value::RawValue;

use crate::Error;
use crate::monitor::mutation::{Mutation, Reply};
use crate::wire::product::{
    evidence::Evidence,
    guard::{CachedSources, ReceiptClass},
    options::PathIds,
};
use crate::wire::strict_json::{Shape, ShapeField};

use super::super::super::wire::Object;

#[derive(Clone, Default)]
pub(in crate::monitor::quota::writes) enum OrderReference {
    #[default]
    Missing,
    Acknowledged(crate::wire::product::guard::DetachedAcknowledgement),
}

pub(in crate::monitor::quota::writes) struct DecodedOrder {
    pub(in crate::monitor::quota::writes) order_id: OrderReference,
    pub(in crate::monitor::quota::writes) payment_pending: bool,
    pub(in crate::monitor::quota::writes) sources: CachedSources,
}

pub(in crate::monitor::quota::writes) fn decode_order(
    reply: &Reply,
    mutation: &Mutation,
    evidence: &Evidence,
    redirect: &str,
    allow_empty: bool,
) -> Result<DecodedOrder, Error> {
    const SHAPE: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "orderId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "paymentUrl",
            shape: Shape::Any,
        },
    ]);
    #[derive(Deserialize)]
    struct Ack {
        #[serde(rename = "orderId")]
        id: Option<String>,
        #[serde(rename = "paymentUrl")]
        payment: Option<String>,
    }
    let coded: Box<RawValue> = reply.decode(mutation, &Shape::Any, evidence)?;
    let raw = coded.get();
    let (id, payment_pending) = if allow_empty && raw == "null" {
        (String::new(), false)
    } else {
        crate::wire::strict_json::validate_canonical_shape(raw.as_bytes(), &SHAPE, raw.len())
            .map_err(|_| mutation.invalid(reply.status, evidence))?;
        let object = Object::of(&coded).ok_or_else(|| mutation.invalid(reply.status, evidence))?;
        if !allow_empty
            && (object.required("orderId").is_none() || object.required("paymentUrl").is_none())
        {
            return Err(mutation.invalid(reply.status, evidence));
        }
        let ack: Ack =
            serde_json::from_str(raw).map_err(|_| mutation.invalid(reply.status, evidence))?;
        let id = ack.id.unwrap_or_default();
        if !id.is_empty() && (evidence.id_reflects(&id) || !PathIds::WithUnderscore.allows(&id)) {
            return Err(mutation.invalid(reply.status, evidence));
        }
        let payment_pending = ack
            .payment
            .is_some_and(|payment| !payment.is_empty() && payment != redirect);
        (id, payment_pending)
    };
    let (order_id, sources) = if id.is_empty() {
        let sources = reply
            .clean_receipt()
            .ok_or_else(|| mutation.invalid(reply.status, evidence))?
            .guard_source((), ReceiptClass::Ordinary, evidence)
            .map_err(|error| *error)?
            .sources()
            .map_err(|error| *error)?
            .clone()
            .into_cached()
            .map_err(|error| *error)?;
        (OrderReference::Missing, sources)
    } else {
        let receipt = reply
            .acknowledged_id(&id)?
            .ok_or_else(|| mutation.invalid(reply.status, evidence))?;
        let sources = receipt.sources().into_cached().map_err(|error| *error)?;
        let receipt = receipt
            .detach()
            .ok_or_else(|| mutation.invalid(reply.status, evidence))?;
        (OrderReference::Acknowledged(receipt), sources)
    };
    Ok(DecodedOrder {
        order_id,
        payment_pending,
        sources,
    })
}
pub(in crate::monitor::quota::writes) fn order_display(value: &str, evidence: &Evidence) -> String {
    if evidence.id_reflects(value) {
        "<redacted>".into()
    } else {
        value.into()
    }
}
