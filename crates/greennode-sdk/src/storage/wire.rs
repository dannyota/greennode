mod bucket_proofs;

pub(super) use bucket_proofs::{
    BUCKET_READ, BucketAbsent, BucketObservation, EmptyRead, still_deleting,
};

mod transport;

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::error::SafeText;
use crate::go_text::go_lower_ascii;
use crate::quote::catalog::storage::storage_refusal_class;
use crate::quote::go_marshal::GoMarshal;
use crate::wire::product::{
    absence::CleanRequest,
    evidence::Evidence,
    operation::MalformedGuard,
    response::{ScanBudget, ScanWriter, active_budget, sanitize_error_text, with_budget},
};
use crate::wire::strict_json::{self, Shape, ShapeField, field_matches, validate_exact_shape};
use crate::{ApiError, Error, ErrorClass};

const CAP: usize = 8 << 20;
const OK: &[StatusCode] = &[StatusCode::OK];

#[derive(Clone, Copy)]
pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) sensitive: bool,
    pub(super) list_guard: Option<ListGuard>,
}

#[derive(Clone, Copy)]
pub(super) enum ListGuard {
    Catalog(&'static str),
    Renewal(&'static str),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum BucketRead {
    Output,
    Setting,
}

impl Read {
    pub(super) const fn get(id: &'static str, route: &'static str) -> Self {
        Self {
            id,
            route,
            sensitive: false,
            list_guard: None,
        }
    }

    pub(super) fn decode(
        self,
        normalized: &str,
        guarded: bool,
        evidence: &Evidence,
    ) -> Result<Envelope, Box<Error>> {
        let invalid = || match self.list_guard {
            Some(ListGuard::Renewal(op)) => error(op, "", "project list is malformed", evidence),
            Some(ListGuard::Catalog(op)) => error(
                op,
                "InvalidResponse",
                "invalid list response; body withheld",
                evidence,
            ),
            None if self.sensitive => error(
                self.id,
                "InvalidResponse",
                "invalid key response; body withheld",
                evidence,
            ),
            None => error(
                self.id,
                "InvalidResponse",
                "invalid list response; body withheld",
                evidence,
            ),
        };
        let malformed = || {
            if self.sensitive {
                invalid()
            } else {
                self.empty(evidence)
            }
        };
        let raw =
            serde_json::from_str::<&RawValue>(normalized).map_err(|_| self.empty(evidence))?;
        if raw.get() == "null" {
            return Err(self.empty(evidence));
        }
        let fields: Fields =
            serde_json::from_str(raw.get()).map_err(|_| match self.list_guard {
                Some(ListGuard::Catalog(op)) => {
                    error(op, "", "list has invalid pagination", evidence)
                }
                _ => malformed(),
            })?;
        if matches!(self.list_guard, Some(ListGuard::Renewal(_))) {
            strict_json::validate(normalized.as_bytes(), &[], normalized.len())
                .map_err(|_| invalid())?;
            if ENVELOPE.iter().any(|field| {
                fields
                    .keys()
                    .filter(|key| field_matches(field.name, key))
                    .nth(1)
                    .is_some()
            }) {
                return Err(self.empty(evidence));
            }
        } else {
            validate_exact_shape(
                normalized.as_bytes(),
                &Shape::Object(ENVELOPE),
                normalized.len(),
            )
            .map_err(|_| invalid())?;
        }
        if guarded && has_alias(&fields, ENVELOPE.iter().map(|field| field.name)) {
            return Err(if self.list_guard.is_some() || self.sensitive {
                invalid()
            } else {
                error(
                    self.id,
                    "InvalidResponse",
                    "invalid storage response; body withheld",
                    evidence,
                )
            });
        }
        if let Some(ListGuard::Catalog(op)) = self.list_guard {
            check_pagination(&fields, op, evidence)?;
        }
        if self.sensitive
            && (has_alias(&fields, ["data", "datas"])
                || ["data", "datas"]
                    .into_iter()
                    .all(|name| fields.get(name).is_some_and(|raw| raw.get() != "null")))
        {
            return Err(invalid());
        }
        let mut envelope: Envelope = serde_json::from_str(normalized).map_err(|_| malformed())?;
        envelope.fields = fields;
        if envelope.success.is_none() {
            return Err(self.empty(evidence));
        }
        Ok(envelope)
    }

    fn http_error(self, error: Error, evidence: &Evidence) -> Box<Error> {
        if self.list_guard.is_some()
            && error.http_status() == Some(StatusCode::OK)
            && error.detail::<MalformedGuard>().is_some()
        {
            return self.empty(evidence);
        }
        if !self.sensitive || error.is_body_too_large() {
            return Box::new(evidence.screen_error(error));
        }
        let Some(api) = error.api_error() else {
            return Box::new(evidence.screen_error(error));
        };
        let Some(status) = api.observed_response_status() else {
            return Box::new(evidence.screen_error(error));
        };
        let code = match api.code() {
            code @ ("112"
            | "114"
            | "400"
            | "401"
            | "403"
            | "404"
            | "409"
            | "429"
            | "500"
            | "502"
            | "503"
            | "IAM_PERMISSION_DENIED"
            | "EmptyResponse") => code,
            _ => ApiError::fallback_code(Some(status)),
        };
        let code = SafeText::new(code, &[]);
        let error = error.with_api_diagnostic(code, SafeText::new("key response withheld", &[]));
        Box::new(evidence.screen_error(error))
    }

    fn empty(self, evidence: &Evidence) -> Box<Error> {
        error(
            self.id,
            "EmptyResponse",
            "response body was empty or not a JSON envelope",
            evidence,
        )
    }
}

const ENVELOPE: &[ShapeField<'static>] = &[
    ShapeField {
        name: "success",
        shape: Shape::Any,
    },
    ShapeField {
        name: "code",
        shape: Shape::Any,
    },
    ShapeField {
        name: "errorMsg",
        shape: Shape::Any,
    },
    ShapeField {
        name: "datas",
        shape: Shape::Any,
    },
    ShapeField {
        name: "data",
        shape: Shape::Any,
    },
    ShapeField {
        name: "isNext",
        shape: Shape::Any,
    },
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Envelope {
    success: Option<bool>,
    code: Option<Box<RawValue>>,
    error_msg: Option<String>,
    data: Option<Box<RawValue>>,
    datas: Option<Box<RawValue>>,
    is_next: Option<bool>,
    #[serde(skip)]
    fields: Fields,
    #[serde(skip)]
    clean_request: Option<CleanRequest>,
    #[serde(skip)]
    absence: Option<BucketAbsent>,
}

impl Envelope {
    pub(super) fn fields(&self) -> &Fields {
        &self.fields
    }

    pub(super) fn data(&self) -> Option<&RawValue> {
        self.data.as_deref()
    }

    pub(super) fn list(&self) -> Option<&RawValue> {
        self.datas.as_deref().or(self.data.as_deref())
    }

    pub(super) fn has_next(&self) -> bool {
        self.is_next == Some(true)
    }

    pub(super) fn complete(&self, op: &'static str, evidence: &Evidence) -> Result<(), Box<Error>> {
        let fail = |message| error(op, "", message, evidence);
        if self.is_next == Some(true) {
            return Err(fail("list is incomplete (isNext)"));
        }
        if self.fields.contains_key("data") && self.fields.contains_key("datas") {
            return Err(fail("list has conflicting envelopes"));
        }
        if (self.fields.contains_key("data") || self.fields.contains_key("datas"))
            && self.list().is_none_or(|raw| !raw.get().starts_with('['))
        {
            return Err(fail("list is null or malformed"));
        }
        Ok(())
    }

    pub(super) fn screen_key_metadata(&self, evidence: &Evidence) -> bool {
        let decoded = self.code.as_deref().and_then(parse_code);
        key_diagnostics_clean(
            self.code.as_deref(),
            decoded.as_deref(),
            self.error_msg.as_deref(),
            evidence,
        )
    }

    pub(super) fn require_success(
        &self,
        op: &'static str,
        evidence: &Evidence,
    ) -> Result<(), Box<Error>> {
        if self.success == Some(true) {
            return Ok(());
        }
        let code = self
            .code
            .as_deref()
            .and_then(parse_code)
            .unwrap_or_default();
        let class = self
            .clean_request
            .as_ref()
            .and_then(|_| storage_refusal_class(code.parse().ok()));
        let message = self.error_msg.as_deref().unwrap_or_default();
        let sanitized = sanitize_error_text(message, evidence.credentials());
        let text = sanitized.as_str();
        let message = text
            .get(..text.floor_char_boundary(text.len().min(256)))
            .unwrap_or_default();
        let err = bucket_proofs::with_absence(
            error(op, &code, message, evidence),
            self.absence.as_ref(),
            &code,
        );
        Err(match class {
            Some(class) => Box::new(Error::new(class).with_cause(*err)),
            None => err,
        })
    }
}

pub(super) fn key_diagnostics_clean(
    raw_code: Option<&RawValue>,
    decoded_code: Option<&str>,
    message: Option<&str>,
    evidence: &Evidence,
) -> bool {
    let message = message.unwrap_or_default();
    !raw_code.is_some_and(|raw| evidence.text_reflects(raw.get()))
        && !decoded_code.is_some_and(|text| evidence.text_reflects(text))
        && !go_marshal_reflects(&raw_code, evidence)
        && !evidence.text_reflects(message)
        && !go_marshal_reflects(&message, evidence)
}

pub(super) fn go_marshal_reflects(value: &impl Serialize, evidence: &Evidence) -> bool {
    let budget = active_budget().unwrap_or_else(|| ScanBudget::new(0));
    with_budget(&budget, || {
        let mut writer = ScanWriter::new(&budget);
        value
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut writer,
                GoMarshal,
            ))
            .is_err()
            || evidence.peer_bytes_reflect(writer.bytes())
    })
}

type Fields = std::collections::BTreeMap<String, Box<RawValue>>;

fn has_alias<'a>(fields: &Fields, names: impl IntoIterator<Item = &'a str>) -> bool {
    names.into_iter().any(|name| {
        fields
            .keys()
            .any(|key| name != key && field_matches(name, key))
    })
}

