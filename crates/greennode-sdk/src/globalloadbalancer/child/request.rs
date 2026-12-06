use super::*;
use crate::wire::product::{
    absence::AbsenceRoute,
    operation::{MalformedGuard, RefusedGuard, RequestTarget, TerminalGuardRedirect},
    options::{FailureRule, Options},
    output::PublicOutput,
    response,
    sender::Response,
};
use crate::wire::strict_json::{Shape, ShapeField};
use http::StatusCode;

pub(super) trait GuardModel: WireField + Serialize + PublicOutput {}

impl<T: WireField + Serialize + PublicOutput> GuardModel for T {}

impl Child<'_> {
    pub(super) async fn read_guard<T: GuardModel>(
        &mut self,
        ctx: &RequestContext,
        template: &'static str,
        path: &[&str],
        regional: bool,
        sources: &SourceSet,
    ) -> Result<Guarded<T>, Box<Error>> {
        match self
            .read_guard_reply(ctx, template, path, regional, sources)
            .await?
        {
            GuardReply::Present(value) => Ok(value),
            GuardReply::Absent { error, .. }
                if crate::wire::product::absence::is_not_found_diagnostic(&error)
                    && matches!(
                        self.0.id,
                        "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
                    )
                    && matches!(template, super::LISTENER | super::POOL) =>
            {
                Err(Box::new(
                    crate::wire::product::operation::unsafe_guard_response(self.0.id),
                ))
            }
            GuardReply::Absent { error, .. } => Err(error),
        }
    }

    pub(super) async fn read_guard_reply<T: GuardModel>(
        &mut self,
        ctx: &RequestContext,
        template: &'static str,
        path: &[&str],
        regional: bool,
        sources: &SourceSet,
    ) -> Result<GuardReply<T>, Box<Error>> {
        let op = guard_operation(self.0.id, template);
        let session = &self.0.client.session;
        let base = if regional {
            quote_request::Product::Regional.endpoint(session)
        } else {
            session.endpoints().global_load_balancer.as_ref()
        };
        let reply = self
            .0
            .request_on_with_options(ctx, &op, (base, path, None), &guard_options(sources))
            .await
            .map_err(|failure| {
                let error = failure.into_parts().0;
                if error.detail::<MalformedGuard>().is_some() {
                    return Box::new(error.with_outer_detail(DecodeError::MalformedJson));
                }
                if error.detail::<RefusedGuard>().is_some() {
                    return Box::new(error);
                }
                if error.api_error().is_some_and(|api| {
                    api.is_for_operation(self.0.id) && api.observed_status().is_none()
                }) && !error.has_identity(ErrorClass::InvalidInput)
                {
                    let invalid = self.invalid(DecodeError::InvalidShape);
                    Box::new(TerminalGuardRedirect::preserve(*invalid, &error))
                } else {
                    Box::new(error)
                }
            })?;
        if !reply.status.is_client_error()
            && !reply.status.is_server_error()
            && reply.status != StatusCode::OK
        {
            return Err(self.invalid(DecodeError::InvalidShape));
        }
        if reply.status != StatusCode::OK {
            let error = Box::new(if reply.status == StatusCode::INTERNAL_SERVER_ERROR {
                rejected_internal_error(&op, &reply)
            } else {
                reply.with_absence(rejected_response(&op, &reply, None, Some(PROVIDER_TEXT)))
            });
            let absence = AbsenceRoute::global(op.id, "GET", op.template);
            if template == super::PARENT
                && reply.status != StatusCode::INTERNAL_SERVER_ERROR
                && matches!(
                    self.0.id,
                    "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
                )
            {
                let result = error.glb_absence_sources(absence, path);
                let sources = match result {
                    Ok(sources) => sources,
                    Err(refusal) => {
                        return Err(Box::new(refusal.map_preflight(*error, |cause| {
                            crate::wire::product::operation::unsafe_guard_response(self.0.id)
                                .with_cause(cause)
                        })));
                    }
                };
                if let Some(sources) = sources {
                    if decide_with_sources(&self.0.evidence, &sources, |_| ()).is_err() {
                        return Err(Box::new(
                            crate::wire::product::operation::unsafe_guard_response(self.0.id),
                        ));
                    }
                    return Ok(GuardReply::Absent {
                        error: Box::new(crate::wire::product::absence::proven_not_found(
                            self.0.id,
                            &self.0.evidence,
                        )),
                        sources,
                    });
                }
                if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                    return Err(Box::new(
                        crate::wire::product::operation::unsafe_guard_response(self.0.id),
                    ));
                }
            }
            let report_500 = matches!(
                self.0.id,
                "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
            ) && matches!(template, super::LISTENER | super::POOL);
            let result = error.absence_sources(absence, path);
            let result = match result {
                Ok(sources) => sources,
                Err(refusal) => return Err(refusal.into_error(*error)),
            };
            let sources = match result {
                Some(sources) => Some(sources),
                None if reply.status == StatusCode::INTERNAL_SERVER_ERROR => match base {
                    Some(base) => {
                        match RequestTarget::new(base, op.id, Method::GET, op.template, path, &[]) {
                            Ok(target) => match error.declared_failure_sources(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                &target,
                                |body| report_500 || internal_error_body(&op, body),
                            ) {
                                Ok(sources) => sources,
                                Err(crate::error::terminal::LookupFailure::Refused) => {
                                    return Err(Box::new((*error).into_terminal()));
                                }
                                Err(crate::error::terminal::LookupFailure::Fresh(refusal)) => {
                                    return Err(Box::new(
                                        (*error).into_terminal().with_cause(*refusal),
                                    ));
                                }
                            },
                            Err(_) => None,
                        }
                    }
                    None => None,
                },
                None => None,
            };
            return match sources {
                Some(sources) => Ok(GuardReply::Absent { error, sources }),
                None => Err(error),
            };
        }
        if !reply.reflection.is_clean() || reply.clean_receipt().is_none() {
            #[cfg(any(test, feature = "test-support"))]
            reply.discard_flow();
            return Err(self.invalid(DecodeError::ReflectedCredential));
        }
        let value = reply.decode_source(&self.0.evidence, |body| {
            if body.is_empty() || super::super::wire::go_json(body).trim() == "null" {
                return Err(self.invalid(DecodeError::InvalidShape));
            }
            decode_canonical(&op, body, &T::SHAPE).map_err(|error| {
                self.invalid(
                    error
                        .detail::<DecodeError>()
                        .copied()
                        .unwrap_or(DecodeError::InvalidShape),
                )
            })
        })?;
        Ok(GuardReply::Present(value))
    }

    #[allow(clippy::result_large_err)]
    pub(super) async fn send<O: Serialize>(
        &mut self,
        ctx: &RequestContext,
        template: &'static str,
        method: Method,
        (path, body): (&[&str], Option<&Value>),
        sources: &SourceSet,
        partial: impl FnOnce(&Self) -> Option<O>,
    ) -> Result<Response, Failure<O>> {
        let op = write_operation(self.0.id, template, method);
        let base = self
            .0
            .client
            .session
            .endpoints()
            .global_load_balancer
            .as_ref();
        let options = Options::with_sources(sources);
        match self
            .0
            .request_on_with_options(ctx, &op, (base, path, body), &options)
            .await
        {
            Ok(reply) if op.success.contains(&reply.status) => Ok(reply),
            Ok(reply)
                if reply.status == StatusCode::NOT_FOUND
                    && matches!(
                        self.0.id,
                        "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
                    ) =>
            {
                Err(self
                    .0
                    .finish(Settlement::Unknown("request unconfirmed"), partial(self)))
            }
            Ok(reply) if reply.status.is_client_error() => Err(Failure::new(
                rejected_response(&op, &reply, None, Some(PROVIDER_TEXT)),
                None,
                WriteDispatch::MayHaveBeenSent,
            )),
            Ok(_) => Err(self
                .0
                .finish(Settlement::Unknown("request unconfirmed"), partial(self))),
            Err(failure) => Err(self.0.rejection_with_message(
                failure,
                partial(self),
                "request unconfirmed",
                Some(PROVIDER_TEXT),
            )),
        }
    }
}

