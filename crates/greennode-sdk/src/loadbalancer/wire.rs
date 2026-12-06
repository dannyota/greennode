use std::collections::BTreeMap;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::value::RawValue;

use crate::error::SafeText;
use crate::model::wire::{Field, WireField, go_json};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    operation::{self, GuardOperation, Operation, RouteAuth},
    options::{Options, PathIds},
    output::PublicOutput,
    redirect::{Classification, Retry},
    response, retry,
    sender::Response,
};
use crate::wire::strict_json::{self, field_matches};
use crate::{ApiError, Error, ErrorClass, PagedList, RequestContext};

use super::Client;

/// Failure decoding or screening a successful regional response.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The body was not valid JSON.
    MalformedJson,
    /// The JSON did not match the operation's response shape.
    InvalidShape,
    /// The response reflected a credential in a field that could not be redacted.
    ReflectedCredential,
}

crate::error::debug_record!(DecodeError; MalformedJson, InvalidShape, ReflectedCredential);

#[derive(Debug)]
pub(super) struct PoolInUseRefusal(pub(super) SafeText);

impl crate::error::DetailValue for PoolInUseRefusal {}

#[derive(Clone)]
pub(super) struct PoolInUseSource(pub(super) SourceSet);

impl crate::error::ReceiptDetail for PoolInUseSource {}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md withholds non-ASCII authenticated error messages"
)]
pub(super) fn pool_in_use_refusal(
    receipt: &crate::wire::product::guard::CleanReceipt<'_>,
    evidence: &Evidence,
) -> Option<PoolInUseRefusal> {
    response::inspect_error_message(receipt, evidence.credentials(), |message| {
        let phrase = b"is used in listener";
        message
            .as_bytes()
            .windows(phrase.len())
            .any(|part| part.eq_ignore_ascii_case(phrase))
            .then(|| {
                PoolInUseRefusal(response::sanitize_error_text(
                    message.trim(),
                    evidence.credentials(),
                ))
            })
    })
    .flatten()
}

pub(super) struct GuardRead<'a>(pub(super) &'a Read);

pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
}

impl Read {
    pub(super) const fn absence(&self) -> crate::wire::product::absence::AbsenceRoute {
        crate::wire::product::absence::AbsenceRoute::in_project(self.id, "GET", self.route)
    }

    pub(super) fn decode_error(&self, evidence: &Evidence, detail: DecodeError) -> Box<Error> {
        let message = format!("{}: request failed: response failed to decode", self.id);
        Box::new(self.api("", &message, evidence).with_detail(detail))
    }

    pub(super) fn invalid_guard(&self, evidence: &Evidence) -> Box<Error> {
        Box::new(
            evidence
                .screen_error(crate::wire::product::operation::unsafe_guard_response(
                    self.id,
                ))
                .with_outer_detail(DecodeError::InvalidShape),
        )
    }

    pub(super) fn api(&self, code: &str, message: &str, evidence: &Evidence) -> Error {
        evidence.screen_error(Error::from_api(ApiError::without_fallback(
            self.id,
            None,
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            false,
        )))
    }

    pub(super) fn decode<T: WireField>(
        &self,
        text: &str,
        evidence: &Evidence,
    ) -> Result<T, Box<Error>> {
        self.retain(self.parse(text, evidence)?, evidence)
    }

    pub(super) fn parse<T: WireField>(
        &self,
        text: &str,
        evidence: &Evidence,
    ) -> Result<T, Box<Error>> {
        if evidence
            .field_names()
            .has_case_variant(text.as_bytes(), &T::SCHEMA)
        {
            return Err(self.invalid_guard(evidence));
        }
        serde_json::from_str::<Field<T>>(text)
            .map(|row| row.0)
            .map_err(|_| self.decode_error(evidence, DecodeError::InvalidShape))
    }

    pub(super) fn retain<T: WireField>(
        &self,
        mut value: T,
        evidence: &Evidence,
    ) -> Result<T, Box<Error>> {
        if !value.redact(evidence) {
            return Err(self.decode_error(evidence, DecodeError::ReflectedCredential));
        }
        Ok(value)
    }
}

