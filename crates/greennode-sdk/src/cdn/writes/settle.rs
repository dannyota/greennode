use crate::wire::product::guard::{Guarded, SourceSet, decide_with_sources, guarded_poll};
use crate::wire::product::operation::{
    BodyReadFailure, DecodeFailure, RefusedGuard, TerminalGuardRedirect,
};
use std::time::Duration;

use bytes::Bytes;
use tokio::time::Instant;

use super::{Call, Client, WebDetail, WriteKind, outcome, redact, rejected, safe_status};
use crate::cdn::{ErrorDetail, WebAccelerator, wire::convert};
use crate::wire::product::evidence::Evidence;
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

const BOUND: Duration = Duration::from_secs(360);
const INTERVAL: Duration = Duration::from_secs(10);
const CONFIRM_OFFSETS: [u64; 4] = [0, 2, 4, 8];
const SENT: WriteDispatch = WriteDispatch::MayHaveBeenSent;

#[derive(Clone, Copy)]
pub(super) struct Target {
    pending: i64,
    settled: i64,
}

impl Target {
    pub(super) const ACTIVE: Self = Self {
        pending: 3,
        settled: 1,
    };
    const DISABLED: Self = Self {
        pending: 5,
        settled: 0,
    };
}

pub(super) struct Poll<'a> {
    client: &'a Client,
    parent: &'a RequestContext,
    context: RequestContext,
    id: &'static str,
    cdn_id: &'a str,
    started: Instant,
    deadline: Instant,
    pub(super) evidence: &'a mut Evidence,
}

impl<'a> Poll<'a> {
    pub(super) fn new(
        client: &'a Client,
        ctx: &'a RequestContext,
        call: &Call,
        cdn_id: &'a str,
        evidence: &'a mut Evidence,
    ) -> Self {
        let started = client.session.clock().monotonic_now();
        let deadline = started + BOUND;
        Self {
            client,
            parent: ctx,
            context: ctx.child_with_deadline(deadline),
            id: call.id,
            cdn_id,
            started,
            deadline,
            evidence,
        }
    }

    async fn wait(&self, until: Instant) -> Result<(), Error> {
        let clock = self.client.session.clock();
        self.context.child_with_deadline(until).wait(clock).await;
        self.context
            .check(clock)
            .map_or(Ok(()), |end| Err(end.into()))
    }

    async fn detail(
        &mut self,
        sources: &SourceSet,
        poll: bool,
    ) -> Result<Guarded<WebDetail>, Error> {
        let result = self
            .client
            .read_guard_detail(
                &self.context,
                self.id,
                self.cdn_id,
                sources,
                self.evidence,
                poll,
            )
            .await;
        if self.client.session.clock().monotonic_now() >= self.deadline
            && !result.as_ref().is_err_and(|failure| {
                TerminalGuardRedirect::is_in(failure.error()) || failure.error().receipt_refused()
            })
        {
            return Err(Error::new(ErrorClass::DeadlineExceeded));
        }
        let detail = result.map_err(|failure| failure.into_parts().0)?;
        detail.recheck(self.evidence).map_err(|error| *error)?;
        Ok(detail)
    }

    fn continuation(
        &self,
        error: &Error,
    ) -> Result<Option<Option<SourceSet>>, crate::error::terminal::LookupFailure> {
        error.check_receipt_refusal()?;
        let route = super::super::reads::GET_WEB.route;
        let Some(base) = self.client.session.endpoints().cdn.as_ref() else {
            return Ok(None);
        };
        let target = crate::wire::product::operation::RequestTarget::new(
            base,
            self.id,
            http::Method::GET,
            route,
            &[self.cdn_id],
            &[],
        )?;
        if error.no_response_allows(&target, &self.context, self.client.session.clock())? {
            return Ok(Some(None));
        }
        let Some(status) = error
            .api_error()
            .and_then(|api| api.observed_response_status())
            .and_then(|status| http::StatusCode::from_u16(status).ok())
        else {
            return Ok(None);
        };
        error
            .declared_failure_sources(status, &target, |_| true)
            .map(|source| source.map(Some))
    }

