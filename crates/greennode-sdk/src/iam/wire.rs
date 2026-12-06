use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value, value::RawValue};

use crate::error::SafeText;
use crate::wire::product::{
    evidence::Evidence,
    guard::Guarded,
    operation::{Operation, Output},
    output::{FieldScan, PublicOutput},
    response,
    sender::Response,
};
use crate::wire::strict_json::{self, Shape};
use crate::{ApiError, Error};

mod timestamp;

pub(super) const REDACTED: &str = "<redacted>";

pub(super) enum AcknowledgementError {
    Shape,
    Refused(Box<Error>),
}

impl From<serde_json::Error> for AcknowledgementError {
    fn from(_: serde_json::Error) -> Self {
        Self::Shape
    }
}

impl From<Box<Error>> for AcknowledgementError {
    fn from(error: Box<Error>) -> Self {
        Self::Refused(error)
    }
}

pub(super) trait Wire: Default + crate::wire::product::operation::FlowOutput {
    const SHAPE: Shape<'static> = Shape::Any;

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error>;

    fn decode_acknowledgement(
        raw: &RawValue,
        _: crate::wire::product::guard::CleanReceipt<'_>,
    ) -> Result<Self, AcknowledgementError> {
        Ok(Self::decode(raw)?)
    }

    fn issued_only(_: crate::Secret) -> Option<Self> {
        None
    }

    fn validate_source(&self, _: &Operation, _: &Evidence) -> Result<(), Box<Error>> {
        Ok(())
    }

    fn scan_operands(&self, _: &FieldScan<'_>, _: bool) -> bool {
        false
    }
}

pub(super) fn field<'a>(
    fields: &BTreeMap<String, &'a RawValue>,
    name: &str,
) -> Option<&'a RawValue> {
    fields.get(name).copied()
}

pub(super) fn condition(
    raw: &RawValue,
) -> Result<Option<BTreeMap<String, Value>>, serde_json::Error> {
    let fields = Option::<BTreeMap<String, Value>>::decode(raw)?;
    if fields.as_ref().is_some_and(|fields| {
        fields
            .values()
            .any(|value| !value.is_object() && !value.is_null())
    }) {
        return Err(invalid("invalid condition operator"));
    }
    Ok(fields)
}

pub(super) fn condition_output(fields: &Option<BTreeMap<String, Value>>) -> impl Serialize + '_ {
    fields.as_ref().map(|fields| ConditionMap(fields.iter()))
}

struct ConditionMap<I>(I);

impl<'a, I: Clone + ExactSizeIterator<Item = (&'a String, &'a Value)>> Serialize
    for ConditionMap<I>
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0.clone() {
            map.serialize_entry(key, &ConditionValue(value))?;
        }
        map.end()
    }
}

struct ConditionValue<'a>(&'a Value);

impl Serialize for ConditionValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::model::sorted_value::floats(self.0).serialize(serializer)
    }
}

impl Wire for String {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Option<Self>>(raw.get()).map(Option::unwrap_or_default)
    }

    fn scan_operands(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        identifier && self.public_reflects(scan, true)
    }
}

impl Wire for bool {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Option<Self>>(raw.get()).map(Option::unwrap_or_default)
    }
}

impl Wire for i64 {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        match raw.get() {
            "null" | "-0" => Ok(0),
            json => serde_json::from_str(json),
        }
    }

    fn scan_operands(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        identifier && self.public_reflects(scan, true)
    }
}

impl<T: Wire> Wire for Option<T> {
    const SHAPE: Shape<'static> = T::SHAPE;

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        if raw.get() == "null" {
            Ok(None)
        } else {
            T::decode(raw).map(Some)
        }
    }

    fn scan_operands(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.as_ref()
            .is_some_and(|value| value.scan_operands(scan, identifier))
    }
}

impl<T: Wire> Wire for Vec<T> {
    const SHAPE: Shape<'static> = Shape::Array(&T::SHAPE);

    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Option<Vec<&RawValue>>>(raw.get())?
            .unwrap_or_default()
            .into_iter()
            .map(T::decode)
            .collect()
    }

    fn scan_operands(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.iter()
            .any(|value| value.scan_operands(scan, identifier))
    }
}

impl<T: Wire> Wire for BTreeMap<String, T> {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Option<BTreeMap<String, &RawValue>>>(raw.get())?
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| Ok((key, T::decode(value)?)))
            .collect()
    }
}

impl Wire for Value {
    fn decode(raw: &RawValue) -> Result<Self, serde_json::Error> {
        match raw.get().as_bytes().first() {
            Some(b'{') => BTreeMap::<String, Value>::decode(raw)
                .map(|fields| Value::Object(fields.into_iter().collect())),
            Some(b'[') => Vec::decode(raw).map(Value::Array),
            Some(b'-' | b'0'..=b'9') => {
                let number = serde_json::from_str::<f64>(raw.get())?;
                Number::from_f64(number)
                    .map(Value::Number)
                    .ok_or_else(|| invalid("invalid number"))
            }
            _ => serde_json::from_str(raw.get()),
        }
    }
}