fn check_pagination(
    fields: &Fields,
    op: &'static str,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    let fail = |message| error(op, "", message, evidence);
    for (key, raw) in fields {
        if [
            "page",
            "paging",
            "pagination",
            "pagesize",
            "totalpage",
            "totalpages",
            "totalitem",
            "total",
            "next",
            "nextpage",
            "hasmore",
            "continuationtoken",
        ]
        .into_iter()
        .any(|name| key.chars().map(go_lower_ascii).eq(name.bytes().map(Some)))
        {
            return Err(fail("list has unsupported pagination"));
        }
        if field_matches("isNext", key)
            && (key != "isNext" || !matches!(raw.get(), "true" | "false"))
        {
            return Err(fail("list has invalid pagination"));
        }
    }
    Ok(())
}

fn parse_code(raw: &RawValue) -> Option<String> {
    let text = raw.get();
    match text.as_bytes().first() {
        Some(b'"') => serde_json::from_str(text).ok(),
        Some(b'-' | b'0'..=b'9') => Some(text.to_owned()),
        _ => None,
    }
}

pub(super) fn is_empty_response(error: &Error) -> bool {
    error.api_error().is_some_and(|api| {
        api.code() == "EmptyResponse"
            && api
                .observed_status()
                .is_some_and(|status| (200..300).contains(&status))
    })
}

