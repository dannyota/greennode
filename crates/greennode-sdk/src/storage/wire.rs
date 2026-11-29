use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::value::RawValue;

use super::Client;
use crate::error::SafeText;
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    operation::{Operation, RouteAuth, execute_raw},
    options::Options,
    redirect::{Classification, Retry},
    response::{classify, sanitize_error_text},
    retry,
};
use crate::wire::strict_json::{Shape, ShapeField, field_matches, validate_exact_shape};
use crate::{ApiError, Error, ErrorClass, RecoveryAdvice, RequestContext};

const CAP: usize = 8 << 20;
const OK: &[StatusCode] = &[StatusCode::OK];

#[derive(Clone, Copy)]
pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) sensitive: bool,
    pub(super) catalog_guard: Option<&'static str>,
}

impl Read {
    pub(super) const fn get(id: &'static str, route: &'static str) -> Self {
        Self {
            id,
            route,
            sensitive: false,
            catalog_guard: None,
        }
    }

    pub(super) async fn send(
        self,
        client: &Client,
        ctx: &RequestContext,
        scope: Option<&str>,
        query: &[(&str, &str)],
        evidence: &mut Evidence,
    ) -> Result<Envelope, Box<Error>> {
        let session = &client.session;
        let base = session
            .endpoints()
            .storage
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session.runtime(ctx, &mut jitter)?;
        let operation = Operation {
            id: self.id,
            template: self.route,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: OK,
            cap: CAP,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            overflow_overrides_status: false,
            sensitive: self.sensitive,
            reject_reflected_credentials: false,
            no_redirect: false,
            retry_config: retry::Config::default(),
        };
        let headers = scope.map(|id| [("region", id), ("region_id", id)]);
        let options = Options {
            headers: headers.as_ref().map_or(&[], |headers| headers.as_slice()),
            identifier_query_keys: &["projectId"],
            ..Options::DEFAULT
        };
        let answer = execute_raw(
            runtime,
            base,
            &operation,
            &options,
            &[],
            query,
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await
        .map_err(|failure| {
            let (error, _, _) = failure.into_parts();
            self.http_error(error, evidence)
        })?;
        let status = answer.status;
        let response_body = if OK.contains(&status) {
            Bytes::from(answer.reply.body)
        } else {
            let normalized = go_json(&answer.reply.body);
            let fields = [
                crate::wire::strict_json::Field {
                    name: "code",
                    children: &[],
                },
                crate::wire::strict_json::Field {
                    name: "message",
                    children: &[],
                },
            ];
            if crate::wire::strict_json::validate(normalized.as_bytes(), &fields, normalized.len())
                .is_ok()
            {
                Bytes::from(normalized.into_owned())
            } else {
                Bytes::new()
            }
        };
        let body = classify(
            self.id,
            status,
            response_body,
            OK,
            (true, false, Retry::Repeatable),
            evidence.credentials(),
        )
        .map_err(|error| self.http_error(*error, evidence))?;
        if body.len() > CAP {
            return Err(self.empty(evidence));
        }
        let normalized = go_json(&body);
        let raw =
            serde_json::from_str::<&RawValue>(&normalized).map_err(|_| self.empty(evidence))?;
        let invalid = || {
            let (op, message) = if self.sensitive {
                (self.id, "invalid key response; body withheld")
            } else {
                (
                    self.catalog_guard.unwrap_or(self.id),
                    "invalid list response; body withheld",
                )
            };
            error(op, "InvalidResponse", message, evidence)
        };
        let malformed = || {
            if self.sensitive {
                invalid()
            } else {
                self.empty(evidence)
            }
        };
        if raw.get() == "null" {
            return Err(self.empty(evidence));
        }
        let fields: Fields = serde_json::from_str(raw.get()).map_err(|_| {
            self.catalog_guard.map_or_else(malformed, |op| {
                error(op, "", "list has invalid pagination", evidence)
            })
        })?;
        validate_exact_shape(
            normalized.as_bytes(),
            &Shape::Object(ENVELOPE),
            normalized.len(),
        )
        .map_err(|_| invalid())?;
        if self.catalog_guard.is_some()
            && has_alias(&fields, ENVELOPE.iter().map(|field| field.name))
        {
            return Err(invalid());
        }
        if let Some(op) = self.catalog_guard {
            check_pagination(&fields, op, evidence)?;
        }
        if self.sensitive
            && (has_alias(&fields, ["data", "datas"])
                || (fields.contains_key("data") && fields.contains_key("datas")))
        {
            return Err(invalid());
        }
        let mut envelope: Envelope = serde_json::from_str(&normalized).map_err(|_| malformed())?;
        envelope.fields = fields;
        if envelope.success.is_none() {
            return Err(self.empty(evidence));
        }
        Ok(envelope)
    }

    fn http_error(self, error: Error, evidence: &Evidence) -> Box<Error> {
        if let Some(login) = error.service_account_login_error() {
            let message = login.status().map_or_else(
                || login.reason().to_owned(),
                |status| format!("{} (status {status})", login.reason()),
            );
            let message = sanitize_error_text(&message, evidence.credentials());
            return Box::new(
                error
                    .screen_api(&|value| evidence.text_reflects(value))
                    .with_outer_detail(RecoveryAdvice::new(message.as_str())),
            );
        }
        if let Some(login) = error.login_error() {
            let mut message = login.status().map_or_else(
                || login.reason().to_owned(),
                |status| format!("{} (status {status})", login.reason()),
            );
            if login.captcha_suspected() {
                message.push_str("; a captcha may be required");
            }
            let message = sanitize_error_text(&message, evidence.credentials());
            return Box::new(
                error
                    .screen_api(&|value| evidence.text_reflects(value))
                    .with_outer_detail(RecoveryAdvice::new(message.as_str())),
            );
        }
        if error.class() == ErrorClass::Api
            && !error.is_body_too_large()
            && error.api_error().is_some_and(|api| {
                api.status().is_none() && api.operation() == self.id && api.message().is_empty()
            })
        {
            let message = sanitize_error_text(
                &format!("{}: request failed: network request failed", self.id),
                evidence.credentials(),
            );
            return Box::new(
                error
                    .screen_api(&|value| evidence.text_reflects(value))
                    .with_outer_detail(RecoveryAdvice::new(message.as_str())),
            );
        }
        let Some(api) = error
            .api_error()
            .filter(|api| self.sensitive && api.status().is_some())
        else {
            return Box::new(error.screen_api(&|value| evidence.text_reflects(value)));
        };
        let status = api.status();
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
            _ => "",
        };
        let api = ApiError::new(
            self.id,
            status,
            SafeText::new(code, &[]),
            SafeText::new("key response withheld", &[]),
            api.retryable(),
        );
        Box::new(Error::from_api(api).screen_api(&|value| evidence.text_reflects(value)))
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
}

impl Envelope {
    pub(super) fn list(&self) -> Option<&RawValue> {
        self.datas.as_deref().or(self.data.as_deref())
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
        !self.code.as_ref().is_some_and(|code| {
            evidence.text_reflects(code.get())
                || parse_code(code).is_some_and(|text| evidence.text_reflects(&text))
        }) && !self
            .error_msg
            .as_ref()
            .is_some_and(|message| evidence.text_reflects(message))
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
        let class = match code.parse::<u16>() {
            Ok(112) => Some(ErrorClass::InvalidInput),
            Ok(401) => Some(ErrorClass::Auth),
            Ok(403) => Some(ErrorClass::PermissionDenied),
            Ok(404) => Some(ErrorClass::NotFound),
            Ok(429) => Some(ErrorClass::RateLimited),
            _ => None,
        };
        let message = self.error_msg.as_deref().unwrap_or_default();
        let sanitized = sanitize_error_text(message, evidence.credentials());
        let text = sanitized.as_str();
        let message = text
            .get(..text.floor_char_boundary(text.len().min(256)))
            .unwrap_or_default();
        let err = error(op, &code, message, evidence);
        Err(match class {
            Some(class) => Box::new(Error::new(class).with_cause(*err)),
            None => err,
        })
    }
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
        if matches!(
            key.to_ascii_lowercase().as_str(),
            "page"
                | "paging"
                | "pagination"
                | "pagesize"
                | "totalpage"
                | "totalpages"
                | "totalitem"
                | "total"
                | "next"
                | "nextpage"
                | "hasmore"
                | "continuationtoken"
        ) {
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
                SafeText::new(&format!("vngcloud: invalid input: {message}"), &[]),
                false,
            ),
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iam_signin_retains_status_and_captcha_hint() {
        let source = Error::new(ErrorClass::Auth).with_login(crate::LoginError::new(
            "sign-in refused",
            Some(401),
            true,
        ));
        let result = Read::get("storage.ListRegions", "").http_error(source, &Evidence::new());
        assert_eq!(
            result.detail::<RecoveryAdvice>().unwrap().message(),
            "sign-in refused (status 401); a captcha may be required"
        );
    }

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