pub(super) fn validate_ids(
    operation: &str,
    ids: &[(&str, &str)],
    policy: PathIds,
) -> Result<(), Box<Error>> {
    if let Some((field, _)) = ids.iter().find(|(_, value)| value.is_empty()) {
        return Err(invalid_input(&format!("{operation} requires {field}")));
    }
    if let Some((field, _)) = ids.iter().find(|(_, value)| !policy.allows(value)) {
        let pattern = match policy {
            PathIds::Strict => "^[A-Za-z0-9-]+$",
            PathIds::WithUnderscore => "^[A-Za-z0-9_-]+$",
        };
        return Err(invalid_input(&format!(
            "{operation} requires {field} to match {pattern}"
        )));
    }
    Ok(())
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

pub(super) struct Document {
    text: String,
    pub(super) evidence: Evidence,
}

impl Document {
    pub(super) fn direct<T: WireField>(&self, read: &Read) -> Result<T, Box<Error>> {
        read.decode(&self.text, &self.evidence)
    }

    pub(super) fn object(&self, read: &Read) -> Result<Envelope<'_>, Box<Error>> {
        Envelope::parse(&self.text, read, &self.evidence)
    }
}

pub(super) struct Envelope<'a>(BTreeMap<String, &'a RawValue>);

impl Envelope<'_> {
    pub(super) fn parse<'a>(
        text: &'a str,
        read: &Read,
        evidence: &Evidence,
    ) -> Result<Envelope<'a>, Box<Error>> {
        serde_json::from_str::<Option<_>>(text)
            .map(|fields| Envelope(fields.unwrap_or_default()))
            .map_err(|_| read.decode_error(evidence, DecodeError::InvalidShape))
    }

    pub(super) fn raw(
        &self,
        read: &Read,
        evidence: &Evidence,
        name: &str,
    ) -> Result<&str, Box<Error>> {
        self.field_raw(read, evidence, name, evidence.field_names())
    }

    pub(super) fn canonical_raw(
        &self,
        read: &Read,
        evidence: &Evidence,
        name: &str,
    ) -> Result<&str, Box<Error>> {
        self.field_raw(read, evidence, name, strict_json::FieldNames::Canonical)
    }

    fn field_raw(
        &self,
        read: &Read,
        evidence: &Evidence,
        name: &str,
        names: strict_json::FieldNames,
    ) -> Result<&str, Box<Error>> {
        let invalid = || read.decode_error(evidence, DecodeError::InvalidShape);
        let mut matched = self.0.keys().filter(|key| field_matches(name, key));
        if let Some(key) = matched.next() {
            names
                .check(name, key)
                .map_err(|_| read.invalid_guard(evidence))?;
            if matched.next().is_some() {
                return Err(invalid());
            }
        }
        Ok(self.0.get(name).map_or("null", |raw| raw.get()))
    }

    pub(super) fn field<T: WireField>(
        &self,
        read: &Read,
        evidence: &Evidence,
        name: &str,
    ) -> Result<T, Box<Error>> {
        read.decode(self.raw(read, evidence, name)?, evidence)
    }

    pub(super) fn children<T: WireField>(
        &self,
        read: &Read,
        evidence: &Evidence,
    ) -> Result<Vec<T>, Box<Error>> {
        let raw = self.raw(read, evidence, "data")?;
        if raw == "null" {
            return Err(Box::new(read.api(
                "",
                "list response had no data",
                evidence,
            )));
        }
        read.decode(raw, evidence)
    }

    pub(super) fn page<T: WireField>(
        &self,
        read: &Read,
        evidence: &Evidence,
    ) -> Result<PagedList<T>, Box<Error>> {
        Ok(PagedList {
            items: self.field(read, evidence, "listData")?,
            page: self.field(read, evidence, "page")?,
            page_size: self.field(read, evidence, "pageSize")?,
            total_page: self.field(read, evidence, "totalPage")?,
            total_item: self.field(read, evidence, "totalItem")?,
        })
    }
}

