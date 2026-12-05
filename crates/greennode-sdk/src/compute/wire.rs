use std::{collections::BTreeMap, time::Duration};

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::model::wire::{Field, WireField, go_json};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    operation::{self, GuardOperation, Operation, RouteAuth},
    options::{AttemptCheck, Options, PathIds},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json::{self, FieldNames, field_matches};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, error::SafeText};

use super::{Client, failure};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadStyle {
    Plain,
    Server,
    CreateInventory,
    Console,
}

#[derive(Clone, Copy)]
struct ReadPolicy<'a> {
    guard: bool,
    attempt_check: Option<AttemptCheck<'a>>,
    sources: &'a SourceSet,
    receipt_class: ReceiptClass,
    target_lock: Option<&'a crate::wire::product::target_lock::TargetLock>,
}

impl<'a> ReadPolicy<'a> {
    const fn plain(sources: &'a SourceSet) -> Self {
        Self {
            guard: false,
            attempt_check: None,
            sources,
            receipt_class: ReceiptClass::Ordinary,
            target_lock: None,
        }
    }
}

pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) template: &'static str,
    style: ReadStyle,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Read {
    pub(super) const fn new(id: &'static str, template: &'static str, style: ReadStyle) -> Self {
        Self {
            id,
            template,
            style,
        }
    }

    pub(super) fn invalid(&self, evidence: &Evidence) -> Error {
        match self.style {
            ReadStyle::Server | ReadStyle::CreateInventory => api(
                self.id,
                Some(200),
                "InvalidResponse",
                "invalid server response; body withheld",
                evidence,
            ),
            ReadStyle::Console => api(
                self.id,
                Some(200),
                "RequestFailed",
                "console log response invalid; body withheld",
                evidence,
            ),
            ReadStyle::Plain => self.decode_error(evidence),
        }
    }

    fn decode_error(&self, evidence: &Evidence) -> Error {
        api(
            self.id,
            None,
            "",
            "response failed to decode; body withheld",
            evidence,
        )
    }

    pub(super) fn path(&self, field: &'static str, id: &str) -> Result<(), Error> {
        if PathIds::Strict.allows(id) {
            return Ok(());
        }
        let details = if id.is_empty() {
            format!("{} requires {field}", self.id)
        } else {
            format!("{} requires {field} to match ^[A-Za-z0-9-]+$", self.id)
        };
        Err(invalid_input(&details))
    }

    pub(super) fn retain<T: WireField, O>(
        &self,
        mut value: T,
        evidence: &Evidence,
    ) -> Result<T, Failure<O>> {
        if value.redact(evidence) {
            return Ok(value);
        }
        Err(failure(api(
            self.id,
            None,
            "InvalidResponse",
            "invalid server response; body withheld",
            evidence,
        )))
    }
}

pub(super) fn invalid_input(detail: &str) -> Error {
    Error::new(ErrorClass::InvalidInput).with_cause(Error::from_api(ApiError::without_fallback(
        "",
        None,
        SafeText::new("InvalidUsage", &[]),
        SafeText::new(&format!("vngcloud: invalid input: {detail}"), &[]),
        false,
    )))
}

pub(super) fn api(
    op: &'static str,
    status: Option<u16>,
    code: &str,
    message: &str,
    evidence: &Evidence,
) -> Error {
    evidence.screen_error(Error::from_api(ApiError::without_fallback(
        op,
        status,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    )))
}

#[derive(Debug)]
pub(super) struct EnvelopeDecode;

impl crate::error::DetailValue for EnvelopeDecode {}

