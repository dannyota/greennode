use super::super::{decision, options::Options};
use super::*;

impl decision::Gate for TargetLock {
    fn operation(&self) -> &'static str {
        self.write.operation
    }

    fn options<'a>(&'a self, options: Options<'a>) -> Options<'a> {
        Options {
            target_lock: Some(self),
            ..options
        }
    }

    fn accept_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>> {
        self.record_caller(caller)?;
        decision::record_caller(self.write.operation, caller)
            .unwrap_or(Ok(()))
            .inspect_err(|_| self.revoke())
    }

    fn refuse(&self) {
        self.revoke();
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
    let caller = decision::read_caller(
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
    decision::read_caller(
        session,
        ctx,
        lock,
        evidence,
        sources,
        session.bearer_source(),
    )
    .await
}
