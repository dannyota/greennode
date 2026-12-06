use super::super::{decision, options::Options};
use super::*;

impl TargetLock {
    fn share_key(&self, (operation, method, template): RouteKey<'_>) -> decision::CacheKey {
        let route = decision::Route {
            operation,
            method: method.clone(),
            template,
            product: self._product,
            probe_project: self.require_project_probe,
            recovery: false,
        };
        let project = self
            .project
            .as_ref()
            .filter(|_| self.require_project_probe)
            .map(|(id, _)| id.as_str());
        decision::CacheKey::new(&route, &self._region, project)
    }

    fn pin_selected(&self, bearer: &Secret) -> Result<Zeroizing<[u8; 32]>, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref()).map_err(|_| refusal())?;
        mac.update(bearer.expose_secret().as_bytes());
        let shared = decision::bearer_digest(self.write.operation, bearer)?;
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending {
            return Err(refusal());
        }
        if let Some(expected) = state.digest.as_ref() {
            if mac.verify_slice(expected.as_ref()).is_err() {
                state.revoked = true;
                return Err(refusal());
            }
        } else {
            let mut digest = Zeroizing::new([0; 32]);
            digest.copy_from_slice(&mac.finalize().into_bytes());
            state.digest = Some(digest);
        }
        state.shared = Some(shared.clone());
        Ok(shared)
    }

    async fn shared_digest(
        &self,
        (session, ctx): (&crate::config::Session, &crate::RequestContext),
        key: &decision::CacheKey,
        source: &dyn super::super::sender::BearerSource,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        if super::super::exit::with_decision(|_| ()).is_none() {
            return Ok(None);
        }
        if let Some(shared) = self.state.lock().map_err(|_| refusal())?.shared.clone() {
            return Ok(Some(shared));
        }
        if !decision::cache::known(self.write.operation, key) {
            return Ok(None);
        }
        let selected =
            decision::Selected::select(ctx, session.clock(), source, self.write.operation).await?;
        self.pin_selected(selected.secret()).map(Some)
    }
}

type RouteKey<'a> = (&'static str, &'a Method, &'static str);

impl decision::Gate for TargetLock {
    fn project_discovery(&self) -> Option<&crate::discovery::Discovery> {
        TargetLock::project_discovery(self)
    }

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
        let shared = decision::record_caller(self.write.operation, caller).unwrap_or(Ok(()));
        let revoked = self.state.lock().is_ok_and(|state| state.revoked);
        let local = self.record_caller(caller);
        if shared.is_err() {
            self.revoke();
        }
        if local.is_err() && !revoked {
            decision::revoke();
        }
        shared.and(local)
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
    let key = lock.share_key((operation_id, &method, route));
    let shared = lock
        .shared_digest(
            (session, ctx),
            &key,
            source.unwrap_or_else(|| session.bearer_source()),
        )
        .await?;
    if let Some(digest) = &shared
        && let Some(hit) = decision::cache::lookup(operation_id, &key, digest)?
    {
        decision::Gate::accept_caller(lock, &hit.caller)?;
        sources.extend(&hit.sources);
        decide_with_sources(evidence, &sources, |_| ())?;
        let mut state = lock.state.lock().map_err(|_| refusal())?;
        if state.active != active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        state.sources = sources;
        state.verified_routes.push((operation_id, method, route));
        return Ok(state.sources.clone());
    }
    if source.is_some() {
        let mut state = lock.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending || state.active != active {
            return Err(refusal());
        }
        state.sources.extend(prerequisites);
    }
    let (caller, identity_caller) = decision::read_caller(
        session,
        ctx,
        lock,
        evidence,
        &sources,
        source.unwrap_or_else(|| session.bearer_source()),
    )
    .await?;
    sources.extend(caller.sources()?);
    let mut identity = caller.sources()?.clone();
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
        identity.extend(project.sources()?);
    }
    decide_with_sources(evidence, &sources, |_| ())?;
    let mut state = lock.state.lock().map_err(|_| refusal())?;
    if state.active != active || state.revoked || state.restart_pending {
        return Err(refusal());
    }
    if let Some(digest) = state.shared.clone() {
        let project = lock
            .project
            .as_ref()
            .filter(|_| lock.require_project_probe)
            .map(|(id, _)| id.clone());
        let hit = decision::Hit {
            caller: identity_caller,
            sources: identity,
            project,
        };
        decision::cache::store(operation_id, key, digest, hit).ok();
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
    .map(|(guarded, _)| guarded)
}