impl Client {
    pub(super) async fn read_projected<T: serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[(&str, &str)],
        query: &[(&str, &str)],
        project: impl FnOnce(&Document) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        let mut evidence = Evidence::new();
        let received = self
            .send_read(
                ctx,
                read,
                ids,
                query,
                &SourceSet::default(),
                &mut evidence,
                (false, None),
            )
            .await?;
        received.decode_accepted_projection(|body| {
            let text = decode_json_text(read, body, &evidence)?;
            project(&Document { text, evidence })
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Private guard read threads operation, route ids, query, sources, evidence, and decoder"
    )]
    pub(super) async fn read_guard<T: PublicOutput + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        guard: GuardRead<'_>,
        ids: &[(&str, &str)],
        query: &[(&str, &str)],
        sources: &SourceSet,
        evidence: &mut Evidence,
        decode: impl FnOnce(&str, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        self.read_guard_locked(ctx, guard, ids, query, (sources, None), evidence, decode)
            .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Locked guard read carries route, sources and decoder"
    )]
    pub(super) async fn read_guard_locked<T: PublicOutput + serde::Serialize>(
        &self,
        ctx: &RequestContext,
        guard: GuardRead<'_>,
        ids: &[(&str, &str)],
        query: &[(&str, &str)],
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
        decode: impl FnOnce(&str, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let received = self
            .send_read(
                ctx,
                guard.0,
                ids,
                query,
                sources,
                evidence,
                (true, target_lock),
            )
            .await?;
        received.decode_source(evidence, |body| {
            let text = decode_json_text(guard.0, body, evidence)?;
            decode(&text, evidence)
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Private read helper threads operation, route ids, query, sources, evidence, and guard mode"
    )]
    async fn send_read(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[(&str, &str)],
        query: &[(&str, &str)],
        sources: &SourceSet,
        evidence: &mut Evidence,
        (require_complete, target_lock): (
            bool,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<Response, Box<Error>> {
        let session = &self.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session.runtime(ctx, &mut jitter)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        screen_input(evidence, ids.iter().chain(query).map(|(_, value)| *value))?;
        validate_ids(read.id, ids, PathIds::Strict)?;
        let project = session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| Box::new(evidence.screen_error(*error)))?;
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().map(|(_, value)| *value))
            .collect();
        screen_input(
            evidence,
            path.iter()
                .copied()
                .chain(query.iter().map(|(_, value)| *value)),
        )?;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let operation = Operation {
            id: read.id,
            template: read.route,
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
            overflow_overrides_status: false,
            sensitive: false,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: false,
            report_redirect: false,
            retry_config: retry::Config::default(),
        };
        let guarded;
        let operation = if require_complete {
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
                terminal_redirect: require_complete,
                target_lock,
                failure_rule: if require_complete && read.id == super::deletes::GET_CERT {
                    super::deletes::certificate_failure_rule()
                } else {
                    None
                },
                ..Options::with_sources(sources)
            },
            &path,
            query,
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let screen = |error: Error| Box::new(evidence.screen_error(error));
        let received = result.map_err(|failure| screen(failure.into_parts().0))?;
        let status = received.status;
        let in_use = if require_complete && !operation.success.contains(&status) {
            received.clean_receipt().and_then(|receipt| {
                let refusal = pool_in_use_refusal(&receipt, evidence)?;
                let source = receipt
                    .guard_source((), ReceiptClass::Ordinary, evidence)
                    .ok()
                    .and_then(|proof| proof.sources().ok().cloned())?;
                Some((refusal, PoolInUseSource(source)))
            })
        } else {
            None
        };
        let classified = if require_complete && read.id == super::deletes::GET_CERT {
            received.classify_with_source(
                read.id,
                operation.success,
                (true, false, operation.retry),
                &[],
                evidence,
            )
        } else {
            received.classify(
                read.id,
                operation.success,
                (true, false, operation.retry),
                false,
            )
        };
        classified.map_err(|error| {
            let mut error = *screen(received.with_absence(*error));
            if require_complete && read.id == super::deletes::GET_CERT {
                error = super::deletes::preserve_certificate_failure(error, status);
            }
            if let Some((in_use, source)) = in_use {
                error = error.with_outer_detail(in_use).with_receipt_detail(source);
            }
            Box::new(error)
        })?;
        Ok(received)
    }
}

fn decode_json_text(read: &Read, body: &[u8], evidence: &Evidence) -> Result<String, Box<Error>> {
    let text = if body.is_empty() {
        "null".into()
    } else {
        go_json(body).into_owned()
    };
    serde_json::from_str::<&RawValue>(&text)
        .map_err(|_| read.decode_error(evidence, DecodeError::MalformedJson))?;
    strict_json::validate(text.as_bytes(), &[], text.len())
        .map_err(|_| read.decode_error(evidence, DecodeError::InvalidShape))?;
    Ok(text)
}

pub(super) fn screen_input<'a>(
    evidence: &Evidence,
    values: impl IntoIterator<Item = &'a str>,
) -> Result<(), Box<Error>> {
    if values.into_iter().any(|text| evidence.text_reflects(text)) {
        return Err(invalid_input("request contains credential material"));
    }
    Ok(())
}