#[derive(Default)]
pub(super) struct Envelope {
    fields: BTreeMap<String, Box<RawValue>>,
    names: FieldNames,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Envelope {
    pub(super) fn has_field(&self, name: &str) -> bool {
        self.fields.contains_key(name)
    }

    pub(super) fn has_multiple_fields(&self, names: &[&str]) -> bool {
        self.fields
            .keys()
            .filter(|key| names.iter().any(|name| field_matches(key, name)))
            .take(2)
            .count()
            > 1
    }

    pub(super) fn field<T: WireField, O>(
        &self,
        name: &str,
        read: &Read,
        evidence: &Evidence,
    ) -> Result<T, Failure<O>> {
        let invalid = || failure(read.invalid(evidence));
        if self
            .fields
            .keys()
            .any(|key| key != name && field_matches(name, key))
        {
            return Err(if matches!(self.names, FieldNames::Canonical) {
                failure(evidence.screen_error(operation::unsafe_guard_response(read.id)))
            } else {
                invalid()
            });
        }
        let Some(raw) = self.fields.get(name) else {
            return Ok(T::default());
        };
        if self
            .names
            .has_case_variant(raw.get().as_bytes(), &T::SCHEMA)
        {
            return Err(failure(
                evidence.screen_error(operation::unsafe_guard_response(read.id)),
            ));
        }
        serde_json::from_str::<Field<T>>(raw.get())
            .map(|field| field.0)
            .map_err(|_| invalid())
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    pub(super) fn server_deadline(&self, ctx: &RequestContext) -> RequestContext {
        ctx.child_with_deadline(self.session.clock().monotonic_now() + Duration::from_secs(30))
    }

    pub(super) async fn read_projected<T: Serialize, O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        decode: impl FnOnce(Envelope, &Evidence) -> Result<T, Failure<O>>,
    ) -> Result<T, Failure<O>> {
        let empty = SourceSet::default();
        let policy = ReadPolicy::plain(&empty);
        let response = self
            .read_response(ctx, read, ids, query, evidence, policy)
            .await?;
        let mut failure_parts = None;
        response
            .decode_accepted_projection(|body| {
                let envelope = decode_envelope(body, read, evidence, policy)?;
                decode(envelope, evidence).map_err(|failure| {
                    let (error, partial, dispatch) = failure.into_parts();
                    failure_parts = Some((partial, dispatch));
                    Box::new(error)
                })
            })
            .map_err(|error| match failure_parts {
                Some((partial, dispatch)) => Failure::new(*error, partial, dispatch),
                None => failure(*error),
            })
    }

    pub(super) async fn read_with_sources<T: WireField + Serialize, O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[&str],
        field: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<T, Failure<O>> {
        let policy = ReadPolicy::plain(sources);
        let response = self
            .read_response(ctx, read, ids, &[], evidence, policy)
            .await?;
        response
            .decode_accepted_projection(|body| {
                decode_envelope(body, read, evidence, policy)?
                    .field::<T, O>(field, read, evidence)
                    .map_err(|failure| Box::new(failure.into_parts().0))
            })
            .map_err(|error| failure(*error))
    }

    pub(super) async fn read_source<T: PublicOutput + Serialize, O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        (sources, receipt_class): (&SourceSet, ReceiptClass),
        decode: impl FnOnce(Envelope, &Evidence) -> Result<T, Failure<O>>,
    ) -> Result<Guarded<T>, Failure<O>> {
        self.read_guard_source(
            ctx,
            read,
            (&[], query),
            evidence,
            (sources, receipt_class, None),
            decode,
        )
        .await
    }

    pub(super) async fn read_guard_source<T: PublicOutput + Serialize, O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (ids, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        (sources, receipt_class, attempt_check): (
            &SourceSet,
            ReceiptClass,
            Option<AttemptCheck<'_>>,
        ),
        decode: impl FnOnce(Envelope, &Evidence) -> Result<T, Failure<O>>,
    ) -> Result<Guarded<T>, Failure<O>> {
        self.read_guard_source_locked(
            ctx,
            read,
            (ids, query),
            evidence,
            (sources, receipt_class, attempt_check, None),
            decode,
        )
        .await
    }

