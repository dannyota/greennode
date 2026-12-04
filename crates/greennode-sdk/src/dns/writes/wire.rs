use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::super::{HostedZone, RecordValue, models::Resource, wire::decode};
use crate::Error;
use crate::wire::product::{
    evidence::Evidence,
    guard::Guarded,
    operation::{Operation, Output, unsafe_guard_response},
    output::{FieldScan, PublicOutput},
    sender::Response,
};
use crate::wire::strict_json::{Shape, ShapeField};

#[derive(Default, Deserialize)]
#[serde(default, bound(deserialize = "T: DeserializeOwned + Default"))]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct Detail<T> {
    pub(super) data: T,
}

impl<T: DeserializeOwned + Resource + Serialize> Output for Detail<Option<T>> {
    const SCHEMA: Shape<'static> = Shape::Object(&[ShapeField {
        name: "data",
        shape: T::SHAPE,
    }]);

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        let decoded: Self = decode(operation, response, true)?;
        #[cfg(any(test, feature = "test-support"))]
        response.record_projection(&decoded.data);
        Ok(decoded)
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct SourceDetail<T> {
    #[serde(skip_deserializing)]
    proof: Option<Guarded<Option<T>>>,
}

impl<T: Default + Serialize + PublicOutput> Output for SourceDetail<T>
where
    Detail<Option<T>>: Output,
{
    const SCHEMA: Shape<'static> = Detail::<Option<T>>::SCHEMA;

    fn decode_response(op: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        response.classify(op.id, op.success, (true, op.sensitive, op.retry), false)?;
        let evidence = Evidence::from_credentials(&response.credentials);
        let proof = response.decode_source(&evidence, |_| {
            decode::<Detail<Option<T>>>(op, response, true).map(|detail| detail.data)
        })?;
        Ok(Self { proof: Some(proof) })
    }
}

impl<T> SourceDetail<T> {
    pub(super) fn into_source(self, op: &'static str) -> Result<Guarded<Option<T>>, Box<Error>> {
        self.proof
            .ok_or_else(|| Box::new(unsafe_guard_response(op)))
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct ZoneSnapshot {
    #[serde(flatten)]
    zone: HostedZone,
    description: Option<String>,
    #[serde(rename = "assocVpcIds")]
    vpc_ids: Option<Vec<Option<String>>>,
}

crate::error::debug_record!(ZoneSnapshot {
    zone,
    description,
    vpc_ids
});

impl PublicOutput for ZoneSnapshot {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.field(&self.zone, identifier, "zone", "zone")
            || scan.field(&self.description, identifier, "description", "description")
            || scan.field(
                &self.vpc_ids,
                identifier,
                "assocVpcIds",
                "associated_vpc_ids",
            )
    }
}

impl ZoneSnapshot {
    pub(super) fn into_zone(mut self) -> (HostedZone, bool) {
        let complete = self.description.is_some() && self.vpc_ids.is_some();
        self.zone.description = self.description.unwrap_or_default();
        self.zone.associated_vpc_ids = self
            .vpc_ids
            .unwrap_or_default()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        (self.zone, complete)
    }
}

impl Output for Detail<Option<ZoneSnapshot>> {
    const SCHEMA: Shape<'static> = Detail::<Option<HostedZone>>::SCHEMA;

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        decode(operation, response, true)
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct Acknowledgement;

impl Output for Acknowledgement {
    const SCHEMA: Shape<'static> = Shape::Any;

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        decode(operation, response, true)
    }
}

#[derive(Serialize)]
pub(super) struct RecordValueBody<'a> {
    value: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weight: Option<i64>,
}

impl<'a> TryFrom<&'a RecordValue> for RecordValueBody<'a> {
    type Error = ();

    fn try_from(input: &'a RecordValue) -> Result<Self, Self::Error> {
        let weight = match input.weight {
            Some(super::super::Field::Value(weight)) => Some(weight),
            Some(super::super::Field::Redacted) => return Err(()),
            None => None,
        };
        Ok(Self {
            value: &input.value,
            location: input.location.as_deref(),
            weight,
        })
    }
}
