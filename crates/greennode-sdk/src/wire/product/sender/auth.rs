use super::super::unauthorized;
use super::{Auth, BearerSource, BearerToken, Error, Operation, SentCredentials, bounded};
use crate::{Clock, RequestContext};

pub(in crate::wire::product) async fn acquire_bearer(
    ctx: &RequestContext,
    clock: &dyn Clock,
    source: &dyn BearerSource,
    credentials: &mut SentCredentials,
) -> Result<BearerToken, Error> {
    let mut started = false;
    let result = bounded(ctx, clock, || {
        started = true;
        source.token(ctx)
    })
    .await
    .and_then(|result| result.map_err(|error| Error::Provider(Box::new(error))))
    .and_then(
        |bearer| match bearer.token.access_token.expose_secret().is_empty() {
            true => Err(Error::Provider(Box::new(unauthorized::no_token()))),
            false => Ok(bearer),
        },
    )
    .inspect(|bearer| credentials.record(&bearer.token.access_token));
    if started && result.is_err() {
        credentials.mark_incomplete_signin();
    }
    result
}

pub(super) fn locked_refusal(
    error: Box<crate::Error>,
    operation: &'static str,
    write_401: bool,
    write_possible: bool,
) -> Error {
    if write_possible {
        return Error::Provider(Box::new(
            crate::Error::new(crate::ErrorClass::NotSettled).with_cause(*error),
        ));
    }
    if write_401 {
        let api = crate::ApiError::without_fallback(
            operation,
            Some(401),
            crate::error::SafeText::new("Unauthorized", &[]),
            crate::error::SafeText::new("request failed; response withheld", &[]),
            false,
        );
        return Error::Provider(Box::new(
            crate::Error::new(crate::ErrorClass::Auth).with_cause(crate::Error::from_api(api)),
        ));
    }
    Error::Provider(error)
}

pub(super) fn before_credential(
    inputs: &super::RouteInputs<'_>,
    discovery: Option<&crate::discovery::Discovery>,
    request: (&Operation<'_>, &url::Url),
) -> Result<(), Error> {
    if let Some(lock) = inputs.target_lock {
        lock.before_credential(discovery).map_err(Error::Provider)?;
    }
    before_attempt(inputs, request)
}

pub(super) fn before_attempt(
    inputs: &super::RouteInputs<'_>,
    (op, url): (&Operation<'_>, &url::Url),
) -> Result<(), Error> {
    let recovery = op.allow_recovery && !matches!(op.retry, super::redirect::Retry::Once);
    crate::wire::product::decision::admit(
        inputs.decision,
        inputs.descriptor,
        (&op.method, url, recovery),
    )
    .map_err(Error::Provider)
}

pub(super) fn refuse_decision_redirect(
    inputs: &super::RouteInputs<'_>,
    status: http::StatusCode,
) -> Result<(), Error> {
    if inputs.decision.is_some() && super::redirect::is_redirect(status) {
        let id = inputs.descriptor.map_or("", |descriptor| descriptor.0);
        return Err(Error::Provider(Box::new(
            crate::wire::product::operation::unsafe_guard_response(id),
        )));
    }
    Ok(())
}

pub(super) fn unauthorized_action(
    inputs: &super::RouteInputs<'_>,
    can_restart: bool,
    resend: bool,
) -> Option<crate::wire::product::decision::UnauthorizedAction> {
    inputs
        .target_lock
        .map(|lock| lock.unauthorized_action(can_restart))
        .or_else(|| {
            inputs
                .decision
                .map(|pass| pass.unauthorized_action(inputs.descriptor, (can_restart, resend)))
        })
}

pub(super) fn active_request_context(error: Error) -> Error {
    match error {
        Error::Context(end) => Error::ActiveRequestContext(end),
        error => error,
    }
}

pub(super) fn unauthorized_decision<'a>(
    auth: Auth<'_>,
    bearer: Option<&'a BearerToken>,
    op: &Operation<'_>,
    body_error: bool,
    recovered: bool,
    clock: &dyn Clock,
) -> unauthorized::Decision<'a> {
    let current = match (auth, bearer) {
        (Auth::Bearer(_), Some(bearer)) => {
            let obtained_at = match &bearer.obtained_at {
                Some(unauthorized::ObtainedAt::InProcess(t)) => {
                    unauthorized::ObtainedAt::InProcess(*t)
                }
                Some(unauthorized::ObtainedAt::Disk(t)) => unauthorized::ObtainedAt::Disk(*t),
                None => unauthorized::ObtainedAt::InProcess(clock.monotonic_now()),
            };
            unauthorized::Auth::Bearer {
                sent: &bearer.token.access_token,
                obtained_at,
                built_in: bearer.obtained_at.is_some(),
            }
        }
        (Auth::Key, _) => unauthorized::Auth::Key,
        _ => unauthorized::Auth::Unauthenticated,
    };
    unauthorized::decide(
        current,
        op.retry,
        op.allow_recovery,
        body_error,
        recovered,
        unauthorized::Now {
            monotonic: clock.monotonic_now(),
            wall: clock.utc_now(),
        },
    )
}

impl super::Response {
    pub(in crate::wire::product) fn clean_error_status(&self) -> Option<u16> {
        (self.status.as_u16() >= 400
            && self.approval_current()
            && self.work.charge(0)
            && !self.terminal_guard_redirect
            && self.body.len() <= self.body_cap
            && self.reflection.clean().is_some())
        .then_some(self.status.as_u16())
    }
}