pub(super) fn exact_value(
    raw: &RawValue,
    budget: &response::ScanBudget,
) -> Result<Value, serde_json::Error> {
    if !budget.charge(raw.get().len()) {
        return Err(invalid("policy replacement work limit exceeded"));
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())?
            .into_iter()
            .map(|(key, value)| Ok((key, exact_value(value, budget)?)))
            .collect::<Result<_, _>>()
            .map(Value::Object),
        Some(b'[') => serde_json::from_str::<Vec<&RawValue>>(raw.get())?
            .into_iter()
            .map(|value| exact_value(value, budget))
            .collect::<Result<_, _>>()
            .map(Value::Array),
        _ => serde_json::from_str(raw.get()),
    }
}

pub(super) fn epoch(raw: &RawValue) -> Result<i64, serde_json::Error> {
    match raw.get().as_bytes().first() {
        Some(b'"') => {
            let value = String::decode(raw)?;
            if value.is_empty() {
                return Ok(0);
            }
            if let Ok(value) = value.parse() {
                return Ok(value);
            }
            timestamp::parse(&value).ok_or_else(|| invalid("invalid timestamp"))
        }
        Some(b'{') => {
            let fields = serde_json::from_str(raw.get())?;
            strict_json::validate_exact_shape(
                raw.get().as_bytes(),
                &Shape::Object(&[strict_json::ShapeField {
                    name: "$numberLong",
                    shape: Shape::Any,
                }]),
                raw.get().len(),
            )
            .map_err(|_| invalid("invalid timestamp object"))?;
            let value =
                field(&fields, "$numberLong").ok_or_else(|| invalid("missing timestamp"))?;
            String::decode(value)?
                .parse()
                .map_err(|_| invalid("invalid timestamp"))
        }
        _ => i64::decode(raw),
    }
}

pub(super) fn root(raw: &RawValue) -> Result<String, serde_json::Error> {
    match raw.get().as_bytes().first() {
        Some(b'-' | b'0'..=b'9') => Ok(raw.get().to_owned()),
        _ => String::decode(raw),
    }
}

fn invalid(detail: &'static str) -> serde_json::Error {
    serde::de::Error::custom(detail)
}

pub(super) trait Screen {
    fn screen(&mut self, evidence: &Evidence) -> bool;
}

pub(super) trait ScreenId {
    fn screen_id(&mut self, evidence: &Evidence) -> bool;
}

impl ScreenId for String {
    fn screen_id(&mut self, evidence: &Evidence) -> bool {
        if evidence.id_reflects(self) {
            *self = REDACTED.to_owned();
        }
        false
    }
}

impl ScreenId for i64 {
    fn screen_id(&mut self, evidence: &Evidence) -> bool {
        if evidence.id_reflects(&self.to_string()) {
            *self = 0;
            return true;
        }
        self.screen(evidence)
    }
}

impl ScreenId for Vec<String> {
    fn screen_id(&mut self, evidence: &Evidence) -> bool {
        for id in self {
            id.screen_id(evidence);
        }
        false
    }
}

impl Screen for String {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        if evidence.text_reflects(self) {
            *self = REDACTED.to_owned();
        }
        false
    }
}

impl Screen for i64 {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        if evidence.output_reflects(&Value::from(*self)) {
            *self = 0;
            return true;
        }
        false
    }
}

impl Screen for bool {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        if evidence.output_reflects(&Value::Bool(*self)) {
            *self = false;
            return true;
        }
        false
    }
}

impl<T: Screen> Screen for Option<T> {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        let reflected = match self {
            Some(value) => value.screen(evidence),
            None => evidence.output_reflects(&Value::Null),
        };
        if reflected {
            *self = None;
        }
        reflected
    }
}

impl<T: Screen> Screen for Vec<T> {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        for value in self {
            value.screen(evidence);
        }
        false
    }
}

impl Screen for Value {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        evidence.redact(self);
        false
    }
}

impl<T: Screen> Screen for BTreeMap<String, T> {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        self.retain(|key, value| !evidence.text_reflects(key) && !value.screen(evidence));
        false
    }
}

#[derive(Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct Body<T>(pub(super) T);

impl<'de, T: Wire> Deserialize<'de> for Body<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::decode(<&RawValue>::deserialize(d)?)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize)]
#[serde(transparent)]
struct SourceBody<T>(T);

impl<T: Wire> std::fmt::Debug for SourceBody<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SourceBody")
    }
}

impl<T: Wire> PublicOutput for SourceBody<T> {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.0.scan_operands(scan, identifier)
    }
}

