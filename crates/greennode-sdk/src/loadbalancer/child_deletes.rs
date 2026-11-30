use super::deletes::resource_in_use;
use crate::wire::product::guard::decide;
use crate::wire::product::guard::{Guarded, guarded_poll};
#[path = "child_deletes/response.rs"]
mod reply;
mod timing;
use reply::{busy, canonical_field, message_has_phrase};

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
    DecodeError, Envelope, PoolInUseRefusal, Read, pool_in_use_refusal, screen_input, validate_ids,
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

macro_rules! shape {
    ($($key:literal),* ; $($nested:literal => $shape:expr),* $(,)?) => {
        Shape::Object(&[
            $(ShapeField { name: $key, shape: Shape::Any },)*
            $(ShapeField { name: $nested, shape: $shape },)*
        ])
    };
}

const MONITOR: Shape<'_> = shape!("timeout", "createdAt", "updatedAt", "domainName",
    "httpVersion", "healthCheckProtocol", "interval", "healthyThreshold", "unhealthyThreshold",
    "healthCheckMethod", "healthCheckPath", "successCode", "progressStatus", "displayStatus";);
const MEMBER: Shape<'_> = shape!("uuid", "address", "protocolPort", "weight", "monitorPort",
    "subnetId", "name", "poolId", "typeCreate", "backup", "displayStatus", "createdAt",
    "updateAt", "createdBy", "progressStatus";);
const POOL: Shape<'_> = shape!("uuid", "name", "protocol", "description", "loadBalanceMethod",
    "displayStatus", "progressStatus", "stickiness", "tlsEncryption";
    "members" => Shape::Array(&MEMBER), "healthMonitor" => MONITOR);
const HEADER: Shape<'_> = shape!("headerName", "headerValue";);
const LISTENER: Shape<'_> = shape!("uuid", "name", "description", "protocol", "protocolPort",
    "connectionLimit", "defaultPoolId", "defaultPoolName", "timeoutClient", "timeoutMember",
    "timeoutConnection", "allowedCidrs", "certificateAuthorities", "displayStatus", "createdAt",
    "updatedAt", "defaultCertificateAuthority", "clientCertificateAuthentication", "progressStatus";
    "insertHeaders" => Shape::Array(&HEADER));
const RULE: Shape<'_> = shape!("uuid", "compareType", "ruleValue", "ruleType", "provisioningStatus", "operatingStatus";);
const POLICY: Shape<'_> = shape!("uuid", "name", "description", "redirectPoolId", "redirectPoolName",
    "action", "redirectUrl", "redirectHttpCode", "keepQueryString", "position", "displayStatus",
    "createdAt", "updatedAt", "progressStatus"; "l7Rules" => Shape::Array(&RULE));

use super::write::BusyRefusal;

/// Identifies a pool to delete and controls confirmation.
#[derive(Clone, Default)]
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

