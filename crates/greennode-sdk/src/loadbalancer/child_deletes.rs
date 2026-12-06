use super::deletes::resource_in_use;
use crate::wire::product::guard::{
    Guarded, ReceiptClass, SourceSet, decide_with_sources, guarded_poll,
};
#[path = "child_deletes/response.rs"]
mod reply;
mod send;
mod timing;
mod types;
pub(super) use reply::valid_progress;
use reply::{Child, busy};
pub use types::*;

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
        if child.kind != "policy" && !self.session.locked_delete_endpoints_allowed() {
            return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
        }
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
        let mut bound = if child.kind == "policy" {
            None
        } else {
            let kind = if child.kind == "pool" {
                "pools"
            } else {
                "listeners"
            };
            Some(
                self.delete_lock(
                    ctx,
                    &mut evidence,
                    child.operation,
                    child.load_balancer,
                    Some((kind, child.id)),
                )
                .await
                .map_err(|error| not_sent(*error))?,
            )
        };
        let mut write_sources = loop {
            let pass: Result<SourceSet, Box<Error>> = async {
                let lock = bound.as_ref().map(|bound| &bound.lock);
                let ready = self
                    .wait_child_ready(ctx, &child, &SourceSet::default(), &mut evidence, lock)
                    .await?;
                if child.kind == "pool" {
                    let sources = if let Some(lock) = lock {
                        crate::wire::product::target_lock::verify_route_after(
                            &self.session,
                            ctx,
                            lock,
                            &mut evidence,
                            (LISTENERS.id, Method::GET, LISTENERS.route),
                            &ready,
                        )
                        .await?
                    } else {
                        ready.clone()
                    };
                    let pool = self
                        .check_pool_in_use(ctx, &child, (&sources, lock), &mut evidence)
                        .await?;
                    let mut combined = ready;
                    combined.extend(&pool);
                    Ok(combined)
                } else {
                    Ok(ready)
                }
            }
            .await;
            match pass {
                Ok(sources) => break sources,
                Err(_)
                    if bound
                        .as_ref()
                        .is_some_and(|bound| bound.lock.restart_after_unauthorized()) =>
                {
                    let bound = bound.as_mut().expect("lock exists");
                    bound.project = bound
                        .lock
                        .bootstrap_project(&self.session, ctx, &mut evidence)
                        .await
                        .map_err(|error| not_sent(*error))?;
                }
                Err(error) => return Err(not_sent(*error)),
            }
        };
        if let Some(bound) = &bound {
            bound
                .lock
                .activate(&evidence, &write_sources, Some(&bound.project))
                .map_err(|error| not_sent(*error))?;
            write_sources = crate::wire::product::target_lock::verify_route_after(
                &self.session,
                ctx,
                &bound.lock,
                &mut evidence,
                (child.operation, Method::DELETE, child.read.route),
                &write_sources,
            )
            .await
            .map_err(|error| not_sent(*error))?;
        }
        let pool_sources = write_sources.clone();

        let mut project = None;
        let first = self
            .send_child_delete(
                ctx,
                &child,
                (
                    &write_sources,
                    bound.as_ref().map(|bound| &bound.lock),
                    &mut project,
                ),
                &mut evidence,
            )
            .await;
        let (first, busy) = match first {
            Err(failure) => match self.fallback_sources(
                failure.error(),
                (child.operation, Method::DELETE, child.read.route, child.ids),
                (project.as_deref(), &evidence),
                |status, body, evidence| reply::busy_refusal(&child, status, body, evidence),
            ) {
                Ok(busy) => (Err(failure), busy),
                Err(refusal) => {
                    let (error, partial, dispatch) = failure.into_parts();
                    (
                        Err(Failure::new(*refusal.into_error(error), partial, dispatch)),
                        None,
                    )
                }
            },
            Ok(reply) => (Ok(reply), None),
        };
        match (first, busy) {
            (Err(failure), Some(busy)) => {
                let busy_sources = busy;
                let mut retry_gate = pool_sources;
                retry_gate.extend(&busy_sources);
                let retry_ready = self
                    .wait_child_ready(
                        ctx,
                        &child,
                        &retry_gate,
                        &mut evidence,
                        bound.as_ref().map(|bound| &bound.lock),
                    )
                    .await
                    .map_err(|error| {
                        Failure::new(
                            child.in_use_refusal(*error, &evidence),
                            None,
                            failure.write_dispatch(),
                        )
                    })?;
                let mut fresh = retry_ready.clone();
                let mut retry_sources = retry_gate;
                retry_sources.extend(&retry_ready);
                if child.kind == "pool" {
                    let lock = bound.as_ref().map(|bound| &bound.lock);
                    if let Some(lock) = lock {
                        retry_sources = crate::wire::product::target_lock::verify_route_after(
                            &self.session,
                            ctx,
                            lock,
                            &mut evidence,
                            (LISTENERS.id, Method::GET, LISTENERS.route),
                            &retry_sources,
                        )
                        .await
                        .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                    }
                    let pool = self
                        .check_pool_in_use(ctx, &child, (&retry_sources, lock), &mut evidence)
                        .await
                        .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                    fresh.extend(&pool);
                    retry_sources.extend(&pool);
                }
                if let Some(bound) = &mut bound {
                    bound.lock = bound
                        .lock
                        .rebind(&evidence, &fresh)
                        .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                    retry_sources = bound
                        .lock
                        .sources()
                        .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                    retry_sources.extend(&busy_sources);
                    write_sources = retry_sources.clone();
                }
                self.send_child_delete(
                    ctx,
                    &child,
                    (
                        &retry_sources,
                        bound.as_ref().map(|bound| &bound.lock),
                        &mut project,
                    ),
                    &mut evidence,
                )
                .await
                .map_err(|failure| {
                    Failure::new(failure.into_parts().0, None, WriteDispatch::MayHaveBeenSent)
                })
            }
            (first, _) => first,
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
        if !no_wait
            && let Err(error) = self
                .confirm_child_deleted(
                    ctx,
                    &child,
                    &mut evidence,
                    (&write_sources, bound.as_ref().map(|bound| &bound.lock)),
                )
                .await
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
        target_lock: Option<&crate::wire::product::target_lock::TargetLock>,
    ) -> Result<SourceSet, Box<Error>> {
        let clock = self.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        let mut continuation = SourceSet::default();
        guarded_poll!(evidence, {
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let mut lb_req = gate.clone();
            lb_req.extend(&continuation);
            if let Some(lock) = target_lock {
                lb_req = crate::wire::product::target_lock::verify_route_after(
                    &self.session,
                    &wait,
                    lock,
                    evidence,
                    (LOAD_BALANCER.id, Method::GET, LOAD_BALANCER.route),
                    &lb_req,
                )
                .await?;
            }
            let lb = self
                .read_progress(
                    &wait,
                    &LOAD_BALANCER,
                    &lb_ids,
                    child.load_balancer,
                    (&lb_req, target_lock),
                    evidence,
                )
                .await;
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let lb = lb.map_err(|error| {
                if matches!(child.kind, "listener" | "pool")
                    && crate::wire::product::absence::is_not_found_diagnostic(&error)
                {
                    match error
                        .message_id_absence_sources(LOAD_BALANCER.absence(), &[child.load_balancer])
                    {
                        Ok(Some(sources))
                            if decide_with_sources(evidence, &sources, |_| ()).is_ok() =>
                        {
                            return Box::new(crate::wire::product::absence::proven_not_found(
                                child.operation,
                                evidence,
                            ));
                        }
                        Err(refusal) => {
                            return Box::new(refusal.map_preflight(*error, |cause| {
                                operation::unsafe_guard_response(child.operation).with_cause(cause)
                            }));
                        }
                        _ => {}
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
            let lb_ready = if matches!(child.kind, "listener" | "pool") {
                matches!(lb.recheck(evidence)?.as_str(), "CREATED" | "ERROR")
            } else {
                !busy(lb.recheck(evidence)?, true)
            };
            if lb_ready {
                let mut child_req = gate.clone();
                child_req.extend(&lb_sources);
                if let Some(lock) = target_lock {
                    child_req = crate::wire::product::target_lock::verify_route_after(
                        &self.session,
                        &wait,
                        lock,
                        evidence,
                        (child.read.id, Method::GET, child.read.route),
                        &child_req,
                    )
                    .await?;
                }
                let status = self
                    .read_progress(
                        &wait,
                        &child.read,
                        child.ids,
                        child.id,
                        (&child_req, target_lock),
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
        (gate, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<(), Box<Error>> {
        let clock = self.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        let mut continuation = gate.clone();
        guarded_poll!(evidence, {
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            if matches!(child.kind, "listener" | "pool") {
                let done = self
                    .confirm_listed_step(
                        &wait,
                        child,
                        evidence,
                        gate,
                        &mut continuation,
                        target_lock,
                    )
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
                    (&continuation, target_lock),
                    evidence,
                )
                .await;
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            match status {
                Err(error) => {
                    let absence = match error
                        .absence_sources(child.read.absence(), &path_values(child.ids))
                    {
                        Ok(Some(absence)) => absence,
                        Ok(None) => return Err(child.unconfirmed(evidence, *error)),
                        Err(refusal) => {
                            return Err(child.unconfirmed(evidence, *refusal.into_error(*error)));
                        }
                    };
                    let lb = self
                        .read_progress(
                            &wait,
                            &LOAD_BALANCER,
                            &lb_ids,
                            child.load_balancer,
                            (&absence, target_lock),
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
}

fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn path_values<'a>(ids: &[(&'static str, &'a str)]) -> Vec<&'a str> {
    ids.iter().map(|(_, value)| *value).collect()
}
