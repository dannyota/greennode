use super::*;
use crate::wire::product::{
    absence::AbsenceRoute,
    operation::{MalformedGuard, RefusedGuard, TerminalGuardRedirect},
    options::Options,
    output::PublicOutput,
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
            let error = Box::new(reply.with_absence(rejected_response(
                &op,
                &reply,
                None,
                Some(PROVIDER_TEXT),
            )));
            let absence = AbsenceRoute::global(op.id, "GET", op.template);
            if template == super::PARENT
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
                None => match base {
                    Some(base) => match internal_error_sources(
                        &reply,
                        &op,
                        base,
                        path,
                        &self.0.evidence,
                        report_500,
                    ) {
                        Ok(sources) => sources,
                        Err(refusal) => {
                            return Err(Box::new((*error).into_terminal().with_cause(*refusal)));
                        }
                    },
                    None => None,
                },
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
        ..Options::with_sources(sources)
    }
}

fn internal_error_sources(
    reply: &Response,
    operation: &Operation,
    base: &Base,
    path: &[&str],
    evidence: &Evidence,
    report_500: bool,
) -> Result<Option<SourceSet>, Box<Error>> {
    if reply.status != StatusCode::INTERNAL_SERVER_ERROR || !reply.reflection.is_clean() {
        return Ok(None);
    }
    if !report_500 {
        let shape = Shape::Object(&[ShapeField {
            name: "code",
            shape: Shape::Any,
        }]);
        #[derive(Default, serde::Deserialize)]
        struct Code {
            code: Option<String>,
        }
        let Ok(envelope) =
            reply.decode_projection(|body| decode_canonical::<Code>(operation, body, &shape))
        else {
            return Ok(None);
        };
        if envelope.code.as_deref() != Some("internal_error") {
            return Ok(None);
        }
    }
    let mut parts = operation.template.split("{}");
    let Some(mut rendered) = parts.next().map(str::to_owned) else {
        return Ok(None);
    };
    for id in path {
        let Some(suffix) = parts.next() else {
            return Ok(None);
        };
        rendered.push_str(id);
        rendered.push_str(suffix);
    }
    if parts.next().is_some() {
        return Ok(None);
    }
    let Some(target) = base
        .route(&rendered, &[])
        .ok()
        .and_then(|url| url::Url::parse(&url).ok())
    else {
        return Ok(None);
    };
    let Some(classified) = reply
        .classify_with_source(
            operation.id,
            operation.success,
            (true, true, operation.retry),
            &[StatusCode::INTERNAL_SERVER_ERROR],
            evidence,
        )
        .err()
    else {
        return Ok(None);
    };
    let source = match classified.classified_source() {
        Ok(source) => source,
        Err(_) => return Err(Box::new((*classified).into_terminal())),
    };
    let Some(source) = source else {
        return Ok(None);
    };
    let Some(source) = source.for_target(
        reply.status,
        operation.id,
        "GET",
        operation.template,
        &target,
    ) else {
        return Ok(None);
    };
    Ok(Some(source.sources()?.clone()))
}