pub(super) fn decode_source<T: Wire + Serialize>(
    operation: &Operation,
    response: &Response,
    evidence: &Evidence,
) -> Result<Guarded<T>, Box<Error>> {
    classify_body(operation, response)?;
    response
        .decode_source(evidence, |raw_body| {
            let body = crate::model::wire::go_json(raw_body);
            let raw = serde_json::from_str::<&RawValue>(&body).map_err(|_| {
                Box::new(decode_error(operation, super::DecodeError::MalformedJson))
            })?;
            if strict_json::FieldNames::Canonical.has_case_variant(body.as_bytes(), &T::SHAPE) {
                return Err(Box::new(
                    crate::wire::product::operation::unsafe_guard_response(operation.id),
                ));
            }
            let invalid = || Box::new(decode_error(operation, super::DecodeError::InvalidShape));
            strict_json::validate_exact_shape(body.as_bytes(), &T::SHAPE, body.len())
                .map_err(|_| invalid())?;
            let value = T::decode(raw).map_err(|_| invalid())?;
            value.validate_source(operation, evidence)?;
            Ok(SourceBody(value))
        })?
        .try_map(evidence, |SourceBody(value)| Ok(value))
}

fn classify_body(operation: &Operation, response: &Response) -> Result<(), Box<Error>> {
    let account = account_label(operation.id).is_some();
    let private = operation.sensitive && operation.id != "iam.GetUser";
    response
        .classify(
            operation.id,
            operation.success,
            (true, account || private, operation.retry),
            false,
        )
        .map_err(|error| {
            Box::new(error.with_outer_detail(ObservedResponse::from_status(response.status)))
        })
}

