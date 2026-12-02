use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, value::RawValue};

use super::super::{
    Policy, PolicySummary,
    wire::{self, Wire},
};
use crate::wire::strict_json::{Shape, ShapeField};

#[derive(Default, Serialize)]
pub(super) struct AttachmentId {
    pub(super) id: String,
}

impl Wire for AttachmentId {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        String::decode(raw).map(|id| Self { id })
    }

    fn scan_operands(&self, scan: &crate::wire::product::output::FieldScan<'_>, _: bool) -> bool {
        self.id.scan_operands(scan, true)
    }
}

#[derive(Default, Serialize)]
pub(super) struct AttachmentPage {
    pub(super) data: Option<Vec<PolicySummary>>,
    pub(super) total_items: Option<i64>,
    pub(super) total_pages: Option<i64>,
}

impl AttachmentPage {
    const FIELDS: &[&str] = &["data", "totalItems", "totalPages", "pageNumber", "pageSize"];
}

impl Wire for AttachmentPage {
    const SHAPE: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "data",
            shape: Vec::<PolicySummary>::SHAPE,
        },
        ShapeField {
            name: "totalItems",
            shape: Shape::Any,
        },
        ShapeField {
            name: "totalPages",
            shape: Shape::Any,
        },
    ]);

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let fields = raw_fields(raw)?;
        if fields.keys().any(|key| {
            Self::FIELDS
                .iter()
                .any(|field| *field != key && crate::wire::strict_json::field_matches(field, key))
        }) {
            return Err(serde::de::Error::custom(
                "noncanonical attachment page field",
            ));
        }
        Ok(Self {
            data: decode_field(&fields, "data")?,
            total_items: decode_field(&fields, "totalItems")?,
            total_pages: decode_field(&fields, "totalPages")?,
        })
    }

    fn scan_operands(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.data.scan_operands(scan, identifier)
    }
}

#[derive(Default, Serialize)]
pub(super) struct UserGroup {
    pub(super) id: String,
    pub(super) policies: Option<Vec<String>>,
}

impl Wire for UserGroup {
    const SHAPE: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "id",
            shape: Shape::Any,
        },
        ShapeField {
            name: "policies",
            shape: Vec::<String>::SHAPE,
        },
    ]);

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let fields = raw_fields(raw)?;
        Ok(Self {
            id: decode_field(&fields, "id")?,
            policies: decode_field(&fields, "policies")?,
        })
    }

    fn scan_operands(&self, scan: &crate::wire::product::output::FieldScan<'_>, _: bool) -> bool {
        self.id.scan_operands(scan, true) || self.policies.scan_operands(scan, true)
    }
}

fn decode_field<T: Wire>(
    fields: &BTreeMap<String, &RawValue>,
    name: &str,
) -> Result<T, serde_json::Error> {
    wire::field(fields, name).map_or_else(|| Ok(T::default()), T::decode)
}

fn raw_fields(raw: &RawValue) -> Result<BTreeMap<String, &RawValue>, serde_json::Error> {
    serde_json::from_str::<Option<_>>(raw.get()).map(Option::unwrap_or_default)
}

#[derive(Default, Serialize)]
#[serde(transparent)]
pub(super) struct PolicySnapshot {
    pub(super) policy: Policy,
    #[serde(skip)]
    pub(super) complete: bool,
    #[serde(skip)]
    pub(super) statements: Option<Box<RawValue>>,
}

impl Wire for PolicySnapshot {
    const SHAPE: Shape<'static> = Policy::SHAPE;

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        let fields = raw_fields(raw)?;
        let complete = ["name", "description"]
            .into_iter()
            .all(|field| wire::field(&fields, field).is_some_and(|value| value.get() != "null"));
        Ok(Self {
            policy: Policy::decode(raw)?,
            complete,
            statements: wire::field(&fields, "statements").map(ToOwned::to_owned),
        })
    }

    fn scan_operands(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.policy.scan_operands(scan, identifier)
    }
}

pub(super) fn preservable_statements(raw: &RawValue) -> Option<Value> {
    let statements: Vec<&RawValue> = serde_json::from_str(raw.get()).ok()?;
    for statement in statements {
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(statement.get()).ok()?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "effect" | "actions" | "resources" | "condition"
            )
        }) {
            return None;
        }
    }
    wire::exact_value(raw).ok()
}
