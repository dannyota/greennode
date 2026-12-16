pub(crate) use super::evidence::SentCredentials;
use super::response::{ProjectDiscovery, Screen};
use super::{redirect, retry, unauthorized};
use crate::wire::{
    connection::{OneSendClient, PooledClient},
    send,
};
use crate::{Clock, CredentialsProvider, RequestContext, Secret, Token};
use bytes::Bytes;
use http::{HeaderMap, Method};
use std::{future::Future, pin::Pin};
use tokio::time::Instant;
use url::Url;
mod auth;
mod credentials;
mod exchange;
use exchange::Evidence;
pub(super) use exchange::run;
mod reserved;
mod response_body;
mod screening;
pub(super) use screening::RouteInputs;
mod uri;
pub(in crate::wire::product) use auth::acquire_bearer;
use auth::{
    active_request_context, before_attempt, before_credential, locked_refusal,
    refuse_decision_redirect, unauthorized_action, unauthorized_decision,
};
use credentials::attempt_headers;
use uri::redirect_target;
pub(super) use uri::uri_reflects_credential_forms;
pub(crate) struct BearerToken {
    pub(crate) token: Token,
    pub(crate) obtained_at: Option<unauthorized::ObtainedAt>,
    pub(crate) signin_credentials: Option<std::sync::Arc<super::evidence::SigninManifest>>,
}
pub(crate) trait BearerSource: Send + Sync {
    fn refreshable(&self) -> bool {
        true
    }
    fn token<'a>(
        &'a self,
        ctx: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>>;
    fn rejected<'a>(
        &'a self,
        ctx: &'a RequestContext,
        sent: &'a Secret,
        evict: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>>;
}
pub(crate) struct PublicSource<'a>(pub(crate) &'a dyn CredentialsProvider);
impl BearerSource for PublicSource<'_> {
    fn token<'a>(
        &'a self,
        ctx: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            Ok(BearerToken {
                token: self
                    .0
                    .token(ctx)
                    .await
                    .map_err(|_| crate::Error::provider_failed())?,
                obtained_at: None,
                signin_credentials: None,
            })
        })
    }
    fn rejected<'a>(
        &'a self,
        ctx: &'a RequestContext,
        sent: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .invalidate(ctx, sent)
                .await
                .map_err(|_| crate::Error::provider_failed())
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) enum Auth<'a> {
    Bearer(&'a dyn BearerSource),
    Key,
    None,
}
pub(crate) type ResponseGuard = fn(
    &'static str,
    http::StatusCode,
    &[u8],
    &SentCredentials,
    &SentCredentials,
    Screen,
    &super::response::ScanBudget,
) -> Option<Box<crate::Error>>;

pub(crate) struct Operation<'a> {
    pub(crate) guard: Option<&'static str>,
    pub(crate) pacing: Option<&'a super::options::Pacing>,
    pub(crate) project_discovery: Option<ProjectDiscovery>,
    pub(crate) catalogue_stream: bool,
    pub(crate) response_guard: Option<(&'static str, ResponseGuard)>,
    pub(crate) attempt_check: Option<super::options::AttemptCheck<'a>>,
    pub(crate) method: Method,
    pub(crate) class: redirect::Classification,
    pub(crate) retry: redirect::Retry,
    pub(crate) no_redirect: bool,
    pub(crate) report_redirect: bool,
    pub(crate) keep_status: bool,
    pub(crate) allow_recovery: bool,
    pub(crate) cap: usize,
    pub(crate) encoding: send::Encoding,
    pub(crate) retry_config: retry::Config,
}
pub(crate) struct CredentialHeader {
    pub(crate) name: http::HeaderName,
    pub(crate) value: Secret,
    pub(crate) bearer: bool,
}
pub(crate) struct Request {
    pub(crate) url: Url,
    pub(crate) headers: HeaderMap,
    pub(crate) credentials: Vec<CredentialHeader>,
    pub(crate) body: Bytes,
}
#[must_use = "inspect the receipt or explicitly discard a screened acknowledgement"]
pub(crate) struct Response {
    pub(crate) status: http::StatusCode,
    pub(crate) headers: HeaderMap,
    body: zeroize::Zeroizing<Vec<u8>>,
    original_body: Option<zeroize::Zeroizing<Vec<u8>>>,
    body_cap: usize,
    pub(super) work: super::response::ScanBudget,
    pub(super) approval: Option<(super::evidence::SharedIndex, u64)>,
    pub(crate) credentials: SentCredentials,
    pub(crate) reflection: Screen,
    clean_peer: bool,
    pub(super) terminal_guard_redirect: bool,
    receipt_screen: Screen,
    receipt_policy: super::guard::ReceiptPolicy,
    pub(super) receipt: super::guard::ReceiptSlot,
    project_output: bool,
    write_response: bool,
    transport_screen: std::sync::OnceLock<Screen>,
    pub(super) request: Option<super::absence::RequestIdentity>,
    pub(super) failure_rule: Option<super::options::FailureRule>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) flow: super::exit::flow::ReplyDisposition,
}
crate::error::debug_record!(Response unit without_detail);

