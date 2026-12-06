mod certificate;

pub(super) use certificate::with_certificate_reconciliation;

use crate::wire::product::guard::{
    Decision, Guarded, ReceiptClass, SourceSet, decide_with_sources, guarded_poll,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::{Future, poll_fn},
    sync::{Arc, Mutex, Weak},
    task::Poll,
    time::Duration,
};

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::Evidence,
    operation::{self, Operation, RouteAuth},
    options::{Options, PathIds},
    redirect::{Classification, Retry},
    response, retry,
};
use crate::{
    ContextEnd, DEFAULT_PAGE_SIZE, Error, ErrorClass, Failure, RecoveryAdvice, RequestContext,
    WriteDispatch,
};

use super::wire::{DecodeError, Envelope, Read, screen_input, validate_ids};
use super::{Certificate, Client, ZonedLoadBalancer, page_query};

const DELETE_LB: &str = "loadbalancer.DeleteLoadBalancer";
const DELETE_CERT: &str = "loadbalancer.DeleteCertificate";
pub(super) const GET_CERT: &str = "loadbalancer.GetCertificate";
const LB_ROUTE: &str = "v2/{}/loadBalancers/{}";
const CERT_ROUTE: &str = "v2/{}/cas/{}";
const POLL_INTERVAL: Duration = Duration::from_secs(10);
const DELETE_BOUND: Duration = Duration::from_secs(15 * 60);

/// Identifies the load balancer to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeleteLoadBalancerInput {
    /// Target load balancer identifier.
    pub load_balancer_id: String,
    /// Returns after the delete is accepted or already in progress.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteLoadBalancerInput {
    load_balancer_id,
    no_wait
});

/// A load balancer delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeleteLoadBalancerOutput {}

crate::wire::product::output::public_fields!(DeleteLoadBalancerOutput {});

/// Identifies the certificate to delete.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeleteCertificateInput {
    /// Target certificate identifier.
    pub certificate_id: String,
}

crate::error::debug_record!(DeleteCertificateInput { certificate_id });

/// A certificate delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeleteCertificateOutput {}

crate::wire::product::output::public_fields!(DeleteCertificateOutput {});

/// Regional load balancer failure identities used in service operations.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteError {
    /// A listener is using the pool or certificate.
    ResourceInUse,
    /// A load balancer or child did not become ready before the preflight bound.
    ResourceBusy,
}

crate::error::debug_record!(WriteError; ResourceInUse, ResourceBusy);

