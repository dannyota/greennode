use super::*;
use crate::wire::strict_json::{Shape, ShapeField};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallerIdentity {
    pub(super) user_id: String,
    pub(super) account_id: i64,
    pub(super) user_type: String,
}

crate::error::debug_record!(CallerIdentity unit);

impl super::super::output::PublicOutput for CallerIdentity {
    fn public_reflects(
        &self,
        scan: &super::super::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.user_id, identifier, "userId", "user_id")
            || scan.field(&self.account_id, identifier, "accountId", "account_id")
            || scan.field(&self.user_type, identifier, "userType", "user_type")
    }
}

impl operation::Output for CallerIdentity {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "userId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "accountId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "userType",
            shape: Shape::Any,
        },
    ]);
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
struct CallerReply {
    #[serde(skip)]
    guarded: Option<Guarded<CallerIdentity>>,
}

impl operation::Output for CallerReply {
    const SCHEMA: Shape<'static> = <CallerIdentity as operation::Output>::SCHEMA;

    fn decode_response(
        op: &operation::Operation,
        response: &super::super::sender::Response,
    ) -> Result<Self, Box<Error>> {
        response.classify(op.id, op.success, (true, op.sensitive, op.retry), false)?;
        let evidence = Evidence::from_credentials(&response.credentials);
        let guarded = response.decode_source(&evidence, |_| {
            operation::decode_response::<CallerIdentity>(op, response)
        })?;
        Ok(Self {
            guarded: Some(guarded),
        })
    }
}

pub(crate) async fn verify_route(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    route: (&'static str, Method, &'static str),
) -> Result<SourceSet, Box<Error>> {
    super::verify_route_after(session, ctx, lock, evidence, route, &SourceSet::default()).await
}

pub(crate) async fn verify_route_after(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    route: (&'static str, Method, &'static str),
    prerequisites: &SourceSet,
) -> Result<SourceSet, Box<Error>> {
    verify_route_inner(session, ctx, lock, evidence, route, prerequisites, None).await
}

pub(crate) async fn verify_route_after_screened(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    route: (&'static str, Method, &'static str),
    prerequisites: &SourceSet,
    source: &dyn super::super::sender::BearerSource,
) -> Result<SourceSet, Box<Error>> {
    verify_route_inner(
        session,
        ctx,
        lock,
        evidence,
        route,
        prerequisites,
        Some(source),
    )
    .await
}