#[derive(Debug)]
pub(crate) enum Error {
    Context(crate::ContextEnd),
    ActiveRequestContext(crate::ContextEnd),
    BodyContext(crate::ContextEnd),
    Provider(Box<crate::Error>),
    Invalidation(Box<crate::Error>),
    Send(send::Error),
    Redirect(redirect::Refusal),
    InvalidRequest,
}
#[derive(Debug)]
pub(crate) struct Failure {
    pub(super) terminal_guard_redirect: bool,
    pub(crate) error: Error,
    pub(crate) status: Option<http::StatusCode>,
    pub(crate) dispatch: crate::WriteDispatch,
    pub(crate) credentials: SentCredentials,
    pub(super) no_response: Option<Box<super::absence::NoResponseProof>>,
}
impl Failure {
    pub(crate) fn into_failure<T>(self, error: crate::Error) -> crate::Failure<T> {
        let error = match self.error {
            Error::Provider(provider) | Error::Invalidation(provider) => *provider,
            _ => error,
        };
        let error = match self.status {
            Some(status) => error.with_http_status(status),
            None => error,
        };
        crate::Failure::new(error, None, self.dispatch)
    }
}
pub(crate) trait Sleeper: Send + Sync {
    fn sleep(&self, duration: std::time::Duration)
    -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    #[cfg(test)]
    fn record_write_attempt(&self) {}
}
async fn bounded<T, F: Future<Output = T>>(
    ctx: &RequestContext,
    clock: &dyn Clock,
    make_future: impl FnOnce() -> F,
) -> Result<T, Error> {
    if let Some(end) = ctx.check(clock) {
        return Err(Error::Context(end));
    }
    let mut end = Box::pin(ctx.wait(clock));
    let mut future = Box::pin(make_future());
    std::future::poll_fn(|cx| {
        if let Some(end) = ctx.check(clock) {
            return std::task::Poll::Ready(Err(Error::Context(end)));
        }
        if let std::task::Poll::Ready(end) = end.as_mut().poll(cx) {
            return std::task::Poll::Ready(Err(Error::Context(end)));
        }
        match future.as_mut().poll(cx) {
            std::task::Poll::Ready(value) => std::task::Poll::Ready(match ctx.check(clock) {
                Some(end) => Err(Error::Context(end)),
                None => Ok(value),
            }),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    })
    .await
}
pub(crate) struct Clients {
    pub(crate) pooled: PooledClient,
    pub(crate) one_send: OneSendClient,
}

pub(crate) struct Runtime<'a> {
    pub(crate) client: &'a Clients,
    pub(crate) ctx: &'a RequestContext,
    pub(crate) configured_credentials: Option<&'a SentCredentials>,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) deadline: Instant,
    pub(crate) sleeper: &'a dyn Sleeper,
    pub(crate) discovery: Option<&'a crate::discovery::Discovery>,
    pub(crate) jitter: &'a mut (dyn FnMut() -> u64 + Send),
}

