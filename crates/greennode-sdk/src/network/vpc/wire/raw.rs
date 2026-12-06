use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::value::RawValue;

use crate::endpoint::Base;
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    guard::SourceSet,
    operation::{self, Operation, RouteAuth},
    options::Options,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json;
use crate::{Error, ErrorClass, RequestContext};

use super::{CAP, Read, Style, read_deadline};

const WITHHELD: &str = "security group response withheld";

struct FallbackSource(SourceSet);

impl crate::error::ReceiptDetail for FallbackSource {}

pub(in crate::network::vpc) fn fallback_sources(
    error: &Error,
) -> Result<Option<&SourceSet>, crate::error::terminal::Refused> {
    Ok(error
        .receipt_detail::<FallbackSource>()?
        .map(|source| &source.0))
}

pub(in crate::network::vpc) fn attach_fallback_source(
    error: Error,
    reply: &Response,
    operation: &Operation,
    (base, path): (&Base, &[&str]),
    rules: (bool, bool, Retry),
    evidence: &Evidence,
) -> Error {
    if error.receipt_refused() || !reply.status.is_server_error() {
        return error;
    }
    let Some(target) = response_target(base, operation.template, path) else {
        return error;
    };
    let Some(classified) = reply
        .classify_with_source(
            operation.id,
            operation.success,
            rules,
            &[reply.status],
            evidence,
        )
        .err()
    else {
        return error;
    };
    let classified = match classified.classified_source() {
        Ok(Some(classified)) => classified,
        Ok(None) => return error,
        Err(crate::error::terminal::Refused) => {
            return error.with_cause((*classified).into_terminal());
        }
    };
    let Some(proof) = classified.for_target(
        reply.status,
        operation.id,
        operation.method.as_str(),
        operation.template,
        &target,
    ) else {
        return error;
    };
    match proof.sources() {
        Ok(sources) => error.with_receipt_detail(FallbackSource(sources.clone())),
        Err(refusal) => error.with_cause(*refusal),
    }
}

pub(in crate::network::vpc) struct RawRead<'a> {
    pub(in crate::network::vpc) session: &'a crate::config::Session,
    pub(in crate::network::vpc) ctx: &'a RequestContext,
    pub(in crate::network::vpc) evidence: &'a mut Evidence,
    pub(in crate::network::vpc) project: Option<&'a str>,
    pub(in crate::network::vpc) gate: Option<&'a dyn crate::wire::product::decision::Gate>,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl RawRead<'_> {
    fn screen(&self, error: Error) -> Error {
        self.evidence.screen_error(error)
    }

    fn invalid(&self, read: Read) -> Error {
        self.screen(read.invalid())
    }

    pub(in crate::network::vpc) async fn request<T: serde::Serialize>(
        &mut self,
        read: Read,
        ids: &[&str],
        query: &[(&str, &str)],
        options: &Options<'_>,
        decode: impl FnOnce(&str) -> Result<T, ()>,
    ) -> Result<T, Error> {
        let reply = self.response(read, ids, query, options).await?;
        crate::network::wire_fields::decode_accepted(&reply, self.evidence, |body, evidence| {
            let raw = text(body, read, evidence)?;
            decode(&raw).map_err(|()| evidence.screen_error(read.invalid()))
        })
    }

    pub(in crate::network::vpc) async fn response(
        &mut self,
        read: Read,
        ids: &[&str],
        query: &[(&str, &str)],
        options: &Options<'_>,
    ) -> Result<Response, Error> {
        let reflects_inputs = |evidence: &Evidence| {
            ids.iter().any(|id| evidence.id_reflects(id))
                || query.iter().any(|(_, value)| evidence.text_reflects(value))
        };
        if reflects_inputs(self.evidence) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let session = self.session;
        let ctx = self.ctx;
        let scoped;
        let ctx = if read.style == Style::Plain {
            ctx
        } else {
            scoped = ctx.child_with_deadline(session.clock().monotonic_now() + read_deadline());
            &scoped
        };
        let project = match self.project {
            Some(project) => project.to_owned(),
            None => session
                .require_project_id_with_evidence(ctx, self.evidence)
                .await
                .map_err(|err| self.screen(*err))?,
        };
        if self.evidence.id_reflects(&project) || reflects_inputs(self.evidence) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .collect();
        let base = session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime_with_gate(ctx, &mut jitter, self.gate)
            .map_err(|err| self.screen(*err))?;
        let protected = read.style != Style::Plain;
        let operation = Operation {
            id: read.id,
            template: read.template,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK],
            cap: CAP,
            allow_recovery: true,
            allow_empty: !protected,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: protected,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: protected,
            report_redirect: protected,
            retry_config: retry::Config::default(),
        };
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            options,
            &path,
            query,
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            self.evidence,
        )
        .await
        .map_err(|err| {
            let err = err.into_parts().0;
            if protected {
                if err.is_body_too_large() {
                    return self.screen(read.protected_invalid()).with_body_too_large();
                }
                if let Some(api) = err.api_error()
                    && api.is_for_operation(read.id)
                    && let Some(status) = api.observed_status()
                {
                    return self.screen(
                        read.api(Some(status), api.code(), WITHHELD, api.retryable())
                            .retaining_response_mapping(err),
                    );
                }
            }
            self.screen(err)
        })?;
        if reply.status == StatusCode::OK {
            return Ok(reply);
        }
        let rules = (true, false, operation.retry);
        let Err(error) = reply.classify_normalized_json(read.id, operation.success, rules) else {
            return Err(self.invalid(read));
        };
        let error = if protected && let Some(api) = error.api_error() {
            read.api(api.observed_status(), api.code(), WITHHELD, api.retryable())
                .retaining_response_mapping(*error)
        } else {
            *error
        };
        let error = if read.fallback_server_error && query.is_empty() {
            attach_fallback_source(
                error,
                &reply,
                &operation,
                (base, &path),
                rules,
                self.evidence,
            )
        } else {
            error
        };
        Err(self.screen(error))
    }
}

fn response_target(base: &Base, template: &str, path: &[&str]) -> Option<url::Url> {
    let mut parts = template.split("{}");
    let mut rendered = parts.next()?.to_owned();
    for id in path {
        rendered.push_str(id);
        rendered.push_str(parts.next()?);
    }
    if parts.next().is_some() {
        return None;
    }
    url::Url::parse(&base.route(&rendered, &[]).ok()?).ok()
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
pub(in crate::network::vpc) fn text(
    body: &[u8],
    read: Read,
    evidence: &Evidence,
) -> Result<String, Error> {
    validate_text(go_json(body).into_owned(), read, evidence)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn validate_text(text: String, read: Read, evidence: &Evidence) -> Result<String, Error> {
    let protected = read.style != Style::Plain;
    if text.is_empty() {
        return if protected {
            Err(evidence.screen_error(read.protected_invalid()))
        } else {
            Ok("null".into())
        };
    }
    let raw = serde_json::from_str::<&RawValue>(&text)
        .map_err(|_| evidence.screen_error(read.syntax()))?;
    strict_json::validate(raw.get().as_bytes(), &[], raw.get().len()).map_err(|_| {
        evidence.screen_error(if protected {
            read.protected_invalid()
        } else {
            read.invalid()
        })
    })?;
    if protected && evidence.text_reflects(&text) {
        return Err(evidence.screen_error(read.protected_invalid()));
    }
    Ok(text)
}
