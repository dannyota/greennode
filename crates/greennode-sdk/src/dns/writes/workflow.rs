use std::future::{Future, poll_fn};
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use tokio::sync::MutexGuard;

use super::super::{
    Client, HostedZone, Record, api_error, models::Resource, read_operation, source_options,
};
use super::wire::{SourceDetail, ZoneSnapshot};
use crate::error::SafeText;
use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::Evidence,
    guard::{AcknowledgedId, Guarded, SourceSet, decide_with_sources, guarded_poll},
    operation::{self, GuardOperation, Operation, Output},
    redirect::{Classification, Retry},
};
use crate::{Clock, ContextEnd, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

pub(super) const ZONES: &str = "v1/dns/hosted-zone";
pub(super) const ZONE: &str = "v1/dns/hosted-zone/{}";
pub(super) const RECORDS: &str = "v1/dns/hosted-zone/{}/record";
pub(super) const RECORD: &str = "v1/dns/hosted-zone/{}/record/{}";
pub(super) const ACTIVE: &str = "ACTIVE";
const ERROR: &str = "ERROR";
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const POLL_BOUND: Duration = Duration::from_secs(60);

/// A local DNS write failure with a stable reason.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorDetail {
    /// The hosted zone did not become ready before the preflight deadline.
    ZoneBusy,
}

crate::error::debug_record!(ErrorDetail; ZoneBusy);

enum PollStep<T> {
    Done(T),
    Pending(SourceSet),
}

pub(super) enum RecordWait {
    Once,
    Active,
    AfterActive,
}

pub(super) struct Workflow<'a> {
    client: &'a Client,
    ctx: &'a RequestContext,
    id: &'static str,
    pub(super) evidence: Evidence,
    _guard: MutexGuard<'a, ()>,
}

#[expect(
    clippy::result_large_err,
    reason = "DNS failures carry the SDK error by value"
)]
impl<'a> Workflow<'a> {
    pub(super) async fn start<T>(
        client: &'a Client,
        ctx: &'a RequestContext,
        id: &'static str,
    ) -> Result<Self, Failure<T>> {
        let guard = until(ctx, client.session.clock(), client.write_lock.lock())
            .await
            .map_err(|end| not_sent(context_error(end)))?;
        Ok(Self {
            client,
            ctx,
            id,
            evidence: Evidence::for_write(),
            _guard: guard,
        })
    }

    pub(super) async fn send<T: Output>(
        &mut self,
        method: Method,
        template: &'static str,
        path: &[&str],
        body: Bytes,
        sources: &SourceSet,
    ) -> Result<(StatusCode, T), Failure<T>> {
        let acknowledgement = method != Method::POST;
        let operation = Operation {
            method,
            class: Classification::Write,
            retry: match self.id {
                super::CREATE_ZONE | super::CREATE_RECORD => Retry::NonIdempotent,
                super::UPDATE_RECORD | super::DELETE_RECORD | super::DELETE_ZONE => {
                    Retry::Repeatable
                }
                _ => Retry::Once,
            },
            success: if acknowledgement {
                &[StatusCode::NO_CONTENT]
            } else {
                &[StatusCode::OK]
            },
            allow_recovery: matches!(
                self.id,
                super::CREATE_ZONE
                    | super::CREATE_RECORD
                    | super::UPDATE_RECORD
                    | super::DELETE_RECORD
                    | super::DELETE_ZONE
            ),
            keep_status: self.id == super::UPDATE_ZONE,
            raw_body: false,
            no_output: acknowledgement,
            no_redirect: false,
            report_redirect: self.id == super::UPDATE_ZONE,
            ..read_operation(self.id, template)
        };
        self.call(self.ctx, &operation, path, body, sources).await
    }

    pub(super) async fn with_acknowledgement<O>(
        &mut self,
        id: &AcknowledgedId,
        settle: impl AsyncFnOnce(&mut Self, &str, &SourceSet) -> Result<O, Failure<O>>,
    ) -> Result<O, Failure<O>> {
        let refusal = |error: Box<Error>| {
            Failure::new(
                Error::new(ErrorClass::NotSettled).with_cause(*error),
                None,
                WriteDispatch::MayHaveBeenSent,
            )
        };
        let resource = id.recheck(&self.evidence).map_err(refusal)?;
        let result = settle(self, resource, &id.sources()).await;
        if let Err(error) = id.recheck(&self.evidence) {
            return Err(match result {
                Err(failure) if !self.evidence.can_retain_partial() => discard_partial(failure),
                _ => refusal(error),
            });
        }
        result
    }