    async fn confirm(&mut self, target: Target) -> Result<(WebDetail, SourceSet), Option<Error>> {
        let mut last = None;
        let mut continuation = SourceSet::default();
        guarded_poll!(self.evidence, for seconds in CONFIRM_OFFSETS, {
            let at = self.started + Duration::from_secs(seconds);
            if self.client.session.clock().monotonic_now() < at {
                self.wait(at).await.map_err(Some)?;
            }
            match self.detail(&continuation, true).await {
                Ok(detail) => {
                    let (detail, proof) = detail
                        .into_checked_parts(self.evidence)
                        .map_err(|error| Some(*error))?;
                    let sources = proof
                        .sources()
                        .map_err(|error| Some(*error))?
                        .clone();
                    let confirmed = decide_with_sources(self.evidence, &sources, |_| {
                        [target.pending, target.settled].contains(&detail.status)
                    })
                    .map_err(|error| Some(*error))?;
                    if confirmed {
                        return Ok((detail, sources));
                    }
                    last = None;
                    continuation = sources;
                }
                Err(error) => {
                    let missing = match crate::cdn::wire::missing_detail_sources(&error, self.id, self.cdn_id) {
                        Ok(missing) => missing,
                        Err(refusal) => return Err(Some(*refusal.into_error(error))),
                    };
                    let next = if let Some(sources) = missing {
                        Some(Some(sources))
                    } else {
                        match self.continuation(&error) {
                            Ok(next) => next,
                            Err(refusal) => return Err(Some(*refusal.into_error(error))),
                        }
                    };
                    match next {
                        Some(Some(sources)) => continuation = sources,
                        Some(None) => {}
                        None => return Err(Some(error)),
                    }
                    last = Some(error);
                }
            }
        });
        match decide_with_sources(self.evidence, &continuation, |_| ()) {
            Ok(()) => Err(last),
            Err(error) => Err(Some(*error)),
        }
    }

    pub(super) async fn read_once(
        &mut self,
        last: WebDetail,
        sources: &SourceSet,
    ) -> (WebDetail, Option<Error>, SourceSet) {
        match self.detail(sources, false).await {
            Ok(detail) => match detail.into_checked_parts(self.evidence) {
                Ok((detail, proof)) => match proof.sources() {
                    Ok(sources) => (detail, None, sources.clone()),
                    Err(cause) => {
                        let error = self.not_settled(&last, Some(*cause));
                        (last, Some(error), sources.clone())
                    }
                },
                Err(cause) => {
                    let error = self.not_settled(&last, Some(*cause));
                    (last, Some(error), sources.clone())
                }
            },
            Err(cause) => {
                let error = self.not_settled(&last, Some(cause));
                (last, Some(error), sources.clone())
            }
        }
    }

