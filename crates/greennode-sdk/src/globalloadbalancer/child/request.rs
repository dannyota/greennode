use super::*;
use crate::wire::product::{
    absence::AbsenceRoute,
    operation::{MalformedGuard, RefusedGuard, TerminalGuardRedirect},
    options::{Options, Sources},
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
            let sources = error
                .absence_sources(absence, path)
                .or_else(|| internal_error_sources(&reply, &op, base?, path, &self.0.evidence));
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
        let options = Options {
            sources: Sources::Declared(sources),
            ..Options::DEFAULT
        };
        match self
            .0
            .request_on_with_options(ctx, &op, (base, path, body), &options)
            .await
        {
            Ok(reply) if op.success.contains(&reply.status) => Ok(reply),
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
        sources: Sources::Declared(sources),
        terminal_redirect: true,
        ..Options::DEFAULT
    }
}

fn internal_error_sources(
    reply: &Response,
    operation: &Operation,
    base: &Base,
    path: &[&str],
    evidence: &Evidence,
) -> Option<SourceSet> {
    if reply.status != StatusCode::INTERNAL_SERVER_ERROR || !reply.reflection.is_clean() {
        return None;
    }
    let shape = Shape::Object(&[ShapeField {
        name: "code",
        shape: Shape::Any,
    }]);
    #[derive(Default, serde::Deserialize)]
    struct Code {
        code: Option<String>,
    }
    let envelope = reply
        .decode_projection(|body| decode_canonical::<Code>(operation, body, &shape))
        .ok()?;
    if envelope.code.as_deref() != Some("internal_error") {
        return None;
    }
    let mut parts = operation.template.split("{}");
    let mut rendered = parts.next()?.to_owned();
    for id in path {
        rendered.push_str(id);
        rendered.push_str(parts.next()?);
    }
    if parts.next().is_some() {
        return None;
    }
    let target = url::Url::parse(&base.route(&rendered, &[]).ok()?).ok()?;
    let classified = reply
        .classify_with_source(
            operation.id,
            operation.success,
            (true, true, operation.retry),
            &[StatusCode::INTERNAL_SERVER_ERROR],
            evidence,
        )
        .err()?;
    classified
        .classified_source()?
        .for_target(
            reply.status,
            operation.id,
            "GET",
            operation.template,
            &target,
        )?
        .sources()
        .ok()
        .cloned()
}