impl<T: Wire> Output for Body<T> {
    const SCHEMA: Shape<'static> = T::SHAPE;

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        classify_body(operation, response)?;
        if operation.no_output || (response.empty_body() && operation.allow_empty) {
            return Ok(Self::default());
        }
        let error = |detail| Box::new(decode_error(operation, detail));
        if response.clean_receipt().is_none()
            && let Some(issued) = response.private_issuance().and_then(T::issued_only)
        {
            return Ok(Self(issued));
        }
        if response.malformed_json() {
            return Err(error(super::DecodeError::MalformedJson));
        }
        response.decode_projection(|raw_body| {
            let body = crate::model::wire::go_json(raw_body);
            let raw = serde_json::from_str::<&RawValue>(&body)
                .map_err(|_| error(super::DecodeError::MalformedJson))?;
            strict_json::validate_exact_shape(body.as_bytes(), &Self::SCHEMA, body.len())
                .map_err(|_| error(super::DecodeError::InvalidShape))?;
            let value = match response.clean_receipt() {
                Some(receipt)
                    if matches!(
                        operation.class,
                        crate::wire::product::redirect::Classification::Write
                    ) =>
                {
                    T::decode_acknowledgement(raw, receipt)
                }
                _ => T::decode(raw).map_err(AcknowledgementError::from),
            }
            .map_err(|failure| match failure {
                AcknowledgementError::Shape => error(super::DecodeError::InvalidShape),
                AcknowledgementError::Refused(refusal) => refusal,
            })?;
            Ok(Self(value))
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(super) enum ObservedResponse {
    ClientRejection,
    NoContent,
    Other,
}

impl crate::error::DetailValue for ObservedResponse {}

impl ObservedResponse {
    pub(super) fn from_status(status: http::StatusCode) -> Self {
        if status.is_client_error() {
            Self::ClientRejection
        } else if status == http::StatusCode::NO_CONTENT {
            Self::NoContent
        } else {
            Self::Other
        }
    }

    pub(super) fn status(error: &Error) -> Option<http::StatusCode> {
        http::StatusCode::from_u16(error.api_error()?.observed_status()?).ok()
    }
}

pub(super) fn private_status_error(
    operation: &Operation,
    error: Error,
    evidence: &Evidence,
) -> Error {
    if !operation.sensitive
        || operation.id == "iam.GetUser"
        || account_label(operation.id).is_some()
    {
        return error;
    }
    let Some(api) = error
        .api_error()
        .filter(|api| api.is_for_operation(operation.id))
    else {
        return error;
    };
    let Some(status) =
        ObservedResponse::status(&error).filter(|status| !operation.success.contains(status))
    else {
        return error;
    };
    const MESSAGE: &str = "IAM user request failed; response withheld";
    let label = match operation.template {
        "accounts-api/v1/auth/userinfo" => Some("caller identity"),
        "policies-api/v1/actions" => Some("action list"),
        "policies-api/v1/policies/{}" => Some("policy"),
        "policies-api/v1/user-attachments/service-accounts/{}/policies"
        | "policies-api/v1/user-attachments/iam-users/{}/policies" => Some("policy attachments"),
        "policies-api/v1/user-attachments/iam-users/{}/groups" => Some("attachment array"),
        _ => None,
    };
    let message = label.map_or_else(
        || MESSAGE.to_owned(),
        |label| {
            let id = operation.id;
            format!(
                "{id}: read {label}: {id}: {MESSAGE} (status {})",
                status.as_u16()
            )
        },
    );
    let api = ApiError::new(
        operation.id,
        Some(status.as_u16()),
        SafeText::new("", &[]),
        SafeText::new(&message, &[]),
        api.retryable(),
    );
    let api = if label.is_some() {
        api.with_formatted_message()
    } else {
        api
    };
    Error::from_api(api)
        .with_cause(error)
        .screen_api(&|value| response::reflects_credential_forms(value, evidence.credentials()))
        .with_outer_detail(ObservedResponse::from_status(status))
}

fn account_label(operation: &str) -> Option<&'static str> {
    match operation {
        "iam.GetServiceAccount" => Some("service account"),
        "iam.ListServiceAccounts" => Some("service accounts"),
        _ => None,
    }
}

pub(super) fn account_error(id: &'static str, error: Error) -> Error {
    let Some((label, api)) = account_label(id).zip(error.api_error()) else {
        return error;
    };
    if api.is_for_operation(id)
        && let Some(status) = api.observed_status()
    {
        let message = if api.status().is_some() {
            format!(
                "{id}: read {label}: {id}: IAM user request failed; response withheld (status {status})"
            )
        } else {
            "IAM response withheld".to_owned()
        };
        return Error::from_api(
            ApiError::without_fallback(
                id,
                Some(status),
                SafeText::new(api.code(), &[]),
                SafeText::new(&message, &[]),
                api.retryable(),
            )
            .with_formatted_message(),
        )
        .retain_status_visibility(Some(api))
        .retaining_response_mapping(error);
    }
    if error.detail::<ObservedResponse>().is_some() && api.status().is_none() {
        let safe = Error::from_api(ApiError::without_fallback(
            api.operation(),
            None,
            SafeText::new(api.code(), &[]),
            SafeText::new("IAM response withheld", &[]),
            api.retryable(),
        ));
        return Error::new(error.class()).with_cause(safe).with_cause(error);
    }
    if error.is_body_too_large() {
        let message = format!("{id}: read {label}: transport: response body exceeds limit");
        return Error::from_api(ApiError::without_fallback(
            "",
            None,
            SafeText::new("", &[]),
            SafeText::new(&message, &[]),
            false,
        ))
        .with_body_too_large();
    }
    error
}

pub(super) fn guarded_decode_error(operation: &Operation, error: Error) -> Error {
    if error
        .detail::<crate::wire::product::operation::MalformedGuard>()
        .is_some()
        && error
            .http_status()
            .is_some_and(|status| status.is_success())
    {
        decode_error(operation, super::DecodeError::MalformedJson).with_cause(error)
    } else {
        error
    }
}

fn decode_error(operation: &Operation, detail: super::DecodeError) -> Error {
    let id = operation.id;
    let (message, formatted) = if let Some(label) = account_label(id) {
        (
            format!("{id}: read {label}: {id}: response failed to decode; body withheld"),
            true,
        )
    } else if operation.sensitive {
        ("response failed to decode; body withheld".to_owned(), false)
    } else {
        (String::new(), false)
    };
    let mut api = ApiError::without_fallback(
        id,
        None,
        SafeText::new("", &[]),
        SafeText::new(&message, &[]),
        false,
    );
    if message.is_empty() {
        api = api.with_request_cause(SafeText::new("response failed to decode", &[]));
    } else if formatted {
        api = api.with_formatted_message();
    }
    Error::from_api(api).with_detail(detail)
}

#[cfg(test)]
mod condition_order_tests {
    use super::*;

    #[test]
    fn terminal_account_error_keeps_withheld_mapping() {
        let original = Error::from_api(ApiError::without_fallback(
            "iam.GetServiceAccount",
            Some(403),
            SafeText::new("InvalidResponse", &[]),
            SafeText::new("provider detail", &[]),
            false,
        ));
        let error = account_error("iam.GetServiceAccount", original);
        assert_eq!(error.class(), crate::ErrorClass::PermissionDenied);
        let api = error.api_error().unwrap();
        assert_eq!(api.code(), "InvalidResponse");
        assert!(
            api.message()
                .contains("IAM user request failed; response withheld")
        );
    }

    #[test]
    fn nested_condition_objects_serialize_in_sorted_key_order() {
        let mut object = serde_json::Map::new();
        object.insert("z".into(), Value::from(1));
        object.insert("a".into(), Value::from(2));
        assert_eq!(
            serde_json::to_string(&ConditionValue(&Value::Object(object))).unwrap(),
            r#"{"a":2.0,"z":1.0}"#
        );
    }
}