async fn run_inner(
    runtime: Runtime<'_>,
    op: &Operation<'_>,
    auth: Auth<'_>,
    request: &Request,
    route_inputs: RouteInputs<'_>,
    evidence: &mut Evidence,
) -> Result<reserved::Exchange, Error> {
    let sent = &mut evidence.sent;
    let reflection = &mut evidence.reflection;
    let Runtime {
        client,
        ctx,
        clock,
        deadline,
        sleeper,
        discovery,
        jitter,
        configured_credentials: _,
    } = runtime;
    if request.url.scheme() != "https"
        || request.url.host().is_none()
        || !request.url.username().is_empty()
        || request.url.password().is_some()
        || request.url.fragment().is_some()
        || crate::endpoint::Base::parse(&request.url[..url::Position::AfterPath]).is_err()
        || request.headers.iter().any(|(name, value)| {
            value.is_sensitive()
                || matches!(
                    name.as_str(),
                    "authorization"
                        | "proxy-authorization"
                        | "cookie"
                        | "x-api-key"
                        | "api-key"
                        | "x-auth-token"
                        | "x-access-token"
                        | "x-api-token"
                )
        })
        || (matches!(auth, Auth::None) && !request.credentials.is_empty())
        || (matches!(auth, Auth::Key) && request.credentials.is_empty())
        || route_inputs.reflects_with(&super::response::BodyMatcher::new(
            &reflection.transport_only(),
            route_inputs.input_bytes(),
        ))
    {
        return Err(Error::InvalidRequest);
    }
    let client = if matches!(op.class, redirect::Classification::Read)
        && matches!(op.retry, redirect::Retry::Repeatable)
    {
        client.pooled.as_client()
    } else {
        client.one_send.as_client()
    };
    let ctx = ctx.child_with_deadline(deadline);
    let deadline = ctx.deadline().ok_or(Error::InvalidRequest)?;
    before_credential(&route_inputs, discovery, (op, &request.url))?;
    let mut bearer = match auth {
        Auth::Bearer(source) => Some(acquire_bearer(&ctx, clock, source, reflection).await?),
        _ => None,
    };
    let terminal_redirect = route_inputs.terminal_redirect(op);
    let mut recovered = false;
    let mut write_401 = false;
    let mut write_possible = false;
    let mut attempt = 0usize;
    'attempt: loop {
        if let Some(token) = &bearer {
            reflection.record_product_credential(&token.token.access_token);
            reflection.record_bearer(&token.token.access_token);
        }
        if let Some(manifest) = bearer
            .as_mut()
            .and_then(|value| value.signin_credentials.take())
        {
            let mut admitted = SentCredentials::default();
            admitted
                .import_manifest(&manifest)
                .map_err(Error::Provider)?;
            reflection.extend(&admitted);
            sent.extend(&admitted);
        }
        before_attempt(&route_inputs, (op, &request.url))?;
        if let Some(lock) = route_inputs.target_lock {
            let token = bearer.as_ref().ok_or(Error::InvalidRequest)?;
            let (operation, route) = route_inputs.descriptor.ok_or(Error::InvalidRequest)?;
            if let Err(error) = lock.check(
                (operation, &op.method, route, &request.url, &request.body),
                &token.token.access_token,
                route_inputs.sources,
                discovery,
                false,
            ) {
                if write_401 && !write_possible {
                    evidence.status = Some(http::StatusCode::UNAUTHORIZED);
                }
                return Err(locked_refusal(error, operation, write_401, write_possible));
            }
        }
        evidence.status = None;
        let (headers, header_credentials) = attempt_headers(request, bearer.as_ref())?;
        let mut outgoing_credentials = sent.clone();
        outgoing_credentials.extend(&header_credentials);
        reflection.extend(&header_credentials);
        let mut credentials = reflection.clone();
        credentials.extend(&outgoing_credentials);
        let mut url = request.url.clone();
        let mut visited = std::collections::HashSet::new();
        visited.insert(url.clone());
        let mut hops = 0usize;
        loop {
            evidence.status = None;
            if let Some(pacing) = op.pacing {
                bounded(&ctx, clock, || pacing.before_send(&ctx, clock))
                    .await?
                    .map_err(Error::Context)?;
            }
            let mut outgoing = http::Request::builder()
                .method(op.method.clone())
                .uri(url.as_str())
                .body(http_body_util::Full::new(request.body.clone()))
                .map_err(|_| Error::InvalidRequest)?;
            *outgoing.headers_mut() = headers.clone();
            let notify = |status| {
                if let Some(observer) = route_inputs.dispatch_observer {
                    (observer.0)(&credentials, status);
                }
            };
            let mut observed = send::Evidence::default();
            if route_inputs.dispatch_observer.is_some() {
                observed.on_dispatch = Some(&notify);
            }
            #[cfg(test)]
            if matches!(op.class, redirect::Classification::Write) {
                observed.attempt_counter = Some(sleeper);
            }
            let mut redirect = None;
            let read_body = |status, headers: &HeaderMap| {
                redirect = redirect::response_target(
                    status,
                    headers,
                    terminal_redirect,
                    op.retry,
                    op.report_redirect,
                    |location| {
                        redirect_target(&url, op, hops, &visited, location, auth, &credentials)
                    },
                );
                redirect.is_none()
            };
            let attempt_request = send::admit(outgoing, &credentials, &outgoing_credentials, false)
                .map_err(|_| Error::InvalidRequest)?;
            screening::validate_attempt(
                op,
                request,
                route_inputs,
                auth,
                &credentials,
                &outgoing_credentials,
                (discovery, &url, &headers, hops != 0),
            )?;
            before_attempt(&route_inputs, (op, &url))?;
            if let Some(lock) = route_inputs.target_lock {
                let token = bearer.as_ref().ok_or(Error::InvalidRequest)?;
                let (operation, route) = route_inputs.descriptor.ok_or(Error::InvalidRequest)?;
                if let Err(error) = lock.check(
                    (operation, &op.method, route, &url, &request.body),
                    &token.token.access_token,
                    route_inputs.sources,
                    discovery,
                    true,
                ) {
                    if write_401 && !write_possible {
                        evidence.status = Some(http::StatusCode::UNAUTHORIZED);
                    }
                    return Err(locked_refusal(error, operation, write_401, write_possible));
                }
            }
            let target_handoff = match (
                route_inputs.target_lock,
                bearer.as_ref(),
                route_inputs.descriptor,
            ) {
                (Some(lock), Some(token), Some((operation, route))) => {
                    Some(super::target_lock::Handoff::new(
                        lock,
                        (operation, &op.method, route, &url, &request.body),
                        &token.token.access_token,
                        route_inputs.sources,
                        discovery,
                    ))
                }
                (None, _, _) => None,
                _ => return Err(Error::InvalidRequest),
            };
            #[cfg(test)]
            if let Some(hook) = route_inputs.before_handoff {
                hook();
            }
            evidence.direct_attempt = url == request.url;
            let result = bounded(&ctx, clock, || {
                sent.extend(&header_credentials);
                if let Some(slot) = route_inputs.password_slot {
                    super::exit::observe_operation_password(slot);
                }
                send::once_with_evidence(
                    client,
                    attempt_request
                        .with_sources(route_inputs.sources)
                        .with_target_handoff(target_handoff),
                    op.cap,
                    op.encoding,
                    clock,
                    deadline,
                    (&mut observed, read_body),
                )
            })
            .await;
            if matches!(&result, Ok(Err(send::Error::CredentialAdmission)))
                && let Some(lock) = route_inputs.target_lock
                && let Err(error) = lock.before_credential(discovery)
            {
                if write_401 && !write_possible {
                    evidence.status = Some(http::StatusCode::UNAUTHORIZED);
                }
                let operation = route_inputs
                    .descriptor
                    .map_or("", |descriptor| descriptor.0);
                return Err(locked_refusal(error, operation, write_401, write_possible));
            }
            if route_inputs.target_lock.is_some()
                && matches!(op.class, redirect::Classification::Write)
                && (observed.started || observed.status.is_some())
            {
                if observed.status == Some(http::StatusCode::UNAUTHORIZED) {
                    write_401 = true;
                } else {
                    write_possible = true;
                }
            }
            if let Some(status) = observed.status {
                evidence.terminal_guard_redirect |=
                    terminal_redirect && redirect::is_redirect(status);
                evidence.status = Some(status);
            }
            if evidence.dispatch == crate::WriteDispatch::NotSent
                && observed.started
                && !matches!(
                    result,
                    Ok(Err(send::Error::Transport(
                        retry::SendFailure::FailedDial,
                        _
                    )))
                )
            {
                evidence.dispatch = crate::WriteDispatch::MayHaveBeenSent;
            }
            let mut result = result.map_err(|error| match error {
                Error::Context(end) if observed.status.is_some() => Error::BodyContext(end),
                Error::Context(end) if observed.attempted => Error::ActiveRequestContext(end),
                _ => error,
            })?;
            if let Some(redirect) = redirect {
                match redirect {
                    Ok(target) => {
                        url = target;
                        hops += 1;
                        visited.insert(url.clone());
                        continue;
                    }
                    Err(refusal) => {
                        if !terminal_redirect
                            && op.method == Method::GET
                            && matches!(op.retry, redirect::Retry::Repeatable)
                            && let Some(delay) = retry::decide(
                                op.retry,
                                attempt,
                                &op.retry_config,
                                retry::Outcome::Send(retry::SendFailure::PossiblySent),
                                retry::system_time(clock.utc_now()).ok_or(Error::InvalidRequest)?,
                                jitter(),
                            )
                        {
                            evidence.status = None;
                            bounded(&ctx, clock, || sleeper.sleep(delay))
                                .await
                                .map_err(active_request_context)?;
                            attempt += 1;
                            continue 'attempt;
                        }
                        return Err(Error::Redirect(refusal));
                    }
                }
            }
            let original_body = reserved::malformed_view(&mut result, auth, op);
            let reply_budget =
                super::response::reply_budget(result.as_ref().map_or(0, |reply| reply.body.len()));
            let body_reflection = result.as_ref().map_or(Screen::Indeterminate, |reply| {
                op.screen_reply(
                    matches!(auth, Auth::None),
                    reply,
                    reflection,
                    sent,
                    &reply_budget,
                    original_body.as_deref().map(Vec::as_slice),
                )
            });
            let refused = op.guard.filter(|_| {
                op.project_discovery.is_none() && result.is_ok() && !body_reflection.is_clean()
            });
            let callback_refusal = if refused.is_none()
                && let Ok(reply) = &result
            {
                op.refuse_before_retry(reply, body_reflection, reflection, sent, &reply_budget)
            } else {
                None
            };
            if let Ok(reply) = &result {
                refuse_decision_redirect(&route_inputs, reply.status)?;
            }
            let is_401 = match &result {
                Ok(reply) => reply.status == http::StatusCode::UNAUTHORIZED,
                Err(error) => {
                    (op.keep_status || matches!(error.kind(), send::Error::BodyTooLarge))
                        && error
                            .observed()
                            .is_some_and(|head| head.status == http::StatusCode::UNAUTHORIZED)
                }
            };
            if is_401 {
                let decision = unauthorized_decision(
                    auth,
                    bearer.as_ref(),
                    op,
                    result.is_err() || refused.is_some() || callback_refusal.is_some(),
                    recovered,
                    clock,
                );
                let can_resend =
                    decision.resend && matches!(auth, Auth::Bearer(source) if source.refreshable());
                let can_restart = decision.rejected.is_some()
                    && result.is_ok()
                    && refused.is_none()
                    && callback_refusal.is_none()
                    && matches!(auth, Auth::Bearer(source) if source.refreshable());
                let action = unauthorized_action(&route_inputs, can_restart, decision.resend);
                let restarting = matches!(
                    action,
                    Some(super::target_lock::UnauthorizedAction::Restart)
                );
                let resending = can_resend
                    && action.is_none_or(|action| {
                        matches!(action, super::target_lock::UnauthorizedAction::Active)
                    });
                evidence.status = evidence.status.filter(|_| !resending);
                if let (Auth::Bearer(source), Some(sent)) = (auth, decision.rejected) {
                    let rejected = match bounded(&ctx, clock, || {
                        source.rejected(&ctx, sent, decision.invalidate.is_some())
                    })
                    .await
                    {
                        Ok(result) => result,
                        Err(Error::Context(end)) => Err(end.into()),
                        Err(error) => return Err(error),
                    };
                    rejected.map_err(|error| {
                        if resending || restarting {
                            Error::Provider(Box::new(error))
                        } else {
                            Error::Invalidation(Box::new(error))
                        }
                    })?;
                }
                if restarting {
                    return Err(Error::Provider(Box::new(crate::Error::new(
                        crate::ErrorClass::Auth,
                    ))));
                }
                if route_inputs.target_lock.is_some() && write_possible && !resending {
                    let operation = route_inputs
                        .descriptor
                        .map_or("", |descriptor| descriptor.0);
                    return Err(locked_refusal(
                        Box::new(crate::Error::new(crate::ErrorClass::Auth)),
                        operation,
                        true,
                        true,
                    ));
                }
                if resending && let Auth::Bearer(source) = auth {
                    before_credential(&route_inputs, discovery, (op, &request.url))?;
                    bearer = Some(acquire_bearer(&ctx, clock, source, reflection).await?);
                    recovered = true;
                    attempt = 0;
                    continue 'attempt;
                }
            }
            if let Some(id) = refused {
                let observed = evidence.status;
                evidence.status = body_reflection.diagnostic_status(observed);
                let error = super::absence::keep_unscreened_status(
                    super::operation::unsafe_guard_response(id),
                    observed,
                );
                let error = if body_reflection == Screen::Indeterminate
                    && let Ok(reply) = &result
                    && serde_json::from_str::<&serde_json::value::RawValue>(
                        &crate::model::wire::go_json(&reply.body),
                    )
                    .is_err()
                {
                    error.with_outer_detail(super::operation::MalformedGuard)
                } else {
                    error
                };
                return Err(Error::Provider(Box::new(error)));
            }
            if let Some(error) = callback_refusal {
                return Err(Error::Provider(error));
            }
            let outcome = match &result {
                Ok(reply) if terminal_redirect && redirect::is_redirect(reply.status) => None,
                Ok(reply) => {
                    let hint = reply
                        .headers
                        .get(http::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok());
                    Some(retry::Outcome::Status(reply.status.as_u16(), hint))
                }
                Err(error) => error.retry_outcome(),
            };
            let now = retry::system_time(clock.utc_now()).ok_or(Error::InvalidRequest)?;
            if let Some(delay) = outcome.and_then(|outcome| {
                retry::decide(op.retry, attempt, &op.retry_config, outcome, now, jitter())
            }) {
                bounded(&ctx, clock, || sleeper.sleep(delay))
                    .await
                    .map_err(active_request_context)?;
                attempt += 1;
                continue 'attempt;
            }
            return result
                .map(|reply| {
                    let receipt_screen = op.receipt_screen(
                        &reply,
                        body_reflection,
                        reflection,
                        sent,
                        &reply_budget,
                        original_body.as_deref().map(Vec::as_slice),
                    );
                    (reply, receipt_screen, url, reply_budget, original_body)
                })
                .map_err(Error::Send);
        }
    }
}

#[cfg(test)]
mod tests;