    pub(super) async fn read_guard_source_locked<T: PublicOutput + Serialize, O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (ids, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        (sources, receipt_class, attempt_check, target_lock): (
            &SourceSet,
            ReceiptClass,
            Option<AttemptCheck<'_>>,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        decode: impl FnOnce(Envelope, &Evidence) -> Result<T, Failure<O>>,
    ) -> Result<Guarded<T>, Failure<O>> {
        let policy = ReadPolicy {
            guard: true,
            attempt_check,
            sources,
            receipt_class,
            target_lock,
        };
        let response = self
            .read_response(ctx, read, ids, query, evidence, policy)
            .await?;
        response
            .decode_source(evidence, |body| {
                let envelope = decode_envelope(body, read, evidence, policy)?;
                decode(envelope, evidence).map_err(|failure| Box::new(failure.into_parts().0))
            })
            .map_err(|error| failure(*error))
    }

    async fn read_response<O>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        policy: ReadPolicy<'_>,
    ) -> Result<Response, Failure<O>> {
        let session = &self.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| failure(*error))?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if ids
            .iter()
            .copied()
            .chain(query.iter().map(|(_, value)| *value))
            .any(|input| evidence.text_reflects(input))
        {
            return Err(failure(Error::new(ErrorClass::InvalidInput)));
        }
        let project = session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| failure(evidence.screen_error(*error)))?;
        if std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .any(|input| evidence.text_reflects(input))
        {
            return Err(failure(Error::new(ErrorClass::InvalidInput)));
        }
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .collect();
        let base = session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| failure(Error::new(ErrorClass::InvalidConfig)))?;
        let protected = read.style != ReadStyle::Plain;
        let operation = Operation {
            id: read.id,
            template: read.template,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: true,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: matches!(read.style, ReadStyle::Console),
            sensitive: protected,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: protected,
            report_redirect: protected,
            retry_config: retry::Config::default(),
        };
        let guarded;
        let operation = if policy.guard {
            guarded = GuardOperation::new(operation);
            &*guarded
        } else {
            &operation
        };
        let result = operation::execute_raw(
            runtime,
            base,
            operation,
            &Options {
                attempt_check: policy.attempt_check,
                receipt_class: policy.receipt_class,
                target_lock: policy.target_lock,
                ..Options::with_sources(policy.sources)
            },
            &path,
            query,
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let response = result.map_err(|error| {
            let error = error.into_parts().0;
            let status = error.api_error().and_then(ApiError::observed_status);
            if error.is_body_too_large() {
                return failure(match read.style {
                    ReadStyle::Console => api(
                        read.id,
                        None,
                        "ResponseTooLarge",
                        "console log response exceeds 8 MiB",
                        evidence,
                    ),
                    ReadStyle::Server | ReadStyle::CreateInventory => api(
                        read.id,
                        status,
                        "InvalidResponse",
                        "invalid server response; body withheld",
                        evidence,
                    )
                    .with_cause(error),
                    ReadStyle::Plain => evidence.screen_error(error),
                });
            }
            if matches!(read.style, ReadStyle::Console) && status.is_some() {
                return failure(operation::TerminalGuardRedirect::preserve(
                    console_status(read, status, evidence),
                    &error,
                ));
            }
            failure(evidence.screen_error(error))
        })?;
        if matches!(read.style, ReadStyle::Console) && response.status != StatusCode::OK {
            let error = console_status(read, Some(response.status.as_u16()), evidence);
            return Err(failure(response.with_terminal_guard_redirect(error)));
        }
        response
            .classify(
                read.id,
                operation.success,
                (true, protected, operation.retry),
                false,
            )
            .map_err(|error| {
                let error = response.with_absence(*error);
                failure(evidence.screen_error(error))
            })?;
        Ok(response)
    }
}

fn decode_envelope(
    body: &[u8],
    read: &Read,
    evidence: &Evidence,
    policy: ReadPolicy<'_>,
) -> Result<Envelope, Box<Error>> {
    if body.is_empty() && read.style == ReadStyle::Plain {
        return Ok(Envelope::default());
    }
    let text = go_json(body);
    let raw = serde_json::from_str::<&RawValue>(&text).map_err(|_| {
        Box::new(
            if read.style == ReadStyle::Console
                || (read.style == ReadStyle::CreateInventory && body.is_empty())
            {
                read.invalid(evidence)
            } else {
                read.decode_error(evidence)
            },
        )
    })?;
    strict_json::validate(raw.get().as_bytes(), &[], raw.get().len())
        .map_err(|_| Box::new(read.invalid(evidence)))?;
    let fields = serde_json::from_str::<Option<_>>(raw.get()).map_err(|_| {
        let error = read.invalid(evidence);
        let error = if evidence.guards_reads() && evidence.go_peer_body_screen(body).is_clean() {
            error.with_outer_detail(EnvelopeDecode)
        } else {
            error
        };
        Box::new(error)
    })?;
    Ok(Envelope {
        fields: fields.unwrap_or_default(),
        names: if policy.guard {
            FieldNames::Canonical
        } else {
            evidence.field_names()
        },
    })
}

fn console_status(read: &Read, status: Option<u16>, evidence: &Evidence) -> Error {
    let code = match status {
        Some(401) => "Unauthorized",
        Some(403) => "Forbidden",
        Some(404) => "NotFound",
        Some(409) => "Conflict",
        Some(429) => "Throttled",
        Some(500..=599) => "ServerError",
        Some(400) => "BadRequest",
        Some(400..=499) => "ClientError",
        _ => "RequestFailed",
    };
    evidence.screen_error(Error::from_api(ApiError::without_fallback(
        read.id,
        status,
        SafeText::new(code, &[]),
        SafeText::new("console log request failed; body withheld", &[]),
        status.is_some_and(|status| matches!(status, 429 | 502..=504)),
    )))
}
