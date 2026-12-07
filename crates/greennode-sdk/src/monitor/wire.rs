use bytes::Bytes;
use http::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use super::Client;
use crate::error::SafeText;
use crate::model::wire::go_json;
use crate::wire::product::options::PathIds;
use crate::wire::product::{
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    operation::{self, Operation, RouteAuth, execute_raw},
    options::{AttemptCheck, DispatchObservation, Options},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json::{FieldNames, Shape, ShapeFailure, response_shape};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

#[derive(Clone, Copy)]
pub(super) enum Family {
    Plain { strict: bool },
    Dashboard,
    CheckAlarm,
    Quota { no_redirect: bool },
}

#[derive(Debug)]
pub(super) struct ResponseReadFailure;

impl crate::error::DetailValue for ResponseReadFailure {}

pub(crate) fn response_read_failure(error: Error, safe: Error) -> Error {
    let safe = safe.with_outer_detail(ResponseReadFailure);
    let class = error.class();
    if matches!(class, ErrorClass::Cancelled | ErrorClass::DeadlineExceeded) {
        Error::new(class).with_cause(safe.with_cause(error))
    } else {
        safe
    }
}

pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) limit: usize,
    pub(super) family: Family,
}

impl Read {
    fn no_redirect(&self) -> bool {
        match self.family {
            Family::Dashboard => true,
            Family::Plain { .. } | Family::CheckAlarm => false,
            Family::Quota { no_redirect } => no_redirect,
        }
    }

    pub(super) fn invalid(&self, evidence: &Evidence) -> Error {
        let message = match self.family {
            Family::Plain { .. } => "response failed to decode; body withheld",
            Family::Dashboard => "vMonitor response withheld",
            Family::Quota { .. } => "quota response had invalid structure",
            Family::CheckAlarm => "check alarm response rejected; body withheld",
        };
        self.error(Some(200), "InvalidResponse", message, false, evidence)
    }

    pub(super) fn decode_failed(&self, evidence: &Evidence) -> Error {
        self.error(
            None,
            "",
            &format!("{}: request failed: response failed to decode", self.id),
            false,
            evidence,
        )
    }

    pub(super) fn error(
        &self,
        status: Option<u16>,
        code: &str,
        message: &str,
        retryable: bool,
        evidence: &Evidence,
    ) -> Error {
        evidence.screen_error(Error::from_api(ApiError::new(
            self.id,
            status,
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            retryable,
        )))
    }

    fn failure(&self, error: Error, evidence: &Evidence) -> Error {
        if matches!(self.family, Family::Plain { .. }) {
            if error.detail::<operation::MalformedGuard>().is_some() {
                return self.decode_failed(evidence).with_cause(error);
            }
            return evidence.screen_error(error);
        }
        let api = error.api_error();
        let status = api.and_then(ApiError::observed_status);
        if matches!(self.family, Family::Quota { .. } | Family::CheckAlarm)
            && error.detail::<operation::MalformedGuard>().is_some()
            && let Some(status) = error
                .http_status()
                .or_else(|| status.and_then(|status| StatusCode::from_u16(status).ok()))
        {
            return self
                .request_failed(Some(status.as_u16()), false, evidence)
                .with_cause(error);
        }
        if error.is_body_too_large() {
            let status = status.or_else(|| error.http_status().map(|status| status.as_u16()));
            if matches!(self.family, Family::Quota { .. })
                && error.detail::<operation::RefusedGuard>().is_some()
                && let Some(status) = error.http_status().filter(|status| status.as_u16() >= 400)
            {
                let status = status.as_u16();
                return self.request_failed(
                    Some(status),
                    matches!(status, 429 | 502 | 503 | 504),
                    evidence,
                );
            }
            return if matches!(self.family, Family::Dashboard) && status != Some(200) {
                Error::bare_body_limit()
            } else {
                self.overflow(status, evidence).with_cause(error)
            };
        }
        if matches!(self.family, Family::Quota { .. } | Family::CheckAlarm)
            && operation::is_active_transport_failure(&error)
        {
            return response_read_failure(error, self.request_failed(status, false, evidence));
        }
        if matches!(self.family, Family::Quota { .. } | Family::CheckAlarm) && status.is_some() {
            return self
                .request_failed(status, api.is_some_and(ApiError::retryable), evidence)
                .retain_status_visibility(api);
        }
        if matches!(self.family, Family::Dashboard) && status.is_none()
            || error.class() != ErrorClass::Api
            || api.is_none()
        {
            return evidence.screen_error(error);
        }
        self.request_failed(status, api.is_some_and(ApiError::retryable), evidence)
    }