    pub(super) async fn settle(
        &mut self,
        target: Target,
        mut last: WebDetail,
        initial_proof: Option<SourceSet>,
        initial_sources: SourceSet,
    ) -> (WebDetail, Option<Error>, SourceSet) {
        let mut observed = initial_proof.is_some();
        let mut continuation = initial_proof.unwrap_or(initial_sources);
        let mut last_sources = continuation.clone();
        guarded_poll!(self.evidence, {
            let mut cause = None;
            if !observed {
                let mut required = last_sources.clone();
                required.extend(&continuation);
                match self.detail(&required, true).await {
                    Ok(detail) => match detail
                        .into_checked_parts(self.evidence)
                        .and_then(|(detail, proof)| Ok((detail, proof.sources()?.clone())))
                    {
                        Ok((detail, sources)) => {
                            last = detail;
                            last_sources = sources.clone();
                            continuation = sources;
                            observed = true;
                        }
                        Err(error) => {
                            let error = self.not_settled(&last, Some(*error));
                            return (last, Some(error), last_sources);
                        }
                    },
                    Err(error) => {
                        let missing = match crate::cdn::wire::missing_detail_sources(
                            &error,
                            self.id,
                            self.cdn_id,
                        ) {
                            Ok(missing) => missing,
                            Err(refusal) => {
                                let error =
                                    self.not_settled(&last, Some(*refusal.into_error(error)));
                                return (last, Some(error), last_sources);
                            }
                        };
                        if let Some(absence) = missing {
                            return self.missing(
                                last,
                                error,
                                last_sources,
                                &continuation,
                                &absence,
                            );
                        }
                        match self.continuation(&error) {
                            Ok(Some(Some(sources))) => continuation = sources,
                            Ok(Some(None)) => {}
                            Ok(None) => {
                                let mut decision = last_sources.clone();
                                decision.extend(&continuation);
                                let cause = decide_with_sources(self.evidence, &decision, |_| ())
                                    .err()
                                    .map(|refusal| *refusal)
                                    .unwrap_or(error);
                                let error = self.not_settled(&last, Some(cause));
                                return (last, Some(error), last_sources);
                            }
                            Err(refusal) => {
                                let error =
                                    self.not_settled(&last, Some(*refusal.into_error(error)));
                                return (last, Some(error), last_sources);
                            }
                        }
                        cause = Some(error);
                    }
                }
            }
            if observed {
                let status =
                    match decide_with_sources(self.evidence, &continuation, |_| last.status) {
                        Ok(status) => status,
                        Err(refusal) => {
                            let error = self.not_settled(&last, Some(*refusal));
                            return (last, Some(error), last_sources);
                        }
                    };
                if status == target.settled {
                    return (last, None, last_sources);
                }
                if status != target.pending {
                    let error = outcome(
                        ErrorDetail::UnexpectedStatus,
                        format!(
                            "cdn: unexpected CDN status: {}: the CDN went to {} while waiting for {}",
                            self.id,
                            safe_status(status, self.evidence),
                            safe_status(target.settled, self.evidence)
                        ),
                    );
                    return (last, Some(error), last_sources);
                }
            }
            let clock = self.client.session.clock();
            let now = clock.monotonic_now();
            let parent_end = self.parent.check(clock);
            if let Some(end) = parent_end {
                cause = Some(end.into());
            }
            if now >= self.deadline || parent_end.is_some() {
                let mut decision = last_sources.clone();
                decision.extend(&continuation);
                let cause = decide_with_sources(self.evidence, &decision, |_| ())
                    .err()
                    .map(|error| *error)
                    .or(cause);
                let error = self.not_settled(&last, cause);
                return (last, Some(error), last_sources);
            }
            if let Err(end) = self.wait((now + INTERVAL).min(self.deadline)).await {
                let mut decision = last_sources.clone();
                decision.extend(&continuation);
                let cause = decide_with_sources(self.evidence, &decision, |_| ())
                    .err()
                    .map(|error| *error)
                    .or(cause)
                    .or(Some(end));
                let error = self.not_settled(&last, cause);
                return (last, Some(error), last_sources);
            }
            observed = false;
        });
    }

    fn missing(
        &self,
        last: WebDetail,
        error: Error,
        last_sources: SourceSet,
        continuation: &SourceSet,
        absence: &SourceSet,
    ) -> (WebDetail, Option<Error>, SourceSet) {
        let mut decision = last_sources.clone();
        decision.extend(continuation);
        decision.extend(absence);
        let error = match decide_with_sources(self.evidence, &decision, |_| ()) {
            Ok(()) => error,
            Err(refusal) => self.not_settled(&last, Some(*refusal)),
        };
        (last, Some(error), last_sources)
    }

    fn not_settled(&self, last: &WebDetail, cause: Option<Error>) -> Error {
        let message = format!(
            "{}: the CDN is not settled (last seen {}) but the server accepted the write; do not repeat it, read the CDN later",
            self.id,
            safe_status(last.status, self.evidence)
        );
        let error = Error::new(ErrorClass::NotSettled).with_detail(message);
        match cause {
            Some(cause) => error.with_cause(cause),
            None => error,
        }
    }
}

