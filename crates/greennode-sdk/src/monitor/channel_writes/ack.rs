use super::super::mutation::{Mutation, Reply, WriteError};
use super::super::privacy::{check_budget, collect_received};
use super::super::response_times::safe_time;
use super::{Channel, SEND, SendChannelOtpOutput};
use crate::model::wire::Field;
use crate::wire::product::evidence::Evidence;
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Secret};
use serde::Deserialize;
use time::OffsetDateTime;

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(default, rename_all = "camelCase")]
pub(super) struct CreateFields {
    id: Option<Field<String>>,
    name: Option<Field<String>>,
    #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
    address: Option<Field<String>>,
    #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
    header: Option<Field<String>>,
    created_date: Option<Field<String>>,
}

pub(super) const CREATED: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "address",
        shape: Shape::Any,
    },
    ShapeField {
        name: "header",
        shape: Shape::Any,
    },
    ShapeField {
        name: "createdDate",
        shape: Shape::Any,
    },
]);

impl CreateFields {
    pub(super) fn into_channel(self) -> Channel {
        let header = self.header.map(|value| value.0).unwrap_or_default();
        Channel {
            id: self.id.map(|value| value.0).unwrap_or_default(),
            name: self.name.map(|value| value.0).unwrap_or_default(),
            address: self.address.map(|value| value.0).unwrap_or_default(),
            headers: super::super::channels::decoded_headers(&header),
            raw_header: header,
            created_date: self.created_date.map(|value| value.0).unwrap_or_default(),
            ..Channel::default()
        }
    }
}

const CODE: Shape<'static> = Shape::Object(&[ShapeField {
    name: "code",
    shape: Shape::Any,
}]);
const CHALLENGE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "ref",
        shape: Shape::Any,
    },
    ShapeField {
        name: "expiredAt",
        shape: Shape::Any,
    },
]);

pub(super) fn challenge(
    reply: &Reply,
    evidence: &Evidence,
    privacy: &Evidence,
) -> Result<SendChannelOtpOutput, Error> {
    #[derive(Deserialize)]
    #[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
    struct ChallengeReply {
        #[serde(rename = "ref", default)]
        #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
        reference: Option<String>,
        #[serde(rename = "expiredAt", default)]
        expired: Option<Field<f64>>,
    }
    let receipt = reply.clean_receipt();
    let ChallengeReply { reference, expired } = reply.decode(&SEND, &CHALLENGE, evidence)?;
    let mut issued = Evidence::new();
    if let Some(reference) = &reference {
        collect_received(|| {
            issued.add_diagnostic_redaction(&Secret::new(reference.as_str()), true);
            check_budget()
        })
        .map_err(|error| error.into_error(SEND.id, evidence))?;
    }
    let reference = reference.filter(|value| !value.is_empty()).ok_or_else(|| {
        SEND.error(
            Some(reply.status),
            "",
            "send otp response had no ref",
            evidence,
        )
    })?;
    let millis = expired.map_or(0.0, |field| field.0);
    let invalid = || SEND.invalid(reply.status, evidence);
    let time = OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis as i64) * 1_000_000)
        .map_err(|_| invalid())?;
    if evidence.id_reflects(&reference)
        || privacy.id_reflects(&reference)
        || ![evidence, privacy, &issued]
            .into_iter()
            .all(|evidence| safe_time(time, evidence))
    {
        return Err(invalid());
    }
    receipt
        .ok_or_else(invalid)?
        .bind_secret_id(&Secret::new(reference.as_str()))
        .map_err(|error| *error)?
        .recheck(evidence)
        .map_err(|error| *error)?;
    Ok(SendChannelOtpOutput {
        r#ref: reference,
        expires_at: time,
    })
}

pub(super) fn validation(
    reply: &Reply,
    mutation: &Mutation,
    evidence: &Evidence,
    privacy: &mut Evidence,
) -> Result<(Secret, crate::wire::product::guard::SourceSet), Error> {
    #[derive(Deserialize)]
    #[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
    struct Validation {
        #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
        code: Option<String>,
    }
    let receipt = reply.clean_receipt();
    let Validation { code } = reply.decode(mutation, &CODE, evidence)?;
    let code = code.map(Secret::new);
    if let Some(code) = &code {
        collect_received(|| {
            privacy.add_received_redaction(code);
            check_budget()
        })
        .map_err(|error| error.into_error(mutation.id, evidence))?;
    }
    let code = code
        .filter(|value| !value.expose_secret().is_empty())
        .ok_or_else(|| Error::new(ErrorClass::Api).with_outer_detail(WriteError::OtpRejected))?;
    let invalid = || mutation.invalid(reply.status, evidence);
    if evidence.text_reflects(code.expose_secret()) {
        return Err(invalid());
    }
    let id = receipt
        .ok_or_else(invalid)?
        .bind_secret_id(&code)
        .map_err(|error| *error)?;
    id.recheck(evidence).map_err(|error| *error)?;
    Ok((code, id.sources()))
}