    fn overflow(&self, status: Option<u16>, evidence: &Evidence) -> Error {
        let (code, message) = match self.family {
            Family::Plain { .. } => ("", "transport: response body exceeds limit"),
            Family::Dashboard => ("", "vMonitor response withheld"),
            Family::Quota { .. } => ("ResponseTooLarge", "quota response exceeded size limit"),
            Family::CheckAlarm => (
                "ResponseLimitExceeded",
                "check alarm response exceeds safety limit",
            ),
        };
        self.error(status, code, message, false, evidence)
            .with_body_too_large()
    }

    fn request_failed(&self, status: Option<u16>, retryable: bool, evidence: &Evidence) -> Error {
        let (code, message) = match self.family {
            Family::Plain { .. } => ("", "response failed to decode; body withheld"),
            Family::Dashboard => ("", "vMonitor response withheld"),
            Family::CheckAlarm | Family::Quota { .. } => (
                if status.is_some_and(|status| status >= 400) {
                    ""
                } else {
                    "InvalidResponse"
                },
                match self.family {
                    Family::Quota { .. } => "quota response withheld",
                    _ => "check alarm request failed; response withheld",
                },
            ),
        };
        self.error(status, code, message, retryable, evidence)
    }
}

#[derive(Clone, Copy)]
pub(super) struct CredentialObserver<'a> {
    pub(super) eligibility: &'a (
            dyn Fn(&crate::wire::product::evidence::SentCredentials, bool) -> Result<(), Error>
                + Sync
        ),
    pub(super) dispatched: &'a (dyn Fn(&crate::wire::product::evidence::SentCredentials) + Sync),
}

#[derive(Default)]
pub(super) struct ReadGuards<'a> {
    pub(super) accept_not_found: bool,
    pub(super) poll_failures: bool,
    pub(super) sources: Option<&'a SourceSet>,
    pub(super) receipt_class: ReceiptClass,
    pub(super) observe: Option<CredentialObserver<'a>>,
    pub(super) target_lock: Option<&'a crate::wire::product::target_lock::TargetLock>,
}

#[derive(Clone, Copy)]
pub(super) enum ReadBody {
    Present(StatusCode),
    Absent(StatusCode),
}

impl ReadBody {
    pub(super) fn observed_status(self) -> StatusCode {
        match self {
            Self::Present(status) | Self::Absent(status) => status,
        }
    }
}

impl ReadGuards<'_> {
    pub(super) fn page() -> Self {
        Self {
            receipt_class: ReceiptClass::Page,
            ..Self::default()
        }
    }
}