impl Client {
    pub(super) async fn toggle<T>(
        &self,
        ctx: &RequestContext,
        call: &Call,
        cdn_id: &str,
        kind: WriteKind,
        no_wait: bool,
        output: impl FnOnce(WebAccelerator, bool) -> T,
    ) -> Result<T, Failure<T>> {
        let mut evidence = self
            .write_evidence(ctx, None, Some(cdn_id))
            .map_err(convert)?;
        let (initial, preflight_sources, send) = self
            .preflight(ctx, call, cdn_id, kind, &mut evidence)
            .await
            .map_err(convert)?;
        if !send {
            return Ok(output(redact(initial, &evidence), false));
        }
        let write_error = match self
            .call_with_evidence(
                ctx,
                call,
                &[cdn_id],
                Bytes::new(),
                &preflight_sources,
                &mut evidence,
            )
            .await
        {
            Ok(_) => None,
            Err(failure) if refused_before_confirmation(failure.error()) => {
                return Err(convert(failure));
            }
            Err(failure) if rejected(&failure) => {
                return Err(convert(
                    self.explain_401(ctx, call, (cdn_id, &[cdn_id]), failure, &mut evidence)
                        .await,
                ));
            }
            Err(failure) => Some(failure.into_parts().0),
        };
        drop(preflight_sources);
        let target = if kind == WriteKind::Disable {
            Target::DISABLED
        } else {
            Target::ACTIVE
        };
        let mut poll = Poll::new(self, ctx, call, cdn_id, &mut evidence);
        let (confirmed, confirmed_sources) = match poll.confirm(target).await {
            Ok(confirmed) => confirmed,
            Err(read_error) => {
                let mut error =
                    Error::new(ErrorClass::Api).with_detail(ErrorDetail::StatusUnconfirmed);
                for cause in [write_error, read_error].into_iter().flatten() {
                    error = error.with_cause(cause);
                }
                return Err(Failure::new(error, None, SENT));
            }
        };
        if no_wait {
            if let Err(error) = decide_with_sources(&evidence, &confirmed_sources, |_| ()) {
                return Err(Failure::new(
                    Error::new(ErrorClass::NotSettled).with_cause(*error),
                    None,
                    SENT,
                ));
            }
            return Ok(output(redact(confirmed, &evidence), true));
        }
        let (last, error, sources) = poll
            .settle(
                target,
                confirmed,
                Some(confirmed_sources),
                SourceSet::default(),
            )
            .await;
        finish(last, error, &sources, &evidence, SENT, |model| {
            output(model, true)
        })
    }
}

fn refused_before_confirmation(error: &Error) -> bool {
    error.detail::<RefusedGuard>().is_some()
        && !(error.detail::<BodyReadFailure>().is_some()
            && error.detail::<DecodeFailure>().is_none()
            && !TerminalGuardRedirect::is_in(error)
            && !error.is_body_too_large()
            && !error.is_credential_exhaustion())
}

pub(super) fn finish<T>(
    detail: WebDetail,
    error: Option<Error>,
    sources: &SourceSet,
    evidence: &Evidence,
    dispatch: WriteDispatch,
    output: impl FnOnce(WebAccelerator) -> T,
) -> Result<T, Failure<T>> {
    let result = decide_with_sources(evidence, sources, |_| output(redact(detail, evidence)));
    let value = result.map_err(|refusal| {
        let class = if dispatch == SENT {
            ErrorClass::NotSettled
        } else {
            ErrorClass::InvalidInput
        };
        Failure::new(Error::new(class).with_cause(*refusal), None, dispatch)
    })?;
    match error {
        Some(error) => Err(Failure::new(error, Some(value), dispatch)),
        None => Ok(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::product::{evidence::SentCredentials, exit};
    use crate::{Config, ConfigOptions, Secret};

    #[tokio::test]
    async fn refused_absence_keeps_independently_proven_partial() {
        exit::scope(async {
            let config = Config::new(
                ConfigOptions::default()
                    .with_region("hcm-3".into())
                    .with_static_token(Secret::new("toy-management"))
                    .with_cdn_api_key(Secret::new("toy-key")),
            )
            .unwrap();
            let client = Client::new(&config);
            let ctx = RequestContext::new().0;
            let call = Call::get("cdn.UpdateWebAccelerator", "v1/cdn/detail/{}");
            let mut evidence = Evidence::for_write();
            let last = evidence.retain_test_receipt("cdn.last", b"{}").unwrap();
            let absence = evidence
                .retain_test_receipt("cdn.absence", b"late-absence-canary")
                .unwrap();
            let last_sources = last.sources().unwrap().clone();
            let absence_sources = absence.sources().unwrap().clone();
            let later = SentCredentials::for_test(vec![Secret::new("late-absence-canary")]);
            assert!(exit::admit_registered(&later, false));
            evidence.absorb(&later);
            let detail = WebDetail {
                raw: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
                status: 1,
                model: WebAccelerator::default(),
            };
            let (last, error, sources) = {
                let poll = Poll::new(&client, &ctx, &call, "cdn-1", &mut evidence);
                poll.missing(
                    detail,
                    Error::new(ErrorClass::NotFound),
                    last_sources,
                    &SourceSet::default(),
                    &absence_sources,
                )
            };
            let failure =
                finish(last, error, &sources, &evidence, SENT, |value| value).unwrap_err();
            assert!(failure.error().has_class(ErrorClass::NotSettled));
            assert!(failure.partial().is_some());
        })
        .await;
    }
}