#[derive(Default)]
pub(super) struct WriteLocks(Mutex<BTreeMap<String, Weak<AsyncMutex<()>>>>);

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes the load balancer and waits for its detail endpoint to return 404.
    pub async fn delete_load_balancer(
        &self,
        ctx: &RequestContext,
        input: DeleteLoadBalancerInput,
    ) -> Result<DeleteLoadBalancerOutput, Failure<DeleteLoadBalancerOutput>> {
        crate::wire::product::exit::finish!("loadbalancer.DeleteLoadBalancer", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeleteLoadBalancerInput::default()));
            let id = input.load_balancer_id.as_str();
            let ids = [("LoadBalancerID", id)];
            validate_ids(DELETE_LB, &ids, PathIds::Strict).map_err(|error| not_sent(*error))?;
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
            }
            let _lock = self.lock_load_balancer(ctx, id).await.map_err(not_sent)?;
            let mut evidence = Evidence::for_write();
            let mut bound = self
                .delete_lock(ctx, &mut evidence, DELETE_LB, id, None)
                .await
                .map_err(|error| not_sent(*error))?;
            let current = loop {
                let pass = async {
                    let sources = crate::wire::product::target_lock::verify_route(
                        &self.session,
                        ctx,
                        &bound.lock,
                        &mut evidence,
                        ("loadbalancer.GetLoadBalancer", Method::GET, LB_ROUTE),
                    )
                    .await?;
                    self.load_balancer_progress(ctx, id, &sources, &mut evidence, &bound.lock)
                        .await
                }
                .await;
                match pass {
                    Ok(current) => break current,
                    Err(_) if bound.lock.restart_after_unauthorized() => {
                        bound.project = bound
                            .lock
                            .bootstrap_project(&self.session, ctx, &mut evidence)
                            .await
                            .map_err(|error| not_sent(*error))?;
                    }
                    Err(error) => {
                        let target = AbsenceRoute::in_project(
                            "loadbalancer.GetLoadBalancer",
                            "GET",
                            LB_ROUTE,
                        );
                        if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                            match error.message_id_absence_sources(target, &[id]) {
                                Ok(Some(sources))
                                    if decide_with_sources(&evidence, &sources, |_| ()).is_ok() =>
                                {
                                    return Err(not_sent(
                                        crate::wire::product::absence::proven_not_found(
                                            DELETE_LB, &evidence,
                                        ),
                                    ));
                                }
                                Err(refusal) => {
                                    return Err(not_sent(refusal.map_preflight(*error, |cause| {
                                        operation::unsafe_guard_response(DELETE_LB)
                                            .with_cause(cause)
                                    })));
                                }
                                _ => {}
                            }
                            return Err(not_sent(operation::unsafe_guard_response(DELETE_LB)));
                        }
                        if error.detail::<DecodeError>().is_some() {
                            return Err(not_sent(
                                operation::unsafe_guard_response(DELETE_LB).with_cause(*error),
                            ));
                        }
                        return Err(not_sent(*error));
                    }
                }
            };
            let current_sources = current.sources().map_err(|error| not_sent(*error))?.clone();
            bound
                .lock
                .activate(&evidence, &current_sources, Some(&bound.project))
                .map_err(|error| not_sent(*error))?;
            let mut bound_sources = bound.lock.sources().map_err(|error| not_sent(*error))?;
            let dispatch = if current
                .recheck(&evidence)
                .map_err(|error| not_sent(*error))?
                == "DELETING"
            {
                WriteDispatch::NotSent
            } else {
                bound_sources = crate::wire::product::target_lock::verify_route(
                    &self.session,
                    ctx,
                    &bound.lock,
                    &mut evidence,
                    (DELETE_LB, Method::DELETE, LB_ROUTE),
                )
                .await
                .map_err(|error| not_sent(*error))?;
                self.send_delete_locked(
                    ctx,
                    DELETE_LB,
                    LB_ROUTE,
                    id,
                    &[StatusCode::OK, StatusCode::ACCEPTED],
                    (&bound_sources, Some(&bound.lock)),
                    &mut evidence,
                )
                .await
                .map(drop)
                .map_err(|failure| {
                    let (error, partial, dispatch) = failure.into_parts();
                    let error = if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                        operation::unsafe_guard_response(DELETE_LB)
                    } else if error
                        .api_error()
                        .and_then(crate::ApiError::observed_status)
                        .is_some_and(|status| (300..400).contains(&status))
                    {
                        Error::new(ErrorClass::NotSettled).with_cause(error)
                    } else {
                        error
                    };
                    Failure::new(error, partial, dispatch)
                })?;
                WriteDispatch::MayHaveBeenSent
            };
            if input.no_wait {
                if dispatch == WriteDispatch::NotSent {
                    decide_with_sources(&evidence, &bound_sources, |_| ())
                        .map_err(|error| not_sent(*error))?;
                }
                return Ok(DeleteLoadBalancerOutput {});
            }

            let clock = self.session.clock();
            let settlement_deadline = clock.monotonic_now() + DELETE_BOUND;
            let wait = ctx.child_with_deadline(settlement_deadline);
            let preflight_gate = bound_sources;
            let mut continuation = SourceSet::default();
            let (class, reason, cause) = guarded_poll!(evidence, {
                let mut poll_sources = preflight_gate.clone();
                poll_sources.extend(&continuation);
                let poll = self
                    .load_balancer_progress(&wait, id, &poll_sources, &mut evidence, &bound.lock)
                    .await;
                if let Some(end) = wait.check(clock) {
                    let reason = match end {
                        ContextEnd::Cancelled => "confirmation cancelled by caller",
                        ContextEnd::DeadlineExceeded
                            if ctx
                                .deadline()
                                .is_some_and(|deadline| deadline <= settlement_deadline) =>
                        {
                            "confirmation stopped at the caller's deadline"
                        }
                        ContextEnd::DeadlineExceeded => "did not reach 404 within 15m0s",
                    };
                    break (
                        ErrorClass::NotSettled,
                        reason.into(),
                        Some(context_error(end)),
                    );
                }
                match poll.and_then(|status| {
                    let sources = status.sources()?.clone();
                    Ok((status.into_checked(&evidence)?, sources))
                }) {
                    Err(error) => {
                        let absence = match error.message_id_absence_sources(
                            AbsenceRoute::in_project(
                                "loadbalancer.GetLoadBalancer",
                                "GET",
                                LB_ROUTE,
                            ),
                            &[id],
                        ) {
                            Ok(absence) => absence,
                            Err(refusal) => {
                                break (
                                    ErrorClass::NotSettled,
                                    "confirmation read failed".into(),
                                    Some(*refusal.into_error(*error)),
                                );
                            }
                        };
                        if let Some(absence) = absence {
                            let mut decision = preflight_gate.clone();
                            decision.extend(&absence);
                            match decide_with_sources(&evidence, &decision, |_| ()) {
                                Ok(()) => return Ok(DeleteLoadBalancerOutput {}),
                                Err(refusal) => {
                                    break (
                                        ErrorClass::NotSettled,
                                        "confirmation read failed".into(),
                                        Some(*refusal),
                                    );
                                }
                            }
                        }
                        let reason = error
                            .api_error()
                            .map(|api| api.message())
                            .filter(|message| !message.is_empty())
                            .map_or_else(
                                || "confirmation read failed".into(),
                                |message| format!("confirmation read failed: {message}"),
                            );
                        break (ErrorClass::NotSettled, reason, Some(*error));
                    }
                    Ok((progress, row_sources)) => {
                        if progress == "ERROR" {
                            let mut decision = current_sources.clone();
                            decision.extend(&preflight_gate);
                            decision.extend(&row_sources);
                            match current.recheck(&evidence) {
                                Ok(status) if status != "ERROR" => {
                                    match decide_with_sources(&evidence, &decision, |_| ()) {
                                        Ok(()) => {
                                            break (ErrorClass::Failed, "is ERROR".into(), None);
                                        }
                                        Err(refusal) => {
                                            break (
                                                ErrorClass::NotSettled,
                                                "confirmation read failed".into(),
                                                Some(*refusal),
                                            );
                                        }
                                    }
                                }
                                Err(error) => {
                                    break (
                                        ErrorClass::NotSettled,
                                        "confirmation read failed".into(),
                                        Some(*error),
                                    );
                                }
                                Ok(_) => continuation = decision,
                            }
                        } else {
                            continuation = row_sources;
                        }
                        wait.child_with_deadline(clock.monotonic_now() + POLL_INTERVAL)
                            .wait(clock)
                            .await;
                    }
                }
            });
            let (prefix, advice) = match (class, dispatch) {
                (ErrorClass::Failed, _) => ("vngcloud: write failed", ""),
                (_, WriteDispatch::NotSent) => (
                    "vngcloud: write outcome not confirmed",
                    "; delete was already in progress and a rerun is safe",
                ),
                _ => (
                    "vngcloud: write outcome not confirmed",
                    "; delete was sent and a rerun is safe",
                ),
            };
            let safe_id = safe_text(id, &evidence);
            let message =
                format!("{prefix}: {DELETE_LB}: load balancer {safe_id} {reason}{advice}");
            let error = local(class, &message, &evidence);
            let error = match cause {
                Some(cause) => error.with_cause(cause),
                None => error,
            };
            let partial = evidence
                .can_retain_partial()
                .then_some(DeleteLoadBalancerOutput {});
            Err(Failure::new(error, partial, dispatch))
        })
    }

    /// Deletes an unused certificate and requires a complete HTTP 204 response.
    pub async fn delete_certificate(
        &self,
        ctx: &RequestContext,
        input: DeleteCertificateInput,
    ) -> Result<DeleteCertificateOutput, Failure<DeleteCertificateOutput>> {
        crate::wire::product::exit::finish!("loadbalancer.DeleteCertificate", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeleteCertificateInput::default()));
            let id = input.certificate_id.as_str();
            validate_ids(DELETE_CERT, &[("CertificateID", id)], PathIds::Strict)
                .map_err(|error| not_sent(*error))?;
            let mut evidence = Evidence::for_write();
            let cert_sources = match self.check_certificate(ctx, id, &mut evidence).await {
                Ok(sources) => sources,
                Err(error) => {
                    let error = if error.detail::<WriteError>().is_some() {
                        *error
                    } else {
                        self.certificate_not_found(
                            ctx,
                            id,
                            *error,
                            WriteDispatch::NotSent,
                            &mut evidence,
                        )
                        .await
                    };
                    return Err(not_sent(error));
                }
            };
            let result = self
                .send_delete::<()>(
                    ctx,
                    DELETE_CERT,
                    CERT_ROUTE,
                    id,
                    &[StatusCode::NO_CONTENT],
                    &cert_sources,
                    &mut evidence,
                )
                .await;
            let Err(failure) = result else {
                return Ok(DeleteCertificateOutput {});
            };
            let (error, _, dispatch) = failure.into_parts();
            if error.detail::<WriteError>() == Some(&WriteError::ResourceInUse) {
                let mut detail = format!(
                    "loadbalancer: certificate in use: {DELETE_CERT}: certificate {}",
                    safe_text(id, &evidence),
                );
                if let Some(api) = error.api_error() {
                    use std::fmt::Write as _;
                    let _ = write!(detail, ": {}", api.go_text());
                }
                let error = local(ErrorClass::Api, &detail, &evidence).with_cause(error);
                return Err(Failure::new(error, None, dispatch));
            }
            let error = self
                .certificate_not_found(ctx, id, error, dispatch, &mut evidence)
                .await;
            Err(Failure::new(error, None, dispatch))
        })
    }

    pub(super) async fn lock_load_balancer(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<OwnedMutexGuard<()>, Error> {
        let lock = {
            let mut locks = self
                .writes
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            locks.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        let clock = self.session.clock();
        let mut ended = std::pin::pin!(ctx.wait(clock));
        let mut locking = std::pin::pin!(lock.lock_owned());
        poll_fn(|cx| {
            if let Poll::Ready(end) = ended.as_mut().poll(cx) {
                return Poll::Ready(Err(context_error(end)));
            }
            locking.as_mut().poll(cx).map(Ok)
        })
        .await
    }

    async fn load_balancer_progress(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
        target_lock: &crate::wire::product::target_lock::TargetLock,
    ) -> Result<Guarded<String>, Box<Error>> {
        let read = Read {
            id: "loadbalancer.GetLoadBalancer",
            route: LB_ROUTE,
        };
        let row = self
            .read_guard_locked(
                ctx,
                super::wire::GuardRead(&read),
                &[("LoadBalancerID", id)],
                &[],
                (sources, Some(target_lock)),
                evidence,
                |text, evidence| {
                    let data = Envelope::parse(text, &read, evidence)?;
                    let body = data.canonical_raw(&read, evidence, "data")?;
                    let ZonedLoadBalancer(row) =
                        super::guard::parse(&read, body, &super::guard::LOAD_BALANCER, evidence)?;
                    if row.uuid != id || !super::child_deletes::valid_progress(&row.progress_status)
                    {
                        return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                    }
                    screen_input(evidence, [&*row.uuid, &row.progress_status])?;
                    Ok(super::guard::ProgressState {
                        uuid: row.uuid,
                        progress_status: row.progress_status,
                    })
                },
            )
            .await?;
        row.try_map(evidence, |row| Ok(row.progress_status))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Private delete helper threads target route, status policy, sources, and evidence"
    )]
    async fn send_delete<O>(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        route: &'static str,
        resource: &str,
        success: &'static [StatusCode],
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        self.send_delete_locked(ctx, id, route, resource, success, (sources, None), evidence)
            .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Locked deletes carry target, response policy and source receipts"
    )]
    async fn send_delete_locked<O>(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        route: &'static str,
        resource: &str,
        success: &'static [StatusCode],
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        let session = &self.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        screen_input(evidence, [resource]).map_err(|error| not_sent(*error))?;
        let project = session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| not_sent(evidence.screen_error(*error)))?;
        let path = [project.as_str(), resource];
        screen_input(evidence, path).map_err(|error| not_sent(*error))?;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let op = Operation {
            id,
            template: route,
            method: Method::DELETE,
            class: Classification::Write,
            retry: Retry::Repeatable,
            success,
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: true,
            no_output: true,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: false,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: id == DELETE_LB,
            report_redirect: id == DELETE_LB,
            retry_config: retry::Config::default(),
        };
        let result = operation::execute_raw(
            runtime,
            base,
            &op,
            &Options {
                target_lock,
                ..Options::with_sources(sources)
            },
            &path,
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let screen = |error: Error| evidence.screen_error(error);
        let reply = result.map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            Failure::new(screen(error), None, dispatch)
        })?;
        let status = reply.status;
        if success.contains(&status) {
            return Ok(reply);
        }
        let in_use = if id == DELETE_CERT {
            reply.clean_receipt().and_then(|receipt| {
                response::error_message_matches(
                    receipt.body(),
                    evidence.credentials(),
                    certificate_in_use,
                )
                .then(|| {
                    receipt
                        .guard_source((), ReceiptClass::Ordinary, evidence)
                        .ok()
                        .and_then(|proof| proof.sources().ok().cloned())
                })
                .flatten()
            })
        } else {
            None
        };
        reply
            .classify(id, success, (true, false, op.retry), false)
            .map_err(|error| {
                let mut error = screen(reply.with_absence(*error));
                if let Some(in_use_sources) = in_use {
                    error = decide_with_sources(evidence, &in_use_sources, |decision| {
                        resource_in_use(decision, error)
                    })
                    .unwrap_or_else(|error| *error);
                }
                if id == DELETE_CERT {
                    error = with_certificate_reconciliation(&reply, error, evidence);
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }
}

pub(super) fn resource_in_use(_: Decision<'_>, error: Error) -> Error {
    error.with_outer_detail(WriteError::ResourceInUse)
}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md withholds non-ASCII authenticated error messages"
)]
fn certificate_in_use(message: &str) -> bool {
    [b"in use".as_slice(), b"is used"]
        .into_iter()
        .any(|needle| {
            message
                .as_bytes()
                .windows(needle.len())
                .any(|piece| piece.eq_ignore_ascii_case(needle))
        })
}

pub(super) fn context_error(end: ContextEnd) -> Error {
    Error::new(match end {
        ContextEnd::Cancelled => ErrorClass::Cancelled,
        ContextEnd::DeadlineExceeded => ErrorClass::DeadlineExceeded,
    })
}

pub(super) fn safe_text<'a>(text: &'a str, evidence: &Evidence) -> &'a str {
    if evidence.text_reflects(text) {
        if evidence.text_reflects("<redacted>") {
            ""
        } else {
            "<redacted>"
        }
    } else {
        text
    }
}

pub(super) fn local(class: ErrorClass, message: &str, evidence: &Evidence) -> Error {
    Error::new(class).with_detail(RecoveryAdvice::new(safe_text(message, evidence)))
}

fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}
