use super::deletes::resource_in_use;
use crate::wire::product::guard::{
    Guarded, ReceiptClass, SourceSet, decide_with_sources, guarded_poll,
};
#[path = "child_deletes/response.rs"]
mod reply;
mod timing;
pub(super) use reply::valid_progress;
use reply::{Child, busy, message_has_phrase};
use timing::{check_confirm_time, check_ready_time};

use std::{collections::BTreeSet, time::Duration};

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::model::wire::WireField;
use crate::wire::product::{
    evidence::Evidence,
    operation::{self, Operation, RouteAuth},
    options::{Options, PathIds},
    redirect::{Classification, Retry},
    retry,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{ContextEnd, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::deletes::{context_error, local, safe_text};
use super::wire::{
    DecodeError, Envelope, PoolInUseRefusal, PoolInUseSource, Read, screen_input, validate_ids,
};
use super::{Client, Listener, Policy, Pool, WriteError, ZonedLoadBalancer, guard};

const LOAD_BALANCER: Read = Read {
    id: "loadbalancer.GetLoadBalancer",
    route: "v2/{}/loadBalancers/{}",
};
const LISTENERS: Read = Read {
    id: "loadbalancer.ListListeners",
    route: "v2/{}/loadBalancers/{}/listeners",
};
const INTERVAL: Duration = Duration::from_secs(5);
const BOUND: Duration = Duration::from_secs(10 * 60);

use super::write::BusyRefusal;

/// Identifies a pool to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeletePoolInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Target pool identifier.
    pub pool_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeletePoolInput {
    load_balancer_id,
    pool_id,
    no_wait
});

/// A pool delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeletePoolOutput {}

crate::wire::product::output::public_fields!(DeletePoolOutput {});

/// Identifies a listener to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeleteListenerInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Target listener identifier.
    pub listener_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteListenerInput {
    load_balancer_id,
    listener_id,
    no_wait
});

/// A listener delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeleteListenerOutput {}

crate::wire::product::output::public_fields!(DeleteListenerOutput {});

/// Identifies a policy to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeletePolicyInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Parent listener identifier.
    pub listener_id: String,
    /// Target policy identifier.
    pub policy_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeletePolicyInput {
    load_balancer_id,
    listener_id,
    policy_id,
    no_wait
});

/// A policy delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeletePolicyOutput {}

crate::wire::product::output::public_fields!(DeletePolicyOutput {});