    async fn call<T: Output>(
        &mut self,
        ctx: &RequestContext,
        operation: &Operation,
        path: &[&str],
        body: Bytes,
        sources: &SourceSet,
    ) -> Result<(StatusCode, T), Failure<T>> {
        let local_failure = |error| {
            Failure::new(
                error,
                None,
                if matches!(operation.class, Classification::Write) {
                    WriteDispatch::NotSent
                } else {
                    WriteDispatch::NotAWrite
                },
            )
        };
        let session = &self.client.session;
        let base = session.endpoints().dns.as_ref().ok_or_else(|| {
            local_failure(Error::new(ErrorClass::InvalidConfig).with_cause(api_error(
                "",
                "InvalidConfig",
                "vngcloud: invalid config: DNS endpoint is unavailable",
            )))
        })?;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| local_failure(*error))?;
        operation::execute_with_evidence(
            runtime,
            base,
            operation,
            &source_options(sources),
            path,
            &[],
            session.bearer_source(),
            body,
            &mut self.evidence,
        )
        .await
    }

    async fn read<T: Output>(
        &mut self,
        ctx: &RequestContext,
        template: &'static str,
        path: &[&str],
        sources: &SourceSet,
    ) -> Result<T, Box<Error>> {
        let op = GuardOperation::new(Operation {
            cap: 256 << 10,
            allow_empty: false,
            ..read_operation(self.id, template)
        });
        self.call(ctx, &op, path, Bytes::new(), sources)
            .await
            .map(|(_, data)| data)
            .map_err(|err| Box::new(err.into_parts().0))
    }

    async fn zone(
        &mut self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<HostedZone>, Box<Error>> {
        let data: SourceDetail<ZoneSnapshot> = self.read(ctx, ZONE, &[id], sources).await?;
        data.into_source(self.id)?.try_map(&self.evidence, |data| {
            let Some((zone, complete)) = data
                .map(ZoneSnapshot::into_zone)
                .filter(|(zone, _)| zone.id == id && !zone.status.is_empty())
            else {
                return Err(Box::new(api_error(
                    "",
                    "",
                    &format!("{}: hosted zone identity or state is unproven", self.id),
                )));
            };
            if self.id == super::UPDATE_ZONE && !complete {
                return Err(Box::new(api_error(
                    "",
                    "",
                    "dns.UpdateHostedZone: incomplete hosted zone replacement snapshot",
                )));
            }
            Ok(zone)
        })
    }

    async fn record(
        &mut self,
        ctx: &RequestContext,
        zone_id: &str,
        id: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Record>, Box<Error>> {
        let data: SourceDetail<Record> = self.read(ctx, RECORD, &[zone_id, id], sources).await?;
        data.into_source(self.id)?.try_map(&self.evidence, |data| {
            data.filter(|record| {
                record.id == id && record.hosted_zone_id == zone_id && !record.status.is_empty()
            })
            .ok_or_else(|| {
                Box::new(api_error(
                    "",
                    "",
                    &format!("{}: record identity or state is unproven", self.id),
                ))
            })
        })
    }

    pub(super) async fn ready<T>(
        &mut self,
        zone_id: &str,
    ) -> Result<Guarded<HostedZone>, Failure<T>> {
        self.poll(
            |flow| {
                flow.diagnostic(
                    ErrorClass::Api,
                    &format!(
                        "dns: zone busy: {}: {} was not confirmed ready within 1m0s",
                        flow.id,
                        flow.zone_label(zone_id)
                    ),
                )
                .with_outer_detail(ErrorDetail::ZoneBusy)
            },
            async |flow: &mut Self, ctx: &RequestContext, continuation: &SourceSet| {
                let zone = flow.zone(ctx, zone_id, continuation).await?;
                if matches!(
                    zone.recheck(&flow.evidence)?.status.as_str(),
                    ACTIVE | ERROR
                ) {
                    Ok(PollStep::Done(zone))
                } else {
                    Ok(PollStep::Pending(zone.sources()?.clone()))
                }
            },
        )
        .await
        .map_err(|error| not_sent(*error))
    }

    pub(super) async fn ready_sources<T>(&mut self, id: &str) -> Result<SourceSet, Failure<T>> {
        self.ready(id)
            .await?
            .sources()
            .cloned()
            .map_err(|error| not_sent(*error))
    }

    pub(super) async fn settle_zone<O>(
        &mut self,
        id: &str,
        fallback: HostedZone,
        no_wait: bool,
        (sources, goal): (&SourceSet, &SourceSet),
        settled: impl Fn(&HostedZone) -> bool,
        output: impl Fn(HostedZone) -> O,
    ) -> Result<O, Failure<O>> {
        let resource = |flow: &Self| flow.zone_label(id);
        let mut last = fallback;
        let result = if no_wait {
            self.zone(self.ctx, id, sources)
                .await
                .and_then(|zone| zone.into_checked(&self.evidence))
                .map(|zone| last = zone)
        } else {
            self.poll(
                |flow| flow.unconfirmed(&format!("{} was accepted; do not send the same write again", resource(flow))),
                async |flow: &mut Self, ctx: &RequestContext, continuation: &SourceSet| {
                    let mut requests = sources.clone();
                    requests.extend(continuation);
                    let zone = flow.zone(ctx, id, &requests).await?;
                    let (zone, proof) = zone.into_checked_parts(&flow.evidence)?;
                    let mut status_decision = sources.clone();
                    status_decision.extend(proof.sources()?);
                    let (is_error, is_active) =
                        decide_with_sources(&flow.evidence, &status_decision, |_| {
                            (zone.status == ERROR, zone.status == ACTIVE)
                        })?;
                    last = zone;
                    if is_error {
                        return Err(Box::new(flow.diagnostic(ErrorClass::Failed, &format!(
                            "vngcloud: write failed: {}: {} is ERROR; every associated VPC needs Private DNS ENABLED, not ENABLING", flow.id, resource(flow),
                        ))));
                    }
                    if !is_active {
                        return Ok(PollStep::Pending(proof.sources()?.clone()));
                    }
                    let mut decision = status_decision;
                    decision.extend(goal);
                    let is_settled =
                        decide_with_sources(&flow.evidence, &decision, |_| settled(&last))?;
                    if is_settled {
                        Ok(PollStep::Done(()))
                    } else {
                        let mut continuation = proof.sources()?.clone();
                        continuation.extend(goal);
                        Ok(PollStep::Pending(continuation))
                    }
                }).await
        };
        self.finish(result, last, &resource(self), output)
    }

    pub(super) async fn settle_record<O>(
        &mut self,
        path: (&str, &str),
        fallback: Record,
        wait: RecordWait,
        sources: &SourceSet,
        settled: impl Fn(&Record, &HostedZone) -> bool,
        output: impl Fn(Record) -> O,
    ) -> Result<O, Failure<O>> {
        let (zone_id, id) = path;
        let no_wait = matches!(wait, RecordWait::Once);
        let require_prior_poll = matches!(wait, RecordWait::AfterActive);
        let resource = |flow: &Self| flow.record_label(id, (!no_wait).then_some(zone_id));
        let mut last = fallback;
        let mut prior_active: Option<SourceSet> = None;
        let result = if no_wait {
            self.record(self.ctx, zone_id, id, sources)
                .await
                .and_then(|record| record.into_checked(&self.evidence))
                .map(|record| last = record)
        } else {
            self.poll(
                |flow| {
                    flow.unconfirmed(&format!(
                        "{} was accepted; do not send the same write again",
                        resource(flow)
                    ))
                },
                async |flow: &mut Self, ctx: &RequestContext, continuation: &SourceSet| {
                    let mut requests = sources.clone();
                    requests.extend(continuation);
                    let zone = flow.zone(ctx, zone_id, &requests).await?;
                    requests.extend(zone.sources()?);
                    let record = flow.record(ctx, zone_id, id, &requests).await?;
                    let zone_value = zone.recheck(&flow.evidence)?;
                    let (record, proof) = record.into_checked_parts(&flow.evidence)?;
                    let mut poll_sources = zone.sources()?.clone();
                    poll_sources.extend(proof.sources()?);
                    let mut status_decision = sources.clone();
                    status_decision.extend(&poll_sources);
                    let (is_error, is_active) =
                        decide_with_sources(&flow.evidence, &status_decision, |_| {
                            (
                                zone_value.status == ERROR || record.status == ERROR,
                                zone_value.status == ACTIVE,
                            )
                        })?;
                    last = record;
                    if is_error {
                        return Err(Box::new(flow.diagnostic(
                            ErrorClass::Failed,
                            &format!(
                                "vngcloud: write failed: {}: {} is ERROR",
                                flow.id,
                                resource(flow)
                            ),
                        )));
                    }
                    if !is_active {
                        return Ok(PollStep::Pending(poll_sources));
                    }
                    if require_prior_poll && prior_active.is_none() {
                        prior_active = Some(poll_sources.clone());
                        return Ok(PollStep::Pending(poll_sources));
                    }
                    let is_settled = decide_with_sources(&flow.evidence, &status_decision, |_| {
                        settled(&last, zone_value)
                    })?;
                    if is_settled {
                        if let Some(prior) = &prior_active {
                            let mut decision = status_decision;
                            decision.extend(prior);
                            decide_with_sources(&flow.evidence, &decision, |_| ())?;
                        }
                        Ok(PollStep::Done(()))
                    } else {
                        if require_prior_poll {
                            prior_active = Some(poll_sources.clone());
                        }
                        Ok(PollStep::Pending(poll_sources))
                    }
                },
            )
            .await
        };
        self.finish(result, last, &resource(self), output)
    }

    pub(super) async fn wait_gone<O>(
        &mut self,
        zone_id: &str,
        record_id: Option<&str>,
        output: O,
    ) -> Result<O, Failure<O>> {
        let resource = |flow: &Self| match record_id {
            Some(id) => flow.record_label(id, Some(zone_id)),
            None => flow.zone_label(zone_id),
        };
        let result = self
            .poll(
                |flow| {
                    flow.unconfirmed(&format!(
                        "{} was accepted; do not delete it again",
                        resource(flow)
                    ))
                },
                async |flow: &mut Self, ctx: &RequestContext, continuation: &SourceSet| {
                    let (read, route, ids): (_, _, &[&str]) = match record_id {
                        Some(id) => (
                            flow.record(ctx, zone_id, id, continuation)
                                .await
                                .and_then(|record| record.sources().cloned()),
                            RECORD,
                            &[zone_id, id],
                        ),
                        None => (
                            flow.zone(ctx, zone_id, continuation)
                                .await
                                .and_then(|zone| zone.sources().cloned()),
                            ZONE,
                            &[zone_id],
                        ),
                    };
                    match read {
                        Ok(sources) => Ok(PollStep::Pending(sources)),
                        Err(error) => {
                            let target = AbsenceRoute::global(flow.id, "GET", route);
                            let sources = match error.absence_sources(target, ids) {
                                Ok(Some(sources)) => sources,
                                Ok(None) => return Err(error),
                                Err(refusal) => return Err(refusal.into_error(*error)),
                            };
                            decide_with_sources(&flow.evidence, &sources, |_| PollStep::Done(()))
                        }
                    }
                },
            )
            .await;
        match result {
            Ok(()) => Ok(output),
            Err(error) => {
                Err(self.after_write(self.wrap_outcome(*error, &resource(self)), || output))
            }
        }
    }

    async fn poll<T>(
        &mut self,
        on_timeout: impl FnOnce(&Self) -> Error,
        mut step: impl AsyncFnMut(
            &mut Self,
            &RequestContext,
            &SourceSet,
        ) -> Result<PollStep<T>, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        let clock = self.client.session.clock();
        let bound = clock.monotonic_now() + POLL_BOUND;
        let child = self.ctx.child_with_deadline(bound);
        let mut continuation = SourceSet::default();
        guarded_poll!(self.evidence, {
            if child.check(clock).is_some() {
                break;
            }
            let result = step(self, &child, &continuation).await;
            if child.check(clock).is_some() {
                break;
            }
            match result? {
                PollStep::Done(value) => return Ok(value),
                PollStep::Pending(sources) => continuation = sources,
            }
            let wake = (clock.monotonic_now() + POLL_INTERVAL).min(bound);
            if until(&child, clock, clock.sleep_until(wake)).await.is_err() {
                break;
            }
        });
        Err(Box::new(
            self.ctx
                .check(clock)
                .map_or_else(|| on_timeout(self), context_error),
        ))
    }

    pub(super) fn clean<T: Resource>(&self, mut resource: T) -> T {
        resource.redact_ids(|id| self.can_show_id(id));
        resource.redact(self.evidence.credentials());
        resource
    }

    fn finish<T: Resource, O>(
        &self,
        result: Result<(), Box<Error>>,
        resource: T,
        label: &str,
        output: impl Fn(T) -> O,
    ) -> Result<O, Failure<O>> {
        match result {
            Ok(()) => Ok(output(self.clean(resource))),
            Err(error) => Err(self.after_write(self.wrap_outcome(*error, label), || {
                output(self.clean(resource))
            })),
        }
    }

    pub(super) fn after_write<O>(&self, error: Error, output: impl FnOnce() -> O) -> Failure<O> {
        Failure::new(
            error,
            self.evidence.can_retain_partial().then(output),
            WriteDispatch::MayHaveBeenSent,
        )
    }

    pub(super) fn unconfirmed(&self, message: &str) -> Error {
        self.diagnostic(
            ErrorClass::NotSettled,
            &format!(
                "vngcloud: write outcome not confirmed: {}: {message}",
                self.id
            ),
        )
    }

    fn wrap_outcome(&self, error: Error, resource: &str) -> Error {
        if matches!(error.class(), ErrorClass::Failed | ErrorClass::NotSettled) {
            return error;
        }
        self.unconfirmed(&format!("{resource}: {}", failure_reason(&error)))
            .with_cause(error)
    }

    fn diagnostic(&self, class: ErrorClass, message: &str) -> Error {
        let message =
            crate::wire::product::response::exact_safe_text(message, self.evidence.credentials());
        let safe = if message.as_str().is_empty() {
            SafeText::new("DNS write outcome could not be confirmed", &[])
        } else {
            message
        };
        Error::new(class).with_detail(safe.as_str().to_owned())
    }

    fn zone_label(&self, id: &str) -> String {
        let mut label = String::from("hosted zone");
        self.append_id(&mut label, id);
        label
    }

    fn record_label(&self, record_id: &str, zone_id: Option<&str>) -> String {
        let mut label = String::from("record");
        self.append_id(&mut label, record_id);
        if let Some(zone_id) = zone_id {
            label.push_str(" in hosted zone");
            self.append_id(&mut label, zone_id);
        }
        label
    }

    fn append_id(&self, label: &mut String, id: &str) {
        if self.can_show_id(id) {
            label.push(' ');
            label.push_str(id);
        }
    }

    fn can_show_id(&self, id: &str) -> bool {
        self.evidence.can_retain_partial()
            && crate::wire::product::options::PathIds::Strict.allows(id)
            && !self.evidence.credentials().reflects(id.as_bytes())
    }
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn discard_partial<T, U>(failure: Failure<T>) -> Failure<U> {
    let (error, _, dispatch) = failure.into_parts();
    Failure::new(error, None, dispatch)
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
pub(super) fn encode<T>(body: &impl Serialize) -> Result<Bytes, Failure<T>> {
    serde_json::to_vec(body)
        .map(Bytes::from)
        .map_err(|_| not_sent(invalid("DNS write body could not be encoded")))
}

pub(super) fn invalid(message: &str) -> Error {
    Error::new(ErrorClass::InvalidInput).with_cause(api_error("", "InvalidUsage", message))
}

pub(super) fn failure_reason(error: &Error) -> String {
    error.api_error().map_or_else(
        || {
            match error.class() {
                ErrorClass::Cancelled => "context canceled",
                ErrorClass::DeadlineExceeded => "context deadline exceeded",
                _ => "request failed",
            }
            .to_owned()
        },
        crate::ApiError::go_text,
    )
}

fn context_error(end: ContextEnd) -> Error {
    let message = match end {
        ContextEnd::Cancelled => "context canceled",
        ContextEnd::DeadlineExceeded => "context deadline exceeded",
    };
    Error::from(end).with_cause(api_error("", "", message))
}

async fn until<T>(
    ctx: &RequestContext,
    clock: &dyn Clock,
    work: impl Future<Output = T>,
) -> Result<T, ContextEnd> {
    let mut ended = std::pin::pin!(ctx.wait(clock));
    let mut work = std::pin::pin!(work);
    poll_fn(|cx| {
        if let Poll::Ready(end) = ended.as_mut().poll(cx) {
            return Poll::Ready(Err(end));
        }
        work.as_mut()
            .poll(cx)
            .map(|value| ctx.check(clock).map_or(Ok(value), Err))
    })
    .await
}