async fn verify_route_inner(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    (operation_id, method, route): (&'static str, Method, &'static str),
    prerequisites: &SourceSet,
    source: Option<&dyn super::super::sender::BearerSource>,
) -> Result<SourceSet, Box<Error>> {
    use std::future::Future;
    use std::task::Poll;
    let clock = session.clock();
    if let Some(end) = ctx.check(clock) {
        return Err(Box::new(end.into()));
    }
    let mut acquire = Box::pin(lock.identity_gate.lock());
    let mut ended = Box::pin(ctx.wait(clock));
    let _guard = std::future::poll_fn(|cx| {
        if let Poll::Ready(end) = ended.as_mut().poll(cx) {
            return Poll::Ready(Err(Box::new(Error::from(end))));
        }
        acquire.as_mut().poll(cx).map(Ok)
    })
    .await?;
    let refusal = || Box::new(operation::unsafe_guard_response(operation_id));
    let (active, cached) = {
        let state = lock.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending {
            return Err(refusal());
        }
        (
            state.active,
            state.verified_routes.iter().any(|(id, verb, template)| {
                *id == operation_id && *verb == method && *template == route
            }),
        )
    };
    let mut preflight = std::iter::once(&lock.preflight).chain(lock.guards.iter());
    let allowed = if active {
        preflight
            .chain(std::iter::once(&lock.write))
            .chain(lock.confirmations.iter())
            .any(|request| {
                request.operation == operation_id
                    && request.method == method
                    && request.route == route
            })
    } else {
        preflight.any(|request| {
            request.operation == operation_id && request.method == method && request.route == route
        })
    };
    let ordinary_glb = operation_id == lock.write.operation
        && matches!(
            operation_id,
            "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
        )
        && method == Method::GET
        && matches!(
            route,
            "v1/global-load-balancers/{}/global-pools"
                | "v1/global-load-balancers/{}/global-pools/{}"
                | "v1/global-load-balancers/{}/global-pools/{}/pool-members"
        );
    if !allowed && !ordinary_glb {
        lock.revoke();
        return Err(refusal());
    }
    let parent = lock
        .guards
        .iter()
        .find(|guard| guard.operation == "loadbalancer.GetLoadBalancer");
    if !active
        && matches!(
            lock.write.operation,
            "loadbalancer.DeleteListener" | "loadbalancer.DeletePool"
        )
        && operation_id == lock.preflight.operation
        && parent.is_none_or(|guard| !guard.in_sources(prerequisites))
    {
        lock.revoke();
        return Err(refusal());
    }
    if !active
        && operation_id == "loadbalancer.ListListeners"
        && lock.write.operation == "loadbalancer.DeletePool"
        && (!lock.preflight.in_sources(prerequisites)
            || parent.is_none_or(|guard| !guard.in_sources(prerequisites)))
    {
        lock.revoke();
        return Err(refusal());
    }
    let mut sources = lock.probe_sources()?;
    sources.extend(prerequisites);
    decide_with_sources(evidence, &sources, |_| ())?;
    if cached {
        return Ok(sources);
    }
    if source.is_some() {
        let mut state = lock.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending || state.active != active {
            return Err(refusal());
        }
        state.sources.extend(prerequisites);
    }
    let caller = read_caller_with_source(
        session,
        ctx,
        lock,
        evidence,
        &sources,
        source.unwrap_or_else(|| session.bearer_source()),
    )
    .await?;
    sources.extend(caller.sources()?);
    if lock.require_project_probe {
        let project = session
            .require_project_with_lock(ctx, evidence, lock, &sources)
            .await?;
        if lock
            .project
            .as_ref()
            .is_none_or(|(id, region)| &project.id != id || &project.region != region)
        {
            lock.revoke();
            return Err(refusal());
        }
        sources.extend(project.sources()?);
    }
    decide_with_sources(evidence, &sources, |_| ())?;
    let mut state = lock.state.lock().map_err(|_| refusal())?;
    if state.active != active || state.revoked || state.restart_pending {
        return Err(refusal());
    }
    state.sources = sources;
    state.verified_routes.push((operation_id, method, route));
    Ok(state.sources.clone())
}

pub(crate) async fn read_caller(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    sources: &SourceSet,
) -> Result<Guarded<CallerIdentity>, Box<Error>> {
    read_caller_with_source(
        session,
        ctx,
        lock,
        evidence,
        sources,
        session.bearer_source(),
    )
    .await
}

async fn read_caller_with_source(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
    sources: &SourceSet,
    source: &dyn super::super::sender::BearerSource,
) -> Result<Guarded<CallerIdentity>, Box<Error>> {
    use super::super::{
        options::Options,
        redirect::{Classification, Retry},
        retry,
    };
    let base = session
        .endpoints()
        .dashboard
        .as_ref()
        .ok_or_else(|| Box::new(operation::unsafe_guard_response("iam.GetCallerIdentity")))?;
    let op = operation::Operation {
        id: "iam.GetCallerIdentity",
        template: "accounts-api/v1/auth/userinfo",
        method: Method::GET,
        class: Classification::Read,
        retry: Retry::Once,
        success: &[http::StatusCode::OK],
        cap: 256 << 10,
        allow_recovery: false,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: operation::Reflection::Guard,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    };
    let options = Options {
        target_lock: Some(lock),
        ..Options::with_sources(sources)
    };
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    let (_, reply) = operation::execute_with_evidence::<CallerReply>(
        runtime,
        base,
        &op,
        &options,
        &[],
        &[],
        source,
        bytes::Bytes::new(),
        evidence,
    )
    .await
    .map_err(|failure| Box::new(failure.into_parts().0))?;
    let caller = reply
        .guarded
        .ok_or_else(|| Box::new(operation::unsafe_guard_response(op.id)))?;
    caller.try_map(evidence, |caller| {
        if caller.user_id.trim().is_empty()
            || caller.account_id <= 0
            || !matches!(
                caller.user_type.as_str(),
                "iam-user" | "root-user" | "user-sa"
            )
        {
            lock.revoke();
            return Err(Box::new(operation::unsafe_guard_response(op.id)));
        }
        lock.record_caller(&caller)?;
        Ok(caller)
    })
}
