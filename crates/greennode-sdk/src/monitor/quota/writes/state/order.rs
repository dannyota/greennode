use serde::Deserialize;
use serde_json::value::RawValue;

use crate::Error;
use crate::monitor::mutation::{Mutation, Reply};
use crate::wire::product::{evidence::Evidence, options::PathIds};
use crate::wire::strict_json::{Shape, ShapeField};

use super::super::super::wire::Object;

#[derive(Clone, Default)]
pub(in crate::monitor::quota::writes) enum OrderReference {
    #[default]
    Missing,
    Acknowledged(crate::wire::product::guard::DetachedAcknowledgement),
}

pub(in crate::monitor::quota::writes) fn decode_order(
    reply: &Reply,
    mutation: &Mutation,
    evidence: &Evidence,
    redirect: &str,
    allow_empty: bool,
) -> Result<(OrderReference, bool), Error> {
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
    if allow_empty && raw == "null" {
        return Ok((OrderReference::Missing, false));
    }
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
    let order_id = if id.is_empty() {
        OrderReference::Missing
    } else {
        let receipt = reply
            .acknowledged_id(&id)?
            .and_then(|receipt| receipt.detach())
            .ok_or_else(|| mutation.invalid(reply.status, evidence))?;
        OrderReference::Acknowledged(receipt)
    };
    Ok((
        order_id,
        ack.payment
            .is_some_and(|payment| !payment.is_empty() && payment != redirect),
    ))
}
pub(in crate::monitor::quota::writes) fn order_display(value: &str, evidence: &Evidence) -> String {
    if evidence.id_reflects(value) {
        "<redacted>".into()
    } else {
        value.into()
    }
}