struct Child<'a> {
    operation: &'static str,
    kind: &'static str,
    read: Read,
    ids: &'a [(&'static str, &'a str)],
    load_balancer: &'a str,
    id: &'a str,
}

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
        crate::wire::product::exit::finish!(async {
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
        crate::wire::product::exit::finish!(async {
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
        crate::wire::product::exit::finish!(async {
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
        if child.kind == "pool" {
            self.check_pool_in_use(ctx, &child, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
        }
        self.wait_child_ready(ctx, &child, &mut evidence)
            .await
            .map_err(|error| not_sent(*error))?;

        let first = self.send_child_delete(ctx, &child, &mut evidence).await;
        match first {
            Err(failure)
                if let Some(busy) = failure.error().internal_detail::<BusyRefusal>().cloned() =>
            {
                self.wait_child_ready(ctx, &child, &mut evidence)
                    .await
                    .map_err(|error| {
                        Failure::new(
                            child.in_use_refusal(*error, &evidence),
                            None,
                            failure.write_dispatch(),
                        )
                    })?;
                busy.retain(&mut evidence)
                    .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                self.send_child_delete(ctx, &child, &mut evidence)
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

    async fn check_pool_in_use(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let text = self
            .read_guard_text(
                ctx,
                super::wire::GuardRead(&LISTENERS),
                &[("LoadBalancerID", child.load_balancer)],
                &[],
                evidence,
            )
            .await?;
        let wrapper = Envelope::parse(&text, &LISTENERS, evidence)?;
        let raw = wrapper.canonical_raw(&LISTENERS, evidence, "data")?;
        if raw == "null" {
            return Err(Box::new(LISTENERS.api(
                "",
                "list response had no data",
                evidence,
            )));
        }
        let rows: Vec<&RawValue> = serde_json::from_str(raw)
            .map_err(|_| LISTENERS.decode_error(evidence, DecodeError::InvalidShape))?;
        let mut seen = BTreeSet::new();
        let mut used_by = None;
        for row in rows {
            let fields = Envelope::parse(row.get(), &LISTENERS, evidence)?;
            let id: String = canonical_field(&fields, &LISTENERS, evidence, "uuid")?;
            let default: String = canonical_field(&fields, &LISTENERS, evidence, "defaultPoolId")?;
            if (!evidence.text_reflects(&id) && !PathIds::WithUnderscore.allows(&id))
                || (!default.is_empty() && !PathIds::WithUnderscore.allows(&default))
                || !seen.insert(id.clone())
            {
                return Err(LISTENERS.decode_error(evidence, DecodeError::InvalidShape));
            }
            screen_input(evidence, [default.as_str()])?;
            if default == child.id {
                used_by.get_or_insert(id);
            }
        }
        if let Some(id) = used_by {
            let id = safe_text(&id, evidence);
            let message = format!(
                "loadbalancer: resource in use: {}: pool {} is used in listener {id} as its default pool",
                child.operation, child.id
            );
            return Err(Box::new(decide(evidence, |decision| {
                resource_in_use(decision, local(ErrorClass::Api, &message, evidence))
            })?));
        }
        Ok(())
    }

    async fn wait_child_ready(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let clock = self.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        guarded_poll!(evidence, {
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let lb = self
                .read_progress(
                    &wait,
                    &LOAD_BALANCER,
                    &lb_ids,
                    child.load_balancer,
                    evidence,
                )
                .await;
            check_ready_time(ctx, &wait, clock, child, evidence)?;
            let lb = lb?;
            if !busy(lb.recheck(evidence)?, true) {
                let status = self
                    .read_progress(&wait, &child.read, child.ids, child.id, evidence)
                    .await;
                check_ready_time(ctx, &wait, clock, child, evidence)?;
                if !busy(status?.recheck(evidence)?, false) && !busy(lb.recheck(evidence)?, true) {
                    return Ok(());
                }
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
        guarded_poll!(evidence, {
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            let checkpoint = evidence.guard_checkpoint();
            let status = self
                .read_progress(&wait, &child.read, child.ids, child.id, evidence)
                .await;
            check_confirm_time(ctx, &wait, clock, child, evidence)?;
            match status {
                Err(error)
                    if evidence
                        .use_absence(
                            &error,
                            child.read.id,
                            "GET",
                            child.read.route,
                            &path_values(child.ids),
                        )
                        .map_err(|error| child.unconfirmed(evidence, *error))? =>
                {
                    let absence = Guarded::from_checkpoint((), evidence, checkpoint)
                        .map_err(|error| child.unconfirmed(evidence, *error))?;
                    let lb = self
                        .read_progress(
                            &wait,
                            &LOAD_BALANCER,
                            &lb_ids,
                            child.load_balancer,
                            evidence,
                        )
                        .await;
                    check_confirm_time(ctx, &wait, clock, child, evidence)?;
                    absence
                        .recheck(evidence)
                        .map_err(|error| child.unconfirmed(evidence, *error))?;
                    let lb = lb
                        .and_then(|lb| lb.into_checked(evidence))
                        .map_err(|error| child.unconfirmed(evidence, *error))?;
                    if lb == "ERROR" {
                        return Err(child.failed("load balancer", child.load_balancer, evidence));
                    }
                    if !busy(&lb, true) {
                        return Ok(());
                    }
                }
                Err(error) => return Err(child.unconfirmed(evidence, *error)),
                Ok(status) => {
                    if status
                        .recheck(evidence)
                        .map_err(|error| child.unconfirmed(evidence, *error))?
                        == "ERROR"
                    {
                        return Err(child.failed(child.kind, child.id, evidence));
                    }
                }
            }
            wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                .wait(clock)
                .await;
        });
    }

    async fn read_progress(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[(&str, &str)],
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Guarded<String>, Box<Error>> {
        let text = self
            .read_guard_text(ctx, super::wire::GuardRead(read), ids, &[], evidence)
            .await?;
        let wrapper = Envelope::parse(&text, read, evidence)?;
        let data = wrapper.canonical_raw(read, evidence, "data")?;
        macro_rules! typed_progress {
            ($model:ty, $shape:expr $(, $inner:tt)?) => {{
                let row: $model = guard::parse(read, data, &$shape, evidence)?;
                (row$(.$inner)?.uuid, row$(.$inner)?.progress_status)
            }};
        }
        let (uuid, progress) = match read.id {
            "loadbalancer.GetPool" => typed_progress!(Pool, POOL),
            "loadbalancer.GetListener" => typed_progress!(Listener, LISTENER),
            "loadbalancer.GetPolicy" => typed_progress!(Policy, POLICY),
            _ => typed_progress!(ZonedLoadBalancer, guard::LOAD_BALANCER, 0),
        };
        if uuid != id || progress.is_empty() {
            return Err(read.decode_error(evidence, DecodeError::InvalidShape));
        }
        screen_input(evidence, [uuid.as_str(), progress.as_str()])?;
        Guarded::latest(progress, evidence)
    }

    async fn send_child_delete(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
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
            no_redirect: false,
            report_redirect: false,
            retry_config: retry::Config::default(),
        };
        let result = operation::execute_raw(
            runtime,
            base,
            &operation,
            &Options::DEFAULT,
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
            reply
                .check_discarded_acknowledgement(operation.id)
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?;
            return Ok(reply);
        }
        let busy = if status.is_client_error() {
            reply
                .clean_receipt()
                .map(|receipt| {
                    BusyRefusal::from_receipt(receipt, evidence.credentials(), |message| {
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
        let in_use = if child.kind == "pool" && !operation.success.contains(&status) {
            reply
                .clean_receipt()
                .and_then(|receipt| pool_in_use_refusal(&receipt, evidence))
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
                let mut error = screen(error.with_clean_absence(reply.clean_absence()));
                if let Some(in_use) = in_use {
                    error = child.in_use_refusal(error.with_outer_detail(in_use), evidence);
                }
                if let Some(busy) = busy {
                    error = error.with_private_detail(busy);
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }
}

impl Child<'_> {
    fn in_use_refusal(&self, error: Error, evidence: &Evidence) -> Error {
        let Some(PoolInUseRefusal(_private_message)) = error
            .detail::<PoolInUseRefusal>()
            .filter(|_| self.kind == "pool")
        else {
            return error;
        };
        let id = safe_text(self.id, evidence);
        let reason = error
            .api_error()
            .map_or_else(String::new, |api| format!(": {}", api.go_text()));
        let message = format!(
            "loadbalancer: resource in use: {}: pool {id}{reason}",
            self.operation
        );
        decide(evidence, |decision| {
            resource_in_use(
                decision,
                local(ErrorClass::Api, &message, evidence).with_cause(error),
            )
        })
        .unwrap_or_else(|error| *error)
    }

    fn failed(&self, kind: &str, id: &str, evidence: &Evidence) -> Box<Error> {
        let id = safe_text(id, evidence);
        let message = format!(
            "vngcloud: write failed: {}: {kind} {id} is ERROR",
            self.operation
        );
        Box::new(local(ErrorClass::Failed, &message, evidence))
    }

    fn unconfirmed(&self, evidence: &Evidence, cause: Error) -> Box<Error> {
        let id = safe_text(self.id, evidence);
        let reason = match cause.api_error() {
            Some(api) if cause.detail::<DecodeError>().is_some() && !api.message().is_empty() => {
                api.message().to_owned()
            }
            Some(api) => api.go_text(),
            None => "confirmation read failed".into(),
        };
        let message = format!(
            "vngcloud: write outcome not confirmed: {}: {} {id}: {reason}",
            self.operation, self.kind
        );
        Box::new(local(ErrorClass::NotSettled, &message, evidence).with_cause(cause))
    }
}

fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn path_values<'a>(ids: &[(&'static str, &'a str)]) -> Vec<&'a str> {
    ids.iter().map(|(_, value)| *value).collect()
}