pub(super) enum GuardReply<T> {
    Present(Guarded<T>),
    Absent {
        error: Box<Error>,
        sources: SourceSet,
    },
}

fn guard_options(sources: &SourceSet) -> Options<'_> {
    Options {
        terminal_redirect: true,
        failure_rule: FailureRule::statuses(&[StatusCode::INTERNAL_SERVER_ERROR], false),
        ..Options::with_sources(sources)
    }
}

fn rejected_internal_error(operation: &Operation, reply: &Response) -> Error {
    let classified = reply
        .classify(operation.id, &[], (true, true, operation.retry), false)
        .err();
    let status = (!response::reflects_credential_forms("500", &reply.credentials)).then_some(500);
    let safe = Error::from_api(crate::ApiError::without_fallback(
        operation.id,
        status,
        response::sanitize_error_text("ServerError", &reply.credentials),
        response::sanitize_error_text(PROVIDER_TEXT, &reply.credentials),
        false,
    ));
    match classified {
        Some(error) => safe.retaining_response_mapping(*error),
        None => safe,
    }
}

fn internal_error_body(operation: &Operation, body: &[u8]) -> bool {
    let shape = Shape::Object(&[ShapeField {
        name: "code",
        shape: Shape::Any,
    }]);
    #[derive(Default, serde::Deserialize)]
    struct Code {
        code: Option<String>,
    }
    decode_canonical::<Code>(operation, body, &shape)
        .is_ok_and(|envelope| envelope.code.as_deref() == Some("internal_error"))
}

#[cfg(test)]
mod declared_failure_tests {
    use super::*;

    #[test]
    fn child_guard_declares_only_500_as_a_failure_source() {
        let sources = SourceSet::default();
        let rule = guard_options(&sources).failure_rule.unwrap();
        assert!(rule.permits(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(!rule.permits(StatusCode::NOT_FOUND));
        assert!(!rule.permits(StatusCode::BAD_GATEWAY));
        assert!(!rule.permits_no_response());
    }

    #[test]
    fn internal_error_body_requires_the_canonical_string_code() {
        let operation = guard_operation("test.internal", super::super::PARENT);
        for (body, expected) in [
            (r#"{"code":"internal_error"}"#, true),
            (r#"{"code":"other"}"#, false),
            (r#"{"code":[]}"#, false),
            (r#"{"Code":"internal_error"}"#, false),
            (
                r#"{"code":"internal_error","code":"internal_error"}"#,
                false,
            ),
            ("{", false),
        ] {
            assert_eq!(internal_error_body(&operation, body.as_bytes()), expected);
        }
    }
}
