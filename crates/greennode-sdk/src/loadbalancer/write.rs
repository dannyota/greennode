use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::wire::product::{
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    operation::{self, Operation, RouteAuth},
    options::{FailureRule, Options},
    redirect::{Classification, Retry},
    response, retry,
    sender::Response,
};
use crate::{ApiError, Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

use super::Client;
use super::wire::{invalid_input, screen_input};

pub(super) struct Write {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) method: Method,
    pub(super) success: &'static [StatusCode],
    pub(super) sensitive: bool,
    pub(super) report_redirect: bool,
}

impl Client {
    #[expect(
        clippy::result_large_err,
        reason = "Keeps write dispatch in the public Failure type"
    )]
    pub(super) async fn send_once<O>(
        &self,
        ctx: &RequestContext,
        request: &Write,
        ids: &[&str],
        body: impl Serialize,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Response, Failure<O>> {
        let session = &self.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let project = session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| not_sent(evidence.screen_error(*error)))?;
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .collect();
        screen_input(evidence, path.iter().copied()).map_err(|error| not_sent(*error))?;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let mut encoded = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *encoded, &body)
            .map_err(|_| not_sent(*invalid_input("cannot encode request")))?;
        let op = Operation {
            id: request.id,
            template: request.route,
            method: request.method.clone(),
            class: Classification::Write,
            retry: Retry::Once,
            success: request.success,
            cap: 8 << 20,
            allow_recovery: false,
            allow_empty: true,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: request.sensitive,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: false,
            report_redirect: request.report_redirect,
            retry_config: retry::Config::default(),
        };
        let result = operation::execute_raw(
            runtime,
            base,
            &op,
            &Options {
                receipt_policy: if request.sensitive {
                    crate::wire::product::guard::ReceiptPolicy::Transport
                } else {
                    crate::wire::product::guard::ReceiptPolicy::All
                },
                ..Options::with_sources(sources)
            },
            &path,
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::from_owner(encoded),
            evidence,
        )
        .await;
        let reply = result.map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            Failure::new(evidence.screen_error(error), None, dispatch)
        })?;
        Ok(reply)
    }
}

#[expect(
    clippy::result_large_err,
    reason = "Keeps write dispatch in the public Failure type"
)]
pub(super) fn reject<O>(
    request: &Write,
    reply: &Response,
    evidence: &Evidence,
    fixed_message: Option<&str>,
) -> Result<(), Failure<O>> {
    let status = reply.status;
    if request.success.contains(&status) {
        return Ok(());
    }
    reply
        .classify(
            request.id,
            request.success,
            (true, false, Retry::Once),
            false,
        )
        .map(drop)
        .map_err(|error| {
            let error = if let Some(message) = fixed_message {
                let code = error.api_error().map_or("", ApiError::code);
                api(request.id, Some(status), code, message, evidence)
            } else {
                evidence.screen_error(*error)
            };
            Failure::new(
                reply.with_absence(error),
                None,
                WriteDispatch::MayHaveBeenSent,
            )
        })
}

pub(super) fn busy_rule() -> Option<FailureRule> {
    FailureRule::range(
        StatusCode::BAD_REQUEST,
        StatusCode::from_u16(499).ok()?,
        false,
    )
    .map(FailureRule::preserve_response_error)
}

pub(super) fn busy_capture_failure(
    reply: &Response,
    error: &Error,
    evidence: &Evidence,
    busy: impl FnOnce(&[u8], &Evidence) -> bool,
) -> Option<Box<Error>> {
    if !reply.status.is_client_error() || !error.receipt_refused() {
        return None;
    }
    let receipt = reply.clean_receipt()?;
    if !busy(receipt.body(), evidence) {
        return None;
    }
    receipt
        .guard_source((), ReceiptClass::Ordinary, evidence)
        .err()
}

impl Client {
    pub(super) fn fallback_sources(
        &self,
        error: &Error,
        (operation, method, route, ids): (&'static str, Method, &'static str, &[(&str, &str)]),
        (project, evidence): (Option<&str>, &Evidence),
        predicate: impl FnOnce(StatusCode, &[u8], &Evidence) -> bool,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        error.check_receipt_refusal()?;
        let Some(status) = error
            .api_error()
            .and_then(ApiError::observed_response_status)
            .and_then(|status| StatusCode::from_u16(status).ok())
            .filter(StatusCode::is_client_error)
        else {
            return Ok(None);
        };
        let Some(project) = project else {
            return Ok(None);
        };
        let Some(base) = self.session.endpoints().vlb.as_ref() else {
            return Ok(None);
        };
        let path: Vec<_> = std::iter::once(project)
            .chain(ids.iter().map(|(_, id)| *id))
            .collect();
        let target = operation::RequestTarget::new(base, operation, method, route, &path, &[])?;
        error.declared_failure_sources(status, &target, |body| predicate(status, body, evidence))
    }
}

pub(super) fn api(
    operation: &'static str,
    status: Option<StatusCode>,
    code: &str,
    message: &str,
    evidence: &Evidence,
) -> Error {
    use crate::error::SafeText;
    evidence.screen_error(Error::from_api(ApiError::without_fallback(
        operation,
        status.map(|status| status.as_u16()),
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    )))
}

pub(super) fn advise<O>(failure: Failure<O>, message: &str, evidence: &Evidence) -> Failure<O> {
    let (error, _, dispatch) = failure.into_parts();
    if dispatch != WriteDispatch::MayHaveBeenSent
        || error
            .api_error()
            .and_then(ApiError::observed_status)
            .is_some_and(|status| (400..500).contains(&status))
    {
        return Failure::new(error, None, dispatch);
    }
    let advice = response::sanitize_error_text(message, evidence.credentials());
    Failure::new(
        error.with_outer_detail(RecoveryAdvice::new(advice.as_str())),
        None,
        dispatch,
    )
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}