impl Client {
    pub(super) async fn read_projected<T: crate::wire::product::operation::FlowOutput>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        project: impl FnOnce(Box<RawValue>, &Evidence) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.read_status_projected(
            ctx,
            read,
            (path, query),
            evidence,
            ReadGuards::default(),
            project,
        )
        .await
        .map(|(_, value, _, _)| value)
    }

    pub(super) async fn read_status_projected<T: crate::wire::product::operation::FlowOutput>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
        project: impl FnOnce(Box<RawValue>, &Evidence) -> Result<T, Error>,
    ) -> Result<
        (
            StatusCode,
            T,
            Option<crate::wire::product::absence::CleanAbsence>,
            usize,
        ),
        Error,
    > {
        self.read_status_projected_body(
            ctx,
            read,
            (path, query),
            evidence,
            guards,
            |raw, evidence, _| project(raw, evidence),
        )
        .await
    }

    pub(super) async fn read_status_projected_body<
        T: crate::wire::product::operation::FlowOutput,
    >(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
        project: impl FnOnce(Box<RawValue>, &Evidence, ReadBody) -> Result<T, Error>,
    ) -> Result<
        (
            StatusCode,
            T,
            Option<crate::wire::product::absence::CleanAbsence>,
            usize,
        ),
        Error,
    > {
        let (reply, absence) = self
            .read_response(ctx, read, (path, query), evidence, guards)
            .await?;
        let (value, value_len) = reply
            .decode_projection(|body| {
                let raw = raw_document(body, read, evidence, reply.status, absence.as_ref())?;
                let kind = if absence.is_some() {
                    ReadBody::Absent(reply.status)
                } else {
                    ReadBody::Present(reply.status)
                };
                let value = project(raw, evidence, kind).map_err(Box::new)?;
                #[cfg(any(test, feature = "test-support"))]
                reply.record_projection(&value);
                Ok((value, body.trim_ascii().len()))
            })
            .map_err(|error| *error)?;
        Ok((reply.status, value, absence, value_len))
    }

    pub(super) async fn read_source<T: PublicOutput + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        target: (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
        project: impl FnOnce(Box<RawValue>, &Evidence) -> Result<T, Error>,
    ) -> Result<(T, SourceSet), Error> {
        self.read_source_or_absence(ctx, read, target, evidence, guards, |raw, evidence, _| {
            project(raw, evidence).map(Some)
        })
        .await
    }

    pub(super) async fn read_source_or_absence<T: PublicOutput + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        target: (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
        project: impl FnOnce(Box<RawValue>, &Evidence, ReadBody) -> Result<Option<T>, Error>,
    ) -> Result<(T, SourceSet), Error> {
        let _scope = evidence.guard_reads();
        let empty = SourceSet::default();
        let guards = ReadGuards {
            sources: Some(guards.sources.unwrap_or(&empty)),
            ..guards
        };
        let strict_absence = guards.accept_not_found;
        let response = self
            .read_response(ctx, read, target, evidence, guards)
            .await;
        let (reply, absence) = if strict_absence {
            response.map_err(Error::without_response_sources)?
        } else {
            response?
        };
        if let Some(absence) = absence {
            reply
                .decode_projection(|body| {
                    let raw = raw_document(body, read, evidence, reply.status, Some(&absence))?;
                    project(raw, evidence, ReadBody::Absent(reply.status))
                        .map(drop)
                        .map_err(Box::new)
                })
                .map_err(|error| error.without_response_sources())?;
            return Err(read
                .error(
                    Some(reply.status.as_u16()),
                    "NotFound",
                    "quota response withheld",
                    false,
                    evidence,
                )
                .with_clean_absence(Some(absence)));
        }
        let guarded = reply
            .decode_source(evidence, |body| {
                let raw = raw_document(body, read, evidence, reply.status, None)?;
                project(raw, evidence, ReadBody::Present(reply.status))
                    .and_then(|value| value.ok_or_else(|| read.invalid(evidence)))
                    .map_err(Box::new)
            })
            .map_err(|error| *error)?;
        let (value, proof) = guarded
            .into_checked_parts(evidence)
            .map_err(|error| *error)?;
        Ok((value, proof.sources().map_err(|error| *error)?.clone()))
    }

    async fn read_response(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
    ) -> Result<
        (
            Response,
            Option<crate::wire::product::absence::CleanAbsence>,
        ),
        Error,
    > {
        let base = self
            .session
            .endpoints()
            .monitor
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| *error)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if path.iter().any(|segment| evidence.id_reflects(segment)) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let operation = Operation {
            id: read.id,
            template: read.route,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: if guards.accept_not_found {
                &[StatusCode::OK, StatusCode::NOT_FOUND]
            } else {
                &[StatusCode::OK]
            },
            cap: read.limit,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: !matches!(read.family, Family::Plain { .. }),
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: read.no_redirect(),
            report_redirect: read.no_redirect(),
            retry_config: retry::Config::default(),
        };
        let eligible = |credentials: &crate::wire::product::evidence::SentCredentials| {
            guards
                .observe
                .and_then(|observe| (observe.eligibility)(credentials, !path.is_empty()).err())
                .map(Box::new)
        };
        let observe = |credentials: &crate::wire::product::evidence::SentCredentials, _| {
            if let Some(observe) = guards.observe {
                (observe.dispatched)(credentials);
            }
        };
        let empty = SourceSet::default();
        let result = execute_raw(
            runtime,
            base,
            &operation,
            &Options {
                failure_rule: if guards.poll_failures {
                    StatusCode::from_u16(599).ok().and_then(|last| {
                        crate::wire::product::options::FailureRule::range(
                            StatusCode::BAD_REQUEST,
                            last,
                            true,
                        )
                    })
                } else {
                    None
                },
                receipt_class: guards.receipt_class,
                target_lock: guards.target_lock,
                attempt_check: guards.observe.map(|_| AttemptCheck(&eligible)),
                dispatch_observer: guards.observe.map(|_| DispatchObservation(&observe)),
                identifier_query_keys: if read.route == "vmonitor-api/api/v1/statistics/synthetics"
                {
                    &["alarm", "dimensions"]
                } else {
                    &[]
                },
                ..Options::with_sources(guards.sources.unwrap_or(&empty))
            },
            path,
            query,
            RouteAuth::Bearer(self.session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let reply = match result {
            Ok(reply) => reply,
            Err(failure) => {
                let error = failure.into_parts().0;
                let terminal = operation::TerminalGuardRedirect::is_in(&error);
                return Err(operation::TerminalGuardRedirect::mark(
                    read.failure(error, evidence),
                    terminal,
                ));
            }
        };
        let absence = reply
            .clean_absence()
            .map_err(|refusal| evidence.screen_error(*refusal))?;
        if !operation.success.contains(&reply.status) {
            if matches!(read.family, Family::Plain { .. }) {
                return Err(reply
                    .classify(
                        read.id,
                        operation.success,
                        (true, false, operation.retry),
                        false,
                    )
                    .err()
                    .map_or_else(
                        || read.invalid(evidence),
                        |error| evidence.screen_error(*error),
                    ));
            }
            let retryable = matches!(reply.status.as_u16(), 429 | 502 | 503 | 504);
            let error = read.request_failed(Some(reply.status.as_u16()), retryable, evidence);
            return Err(reply.with_terminal_guard_redirect(error.with_clean_absence(absence)));
        }
        if reply.status != StatusCode::OK && absence.is_none() {
            return Err(read.error(
                Some(reply.status.as_u16()),
                "InvalidResponse",
                "quota response withheld",
                false,
                evidence,
            ));
        }
        if reply.empty_body() && matches!(read.family, Family::CheckAlarm) {
            return Err(read.invalid(evidence));
        }
        if reply.empty_body() && matches!(read.family, Family::Quota { .. }) {
            let status = reply.status.as_u16();
            let code = if absence.is_some() {
                "NotFound"
            } else {
                "InvalidResponse"
            };
            return Err(read
                .error(
                    Some(status),
                    code,
                    "quota response had invalid structure",
                    false,
                    evidence,
                )
                .with_clean_absence(absence));
        }
        Ok((reply, absence))
    }
}