pub(super) fn error(
    op: &'static str,
    code: &str,
    message: &str,
    evidence: &Evidence,
) -> Box<Error> {
    let safe = |text| sanitize_error_text(text, evidence.credentials());
    let api = ApiError::without_fallback(op, Some(200), safe(code), safe(message), false);
    Box::new(Error::from_api(api).screen_api(&|value| evidence.text_reflects(value)))
}

pub(super) fn invalid_input_with_evidence(message: &str, evidence: &Evidence) -> Box<Error> {
    Box::new((*invalid_input(message)).screen_api(&|value| evidence.text_reflects(value)))
}

pub(super) fn invalid_input(message: &str) -> Box<Error> {
    Box::new(
        Error::new(ErrorClass::InvalidInput).with_cause(Error::from_api(
            ApiError::without_fallback(
                "",
                None,
                SafeText::new("InvalidUsage", &[]),
                SafeText::new(&format!("greennode: invalid input: {message}"), &[]),
                false,
            ),
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_error_screens_discovered_credentials() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&crate::Secret::new("storage.ListProjects"));
        let result =
            invalid_input_with_evidence("storage.ListProjects: unknown vStorage region", &evidence);
        assert!(
            !result
                .api_error()
                .unwrap()
                .message()
                .contains("storage.ListProjects")
        );
    }

    #[test]
    fn signin_error_screens_entire_chain() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&crate::Secret::new("401"));
        evidence.add_secret(&crate::Secret::new("storage.ListRegions"));
        let api = ApiError::without_fallback(
            "storage.ListRegions",
            Some(401),
            SafeText::new("", &[]),
            SafeText::new("", &[]),
            false,
        );
        let source = Error::new(ErrorClass::Auth)
            .with_service_login(crate::ServiceAccountLoginError::new(
                "login failed",
                Some(401),
            ))
            .with_cause(Error::from_api(api));
        let result = Read::get("storage.ListRegions", "").http_error(source, &evidence);
        assert_eq!(result.api_error().unwrap().status(), None);
        assert!(result.api_error().unwrap().operation().is_empty());
        assert_eq!(result.service_account_login_error().unwrap().status(), None);
    }

    #[test]
    fn missing_provider_message_stays_empty() {
        let envelope: Envelope = serde_json::from_str(r#"{"success":false,"code":"400"}"#).unwrap();
        let error = envelope
            .require_success("storage.ListRegions", &Evidence::new())
            .unwrap_err();
        assert!(error.api_error().unwrap().message().is_empty());
    }
}