type ChildFailure<T> = Result<T, Failure<T>>;

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes an unused pool and confirms that it is absent.
    pub async fn delete_pool(
        &self,
        ctx: &RequestContext,
        input: DeletePoolInput,
    ) -> ChildFailure<DeletePoolOutput> {
        crate::wire::product::exit::finish!("loadbalancer.DeletePool", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeletePoolInput::default()));
            self.delete_child(
                ctx,
                Child {
                    operation: "loadbalancer.DeletePool",
                    kind: "pool",
                    read: Read {
                        id: "loadbalancer.GetPool",
                        route: "v2/{}/loadBalancers/{}/pools/{}",
                    },
                    ids: &[
                        ("LoadBalancerID", &input.load_balancer_id),
                        ("PoolID", &input.pool_id),
                    ],
                    load_balancer: &input.load_balancer_id,
                    id: &input.pool_id,
                },
                input.no_wait,
            )
            .await
        })
    }

    /// Deletes a listener and confirms that it is absent.
    pub async fn delete_listener(
        &self,
        ctx: &RequestContext,
        input: DeleteListenerInput,
    ) -> ChildFailure<DeleteListenerOutput> {
        crate::wire::product::exit::finish!("loadbalancer.DeleteListener", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeleteListenerInput::default()));
            self.delete_child(
                ctx,
                Child {
                    operation: "loadbalancer.DeleteListener",
                    kind: "listener",
                    read: Read {
                        id: "loadbalancer.GetListener",
                        route: "v2/{}/loadBalancers/{}/listeners/{}",
                    },
                    ids: &[
                        ("LoadBalancerID", &input.load_balancer_id),
                        ("ListenerID", &input.listener_id),
                    ],
                    load_balancer: &input.load_balancer_id,
                    id: &input.listener_id,
                },
                input.no_wait,
            )
            .await
        })
    }

    /// Deletes an L7 policy and confirms that it is absent.
    pub async fn delete_policy(
        &self,
        ctx: &RequestContext,
        input: DeletePolicyInput,
    ) -> ChildFailure<DeletePolicyOutput> {
        crate::wire::product::exit::finish!("loadbalancer.DeletePolicy", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&DeletePolicyInput::default()));
            self.delete_child(
                ctx,
                Child {
                    operation: "loadbalancer.DeletePolicy",
                    kind: "policy",
                    read: Read {
                        id: "loadbalancer.GetPolicy",
                        route: "v2/{}/loadBalancers/{}/listeners/{}/l7policies/{}",
                    },
                    ids: &[
                        ("LoadBalancerID", &input.load_balancer_id),
                        ("ListenerID", &input.listener_id),
                        ("PolicyID", &input.policy_id),
                    ],
                    load_balancer: &input.load_balancer_id,
                    id: &input.policy_id,
                },
                input.no_wait,
            )
            .await
        })
    }

    async fn delete_child<O: Default>(
        &self,
        ctx: &RequestContext,
        child: Child<'_>,
        no_wait: bool,
    ) -> ChildFailure<O> {
        let mut evidence = Evidence::for_write();
        validate_ids(child.operation, child.ids, PathIds::Strict)
            .map_err(|error| not_sent(*error))?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        screen_input(&evidence, child.ids.iter().map(|(_, id)| *id))
            .map_err(|error| not_sent(*error))?;
        let _lock = self
            .lock_load_balancer(ctx, child.load_balancer)
            .await
            .map_err(not_sent)?;
        let pool_sources = if child.kind == "pool" {
            self.check_pool_in_use(ctx, &child, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?
        } else {
            SourceSet::default()
        };
        let ready_sources = self
            .wait_child_ready(ctx, &child, &pool_sources, &mut evidence)
            .await
            .map_err(|error| not_sent(*error))?;
        let mut write_sources = pool_sources.clone();
        write_sources.extend(&ready_sources);

        let first = self
            .send_child_delete(ctx, &child, &write_sources, &mut evidence)
            .await;
        match first {
            Err(failure)
                if let Some(busy) = failure.error().receipt_detail::<BusyRefusal>().cloned() =>
            {
                let busy_sources = busy
                    .sources()
                    .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?
                    .clone();
                let mut retry_gate = pool_sources;
                retry_gate.extend(&busy_sources);
                let retry_ready = self
                    .wait_child_ready(ctx, &child, &retry_gate, &mut evidence)
                    .await
                    .map_err(|error| {
                        Failure::new(
                            child.in_use_refusal(*error, &evidence),
                            None,
                            failure.write_dispatch(),
                        )
                    })?;
                let mut retry_sources = retry_gate;
                retry_sources.extend(&retry_ready);
                self.send_child_delete(ctx, &child, &retry_sources, &mut evidence)
                    .await
                    .map_err(|failure| {
                        Failure::new(failure.into_parts().0, None, WriteDispatch::MayHaveBeenSent)
                    })
            }
            first => first,
        }
        .map(drop)
        .map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            let error = if matches!(child.kind, "listener" | "pool")
                && crate::wire::product::absence::is_not_found_diagnostic(&error)
            {
                operation::unsafe_guard_response(child.operation)
            } else if matches!(child.kind, "listener" | "pool")
                && error
                    .api_error()
                    .and_then(crate::ApiError::observed_status)
                    .is_some_and(|status| (300..400).contains(&status))
            {
                Error::new(ErrorClass::NotSettled).with_cause(error)
            } else {
                error
            };
            Failure::new(error, None, dispatch)
        })?;
        if !no_wait && let Err(error) = self.confirm_child_deleted(ctx, &child, &mut evidence).await
        {
            let partial = evidence.can_retain_partial().then(O::default);
            return Err(Failure::new(
                *error,
                partial,
                WriteDispatch::MayHaveBeenSent,
            ));
        }
        Ok(O::default())
    }

    async fn wait_child_ready(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        gate: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        let clock = self.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        let mut continuation = SourceSet::default();
        guarded_poll!(evidence, {
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let mut lb_req = gate.clone();
            lb_req.extend(&continuation);
            let lb = self
                .read_progress(
                    &wait,
                    &LOAD_BALANCER,
                    &lb_ids,
                    child.load_balancer,
                    &lb_req,
                    evidence,
                )
                .await;
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let lb = lb.map_err(|error| {
                if matches!(child.kind, "listener" | "pool")
                    && crate::wire::product::absence::is_not_found_diagnostic(&error)
                {
                    if error
                        .message_id_absence_sources(LOAD_BALANCER.absence(), &[child.load_balancer])
                        .is_some_and(|sources| {
                            decide_with_sources(evidence, &sources, |_| ()).is_ok()
                        })
                    {
                        return Box::new(crate::wire::product::absence::proven_not_found(
                            child.operation,
                            evidence,
                        ));
                    }
                    return Box::new(operation::unsafe_guard_response(child.operation));
                }
                error
            })?;
            let lb_sources = lb.sources()?.clone();
            if matches!(child.kind, "listener" | "pool")
                && !reply::valid_progress(lb.recheck(evidence)?)
            {
                return Err(Box::new(operation::unsafe_guard_response(child.operation)));
            }
            if !busy(lb.recheck(evidence)?, true) {
                let mut child_req = gate.clone();
                child_req.extend(&lb_sources);
                let status = self
                    .read_progress(
                        &wait,
                        &child.read,
                        child.ids,
                        child.id,
                        &child_req,
                        evidence,
                    )
                    .await;
                check_ready_time(ctx, &wait, clock, child, evidence)?;
                let status = status.map_err(|error| {
                    if matches!(child.kind, "listener" | "pool")
                        && crate::wire::product::absence::is_not_found_diagnostic(&error)
                    {
                        return Box::new(operation::unsafe_guard_response(child.operation));
                    }
                    error
                })?;
                let child_sources = status.sources()?.clone();
                if matches!(child.kind, "listener" | "pool")
                    && !reply::valid_progress(status.recheck(evidence)?)
                {
                    return Err(Box::new(operation::unsafe_guard_response(child.operation)));
                }
                if !busy(status.recheck(evidence)?, false) && !busy(lb.recheck(evidence)?, true) {
                    let mut ready = lb_sources;
                    ready.extend(&child_sources);
                    return Ok(ready);
                }
                continuation = lb_sources;
                continuation.extend(&child_sources);
            } else {
                continuation = lb_sources;
            }
            wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                .wait(clock)
                .await;
        });
    }

    async fn confirm_child_deleted(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let clock = self.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        let mut continuation = SourceSet::default();
        guarded_poll!(evidence, {
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            if matches!(child.kind, "listener" | "pool") {
                let done = self
                    .confirm_listed_step(&wait, child, evidence, &mut continuation)
                    .await;
                check_confirm_time(ctx, &wait, clock, child, evidence)?;
                if done? {
                    return Ok(());
                }
                wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                    .wait(clock)
                    .await;
                continue;
            }
            let status = self
                .read_progress(
                    &wait,
                    &child.read,
                    child.ids,
                    child.id,
                    &continuation,
                    evidence,
                )
                .await;
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            match status {
                Err(error)
                    if let Some(absence) =
                        error.absence_sources(child.read.absence(), &path_values(child.ids)) =>
                {
                    let lb = self
                        .read_progress(
                            &wait,
                            &LOAD_BALANCER,
                            &lb_ids,
                            child.load_balancer,
                            &absence,
                            evidence,
                        )
                        .await;
                    check_confirm_time(ctx, &wait, clock, child, evidence)?;
                    let lb = lb.map_err(|error| child.unconfirmed(evidence, *error))?;
                    let lb_sources = lb
                        .sources()
                        .map_err(|error| child.unconfirmed(evidence, *error))?
                        .clone();
                    let mut decision = absence;
                    decision.extend(&lb_sources);
                    decide_with_sources(evidence, &decision, |_| ())
                        .map_err(|error| child.unconfirmed(evidence, *error))?;
                    let lb = lb
                        .into_checked(evidence)
                        .map_err(|error| child.unconfirmed(evidence, *error))?;
                    if lb == "ERROR" {
                        return Err(child.failed("load balancer", child.load_balancer, evidence));
                    }
                    if !busy(&lb, true) {
                        return Ok(());
                    }
                    continuation = decision;
                }
                Err(error) => return Err(child.unconfirmed(evidence, *error)),
                Ok(status) => {
                    let status_sources = status
                        .sources()
                        .map_err(|error| child.unconfirmed(evidence, *error))?
                        .clone();
                    if status
                        .into_checked(evidence)
                        .map_err(|error| child.unconfirmed(evidence, *error))?
                        == "ERROR"
                    {
                        return Err(child.failed(child.kind, child.id, evidence));
                    }
                    continuation = status_sources;
                }
            }
            wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                .wait(clock)
                .await;
        });
    }
    async fn send_child_delete(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<()>> {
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
            .chain(child.ids.iter().map(|(_, id)| *id))
            .collect();
        screen_input(evidence, path.iter().copied()).map_err(|error| not_sent(*error))?;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let operation = Operation {
            id: child.operation,
            template: child.read.route,
            method: Method::DELETE,
            class: Classification::Write,
            retry: Retry::Repeatable,
            success: &[StatusCode::OK, StatusCode::ACCEPTED],
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: true,
            no_output: true,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: false,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: matches!(child.kind, "listener" | "pool"),
            report_redirect: matches!(child.kind, "listener" | "pool"),
            retry_config: retry::Config::default(),
        };
        let result = operation::execute_raw(
            runtime,
            base,
            &operation,
            &Options::with_sources(sources),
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
        if operation.success.contains(&status) {
            if !operation::opaque_delete(operation.id) {
                reply
                    .check_discarded_acknowledgement(operation.id)
                    .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?;
            }
            return Ok(reply);
        }
        let scoped = matches!(child.kind, "listener" | "pool");
        let classified =
            if scoped && matches!(status, StatusCode::BAD_REQUEST | StatusCode::CONFLICT) {
                reply.clean_receipt().and_then(|receipt| {
                    #[derive(serde::Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Refusal {
                        message: String,
                    }
                    if receipt.body().len() > 4096 || std::str::from_utf8(receipt.body()).is_err() {
                        return None;
                    }
                    let refusal: Refusal =
                        crate::wire::product::lossy::from_slice(receipt.body()).ok()?;
                    let message = crate::go_text::go_lower(refusal.message.trim());
                    let parent = crate::go_text::go_lower(child.load_balancer);
                    let id = crate::go_text::go_lower(child.id);
                    let parent_busy = ["not ready", "updating", "creating", "deleting"]
                        .iter()
                        .any(|state| message == format!("load balancer id {parent} is {state}"));
                    let child_busy = if child.kind == "listener" {
                        message == format!("listener id {id} is not ready")
                    } else {
                        message == format!("pool id {id} is updating")
                    };
                    Some((
                        parent_busy || child_busy,
                        message.contains("is used in listener"),
                    ))
                })
            } else {
                None
            };
        let busy = if status.is_client_error()
            && (!scoped || classified.is_some_and(|value| value.0 && !value.1))
        {
            reply
                .clean_receipt()
                .map(|receipt| {
                    BusyRefusal::from_receipt(receipt, evidence, |message| {
                        message_has_phrase(
                            message,
                            &[
                                b"is not ready",
                                b"is updating",
                                b"is creating",
                                b"is deleting",
                            ],
                        )
                    })
                })
                .transpose()
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?
                .flatten()
        } else {
            None
        };
        let in_use = if child.kind == "pool" && classified.is_some_and(|value| value.1) {
            reply.clean_receipt().and_then(|receipt| {
                let refusal = PoolInUseRefusal(crate::error::SafeText::new("", &[]));
                let source = receipt
                    .guard_source((), ReceiptClass::Ordinary, evidence)
                    .ok()
                    .and_then(|proof| proof.sources().ok().cloned())?;
                Some((refusal, PoolInUseSource(source)))
            })
        } else {
            None
        };
        reply
            .classify(
                operation.id,
                operation.success,
                (true, false, operation.retry),
                evidence.credentials().is_empty(),
            )
            .map_err(|error| {
                let mut error = screen(reply.with_absence(*error));
                if scoped {
                    let code = crate::ApiError::fallback_code(Some(status.as_u16()));
                    let message = if classified.is_some_and(|value| value.0 || value.1) {
                        "decision request refused"
                    } else {
                        "decision request failed"
                    };
                    error = screen(error.with_api_diagnostic(
                        crate::error::SafeText::new(code, &[]),
                        crate::error::SafeText::new(message, &[]),
                    ));
                }
                if let Some((in_use, source)) = in_use {
                    error = child.in_use_refusal(
                        error.with_outer_detail(in_use).with_receipt_detail(source),
                        evidence,
                    );
                }
                if let Some(busy) = busy {
                    error = error.with_receipt_detail(busy);
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }
}

fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn path_values<'a>(ids: &[(&'static str, &'a str)]) -> Vec<&'a str> {
    ids.iter().map(|(_, value)| *value).collect()
}