fn raw_document(
    body: &[u8],
    read: &Read,
    evidence: &Evidence,
    status: StatusCode,
    absence: Option<&crate::wire::product::absence::CleanAbsence>,
) -> Result<Box<RawValue>, Box<Error>> {
    if crate::wire::product::response::active_budget()
        .is_some_and(|budget| !budget.charge(body.len().saturating_mul(4)))
    {
        return Err(Box::new(read.invalid(evidence)));
    }
    let text = if body.is_empty() && matches!(read.family, Family::Plain { strict: false }) {
        std::borrow::Cow::Borrowed("null")
    } else {
        go_json(body)
    };
    serde_json::from_str(&text).map_err(|_| {
        Box::new(match read.family {
            Family::Plain { .. } => read.decode_failed(evidence),
            Family::Dashboard => read.invalid(evidence),
            Family::Quota { .. } if absence.is_some() => read
                .error(
                    Some(status.as_u16()),
                    "NotFound",
                    "quota response withheld",
                    false,
                    evidence,
                )
                .with_clean_absence(absence.cloned()),
            Family::CheckAlarm | Family::Quota { .. } => {
                read.request_failed(Some(status.as_u16()), false, evidence)
            }
        })
    })
}

pub(super) fn decode_typed<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
) -> Result<T, Error> {
    let failure = || match read.family {
        Family::CheckAlarm => read.request_failed(Some(200), false, evidence),
        _ => read.decode_failed(evidence),
    };
    decode_with(raw, shape, read, evidence, failure)
}

pub(super) fn decode_projected<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
) -> Result<T, Error> {
    decode_with(raw, shape, read, evidence, || read.invalid(evidence))
}

fn decode_with<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
    decode_error: impl Fn() -> Error,
) -> Result<T, Error> {
    response_shape(raw, shape, FieldNames::Canonical).map_err(|failure| match failure {
        ShapeFailure::Field => read.invalid(evidence),
        ShapeFailure::Type => decode_error(),
    })?;
    serde_json::from_str(raw.get()).map_err(|_| decode_error())
}

pub(super) fn nullable_rows<'de, D, T>(decoder: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    use serde::Deserialize;
    Option::<Vec<Option<T>>>::deserialize(decoder)
        .map(|rows| rows.map(|rows| rows.into_iter().map(Option::unwrap_or_default).collect()))
}

pub(super) fn failure<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotAWrite)
}

pub(super) fn input_error(text: String) -> Error {
    Error::new(ErrorClass::InvalidInput).with_outer_detail(text)
}

pub(super) fn requires_failure<T>(op: &str, field: &str) -> Failure<T> {
    failure(input_error(format!(
        "vngcloud: invalid input: {op} requires {field}"
    )))
}

pub(super) fn path_id_failure<T>(op: &str, field: &str) -> Failure<T> {
    failure(input_error(format!(
        "vngcloud: invalid input: {op} requires {field} to match ^[A-Za-z0-9-]+$"
    )))
}

pub(super) fn check_path_id<T>(op: &str, field: &str, value: &str) -> Result<(), Failure<T>> {
    if value.is_empty() {
        return Err(requires_failure(op, field));
    }
    if !PathIds::Strict.allows(value) {
        return Err(path_id_failure(op, field));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
