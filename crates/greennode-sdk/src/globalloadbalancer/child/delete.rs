use super::request::GuardReply;
use super::*;
use crate::wire::product::{guard::guarded_poll, operation::RefusedGuard};
use serde_json::json;

const DELETE_POOL: &str = "globalloadbalancer.DeletePool";
const DELETE_LISTENER: &str = "globalloadbalancer.DeleteListener";

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes the only listener, verifying its parent, pool, and member group survive.
    pub async fn delete_listener(
        &self,
        ctx: &RequestContext,
        input: DeleteListenerInput,
    ) -> Result<DeleteListenerOutput, Failure<DeleteListenerOutput>> {
        crate::wire::product::exit::finish!("globalloadbalancer.DeleteListener", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; load_balancer_id, listener_id);
            let (glb, id) = (input.load_balancer_id.as_str(), input.listener_id.as_str());
            ids(
                DELETE_LISTENER,
                &[("LoadBalancerID", glb), ("ListenerID", id)],
            )
            .map_err(preflight)?;
            let mut run = self.start_child(DELETE_LISTENER)?;
            run.begin_delete_lock(Kind::Listener, glb, id)
                .map_err(preflight)?;
            run.screen_input(ctx, &json!([glb, id]))
                .map_err(preflight)?;
            for _ in 0..2 {
                let attempt = async {
                    let parent = run
                        .parent(ctx, glb, &SourceSet::default())
                        .await
                        .map_err(preflight)?;
                    let region = run.region(ctx, &parent).await.map_err(preflight)?;
                    let mut sources = region.sources().map_err(preflight)?.clone();
                    let listener = run
                        .read_guard::<ListenerWire>(ctx, LISTENER, &[glb, id], false, &sources)
                        .await
                        .map_err(preflight)?;
                    let listeners = run.listeners(ctx, glb, &sources).await.map_err(preflight)?;
                    let row = listener.recheck(&run.0.evidence).map_err(preflight)?;
                    if row.id != id
                        || row.glb != glb
                        || row.protocol != TCP
                        || !active(&row.status)
                        || !matches!(listeners.recheck(&run.0.evidence).map_err(preflight)?.as_slice(), [row] if row.id == id)
                        || !PathIds::Strict.allows(&row.pool)
                    {
                        return Err(preflight(refuse(
                            "the listener is not an eligible sole TCP listener",
                        )));
                    }
                    sources.extend(listener.sources().map_err(preflight)?);
                    sources.extend(listeners.sources().map_err(preflight)?);
                    let pool = run
                        .in_pool(ctx, glb, &row.pool, &sources)
                        .await
                        .map_err(preflight)?;
                    if !stable(pool.recheck(&run.0.evidence).map_err(preflight)?) {
                        return Err(preflight(refuse("the pool is not in a stable state")));
                    }
                    sources.extend(pool.sources().map_err(preflight)?);
                    let group = run
                        .sole_group(ctx, glb, &row.pool, &sources)
                        .await
                        .map_err(preflight)?;
                    let evidence = &run.0.evidence;
                    listeners.recheck(evidence).map_err(preflight)?;
                    let listener = listener.recheck(evidence).map_err(preflight)?;
                    pool.recheck(evidence).map_err(preflight)?;
                    let group_row = group.recheck(evidence).map_err(preflight)?;
                    if group_row.region != *region.recheck(evidence).map_err(preflight)? {
                        return Err(preflight(refuse(
                            "the member group is not the expected private group in the configured region",
                        )));
                    }
                    sources.extend(group.sources().map_err(preflight)?);
                    let plan = DeletePlan {
                        kind: Kind::Listener,
                        glb,
                        id,
                        pool: &listener.pool,
                        group: &group,
                        sources: &sources,
                    };
                    run.delete(ctx, plan, DeleteListenerOutput::new).await
                }.await;
                match attempt {
                    Err(_)
                        if run
                            .0
                            .lock
                            .as_ref()
                            .is_some_and(|lock| lock.restart_after_unauthorized()) =>
                    {
                        continue;
                    }
                    result => return result,
                }
            }
            Err(not_sent(Error::new(ErrorClass::Auth)))
        })
    }

    /// Deletes the listener-free pool and its one private group, then verifies their absence.
    pub async fn delete_pool(
        &self,
        ctx: &RequestContext,
        input: DeletePoolInput,
    ) -> Result<DeletePoolOutput, Failure<DeletePoolOutput>> {
        crate::wire::product::exit::finish!("globalloadbalancer.DeletePool", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; load_balancer_id, pool_id);
            let (glb, id) = (input.load_balancer_id.as_str(), input.pool_id.as_str());
            ids(DELETE_POOL, &[("LoadBalancerID", glb), ("PoolID", id)]).map_err(preflight)?;
            let mut run = self.start_child(DELETE_POOL)?;
            run.begin_delete_lock(Kind::Pool, glb, id)
                .map_err(preflight)?;
            run.screen_input(ctx, &json!([glb, id]))
                .map_err(preflight)?;
            for _ in 0..2 {
                let attempt = async {
                    let parent = run
                        .parent(ctx, glb, &SourceSet::default())
                        .await
                        .map_err(preflight)?;
                    let region = run.region(ctx, &parent).await.map_err(preflight)?;
                    let mut sources = region.sources().map_err(preflight)?.clone();
                    let pool = run
                        .in_pool(ctx, glb, id, &sources)
                        .await
                        .map_err(preflight)?;
                    if !stable(pool.recheck(&run.0.evidence).map_err(preflight)?) {
                        return Err(preflight(refuse("the pool is not in a stable state")));
                    }
                    sources.extend(pool.sources().map_err(preflight)?);
                    let listeners = run
                        .no_listeners(ctx, glb, &sources)
                        .await
                        .map_err(preflight)?;
                    sources.extend(listeners.sources().map_err(preflight)?);
                    let group = run
                        .sole_group(ctx, glb, id, &sources)
                        .await
                        .map_err(preflight)?;
                    let evidence = &run.0.evidence;
                    pool.recheck(evidence).map_err(preflight)?;
                    let group_row = group.recheck(evidence).map_err(preflight)?;
                    if group_row.region != *region.recheck(evidence).map_err(preflight)? {
                        return Err(preflight(refuse(
                            "the member group is not the expected private group with one backend",
                        )));
                    }
                    if !healthy(&group_row.status)
                        || !member(group_row).is_some_and(|m| healthy(&m.status))
                    {
                        return Err(preflight(refuse(
                            "the backend row is not settled; wait for a health status",
                        )));
                    }
                    sources.extend(group.sources().map_err(preflight)?);
                    let plan = DeletePlan {
                        kind: Kind::Pool,
                        glb,
                        id,
                        pool: id,
                        group: &group,
                        sources: &sources,
                    };
                    run.delete(ctx, plan, DeletePoolOutput::new).await
                }
                .await;
                match attempt {
                    Err(_)
                        if run
                            .0
                            .lock
                            .as_ref()
                            .is_some_and(|lock| lock.restart_after_unauthorized()) =>
                    {
                        continue;
                    }
                    result => return result,
                }
            }
            Err(not_sent(Error::new(ErrorClass::Auth)))
        })
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Pool,
    Listener,
}

struct DeletePlan<'a> {
    kind: Kind,
    glb: &'a str,
    id: &'a str,
    pool: &'a str,
    group: &'a Guarded<Group>,
    sources: &'a SourceSet,
}

impl Child<'_> {
    fn begin_delete_lock(&mut self, kind: Kind, glb: &str, id: &str) -> Result<(), Box<Error>> {
        use crate::wire::product::target_lock::{TargetLock, TargetRequest};
        let session = &self.0.client.session;
        if !session.locked_delete_endpoints_allowed() {
            return Err(Box::new(Error::new(ErrorClass::InvalidConfig)));
        }
        let invalid = || {
            Box::new(crate::wire::product::operation::unsafe_guard_response(
                self.0.id,
            ))
        };
        let base = session
            .endpoints()
            .global_load_balancer
            .as_ref()
            .ok_or_else(invalid)?;
        let dashboard = session.endpoints().dashboard.as_ref().ok_or_else(invalid)?;
        let route = |parts: &[&str]| -> Result<url::Url, Box<Error>> {
            url::Url::parse(
                &base
                    .route("v1/global-load-balancers", parts)
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())
        };
        let (template, collection) = match kind {
            Kind::Pool => (POOL, "global-pools"),
            Kind::Listener => (LISTENER, "global-listeners"),
        };
        let target = route(&[glb, collection, id])?;
        let caller = url::Url::parse(
            &dashboard
                .route("accounts-api/v1/auth/userinfo", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let make = |op, method, template, url| {
            TargetRequest::new(op, method, template, url, bytes::Bytes::new())
        };
        let mut lock = TargetLock::new(
            make(self.0.id, Method::GET, template, target.clone()),
            vec![make(
                "iam.GetCallerIdentity",
                Method::GET,
                "accounts-api/v1/auth/userinfo",
                caller,
            )],
            make(self.0.id, Method::DELETE, template, target.clone()),
            vec![make(self.0.id, Method::GET, template, target)],
            (session.region(), "glb", None, false),
        )?;
        lock.declare_guard(make(self.0.id, Method::GET, PARENT, route(&[glb])?))?;
        lock.declare_guard(make(
            self.0.id,
            Method::GET,
            POOLS,
            route(&[glb, "global-pools"])?,
        ))?;
        lock.declare_guard(make(
            self.0.id,
            Method::GET,
            LISTENERS,
            route(&[glb, "global-listeners"])?,
        ))?;
        if matches!(kind, Kind::Pool) {
            lock.declare_guard(make(
                self.0.id,
                Method::GET,
                GROUPS,
                route(&[glb, "global-pools", id, "pool-members"])?,
            ))?;
        }
        self.0.lock = Some(std::sync::Arc::new(lock));
        Ok(())
    }

    async fn in_pool(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        id: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<PoolWire>, Box<Error>> {
        let pools = self.pools(ctx, glb, sources).await?;
        let mut sources = sources.clone();
        sources.extend(pools.sources()?);
        let pool = match pools.recheck(&self.0.evidence)?.as_slice() {
            [] => Err(Box::new(local(
                ErrorClass::NotFound,
                "NotFound",
                "vngcloud: resource not found: the load balancer holds no pool",
            ))),
            [pool] if pool.id == id => self.exact_pool(ctx, glb, &sources, id, "").await,
            _ => Err(refuse(
                "the load balancer must hold exactly the expected pool",
            )),
        }?;
        Ok(pool.with_proofs_of(&pools))
    }

    async fn sole_group(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        pool: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Group>, Box<Error>> {
        let rows = self.groups(ctx, glb, sources, pool).await?;
        let [row] = rows.recheck(&self.0.evidence)?.as_slice() else {
            return Err(refuse("the pool must hold exactly one member group"));
        };
        let mut sources = sources.clone();
        sources.extend(rows.sources()?);
        let group = self.exact_group(ctx, glb, &sources, pool, &row.id).await?;
        Ok(group.with_proofs_of(&rows))
    }

    #[allow(clippy::result_large_err)]
    async fn delete<O: Serialize>(
        &mut self,
        ctx: &RequestContext,
        plan: DeletePlan<'_>,
        output: impl Fn(&str, &str, bool, &Evidence) -> O,
    ) -> Result<O, Failure<O>> {
        let result = |run: &Child<'_>, deleted| output(plan.glb, plan.id, deleted, &run.0.evidence);
        let template = match plan.kind {
            Kind::Pool => POOL,
            Kind::Listener => LISTENER,
        };
        let invalid = || {
            not_sent(crate::wire::product::operation::unsafe_guard_response(
                self.0.id,
            ))
        };
        if matches!(plan.kind, Kind::Listener) {
            let lock = self
                .0
                .lock
                .as_mut()
                .and_then(std::sync::Arc::get_mut)
                .ok_or_else(invalid)?;
            lock.declare_glb_pool_waits(plan.pool)
                .map_err(|error| not_sent(*error))?;
        }
        let project = self
            .0
            .client
            .session
            .project_id_context(ctx)
            .await
            .map_err(|error| not_sent(*error))?;
        self.0
            .lock
            .as_ref()
            .ok_or_else(invalid)?
            .activate(&self.0.evidence, plan.sources, project.as_deref())
            .map_err(|error| not_sent(*error))?;
        self.send(
            ctx,
            template,
            Method::DELETE,
            (&[plan.glb, plan.id], None),
            plan.sources,
            |run| Some(result(run, false)),
        )
        .await
        .map(drop)?;
        let wait = self.0.wait_context(ctx, DELETE_WAIT);
        let mut continuation = DeleteContinuation::default();
        let (reason, cause) = guarded_poll!(self.0.evidence, {
            if self.0.interrupted(&wait) {
                break ("delete confirmation interrupted", None);
            }
            match self.check_delete(&wait, &plan, &mut continuation).await {
                Ok(false) => self.0.pause(&wait).await,
                Ok(true) => {
                    if self.0.interrupted(&wait) {
                        break ("delete confirmation interrupted", None);
                    }
                    let out = result(self, true);
                    let evidence = &self.0.evidence;
                    let released = decide_with_sources(evidence, &continuation.sources, |_| {
                        self.0.safe_output(&out).then_some(out)
                    });
                    match released {
                        Ok(Some(out)) => return Ok(out),
                        Ok(None) => break ("output withheld", None),
                        Err(cause) => {
                            break (
                                "delete absence could not be proven",
                                Some(continuation.preserve_cause(evidence, cause)),
                            );
                        }
                    }
                }
                Err(CheckFailure { reason, cause }) => break (reason, cause),
            }
        });
        let failure = self.fail(reason, result(self, false));
        let Some(cause) = cause else {
            return Err(failure);
        };
        let (error, partial, dispatch) = failure.into_parts();
        Err(Failure::new(error.with_cause(*cause), partial, dispatch))
    }

    async fn check_delete(
        &mut self,
        ctx: &RequestContext,
        plan: &DeletePlan<'_>,
        continuation: &mut DeleteContinuation,
    ) -> Result<bool, CheckFailure> {
        let interrupted = |cause| CheckFailure {
            reason: "delete confirmation interrupted",
            cause: Some(cause),
        };
        let unproven = |cause| CheckFailure {
            reason: "delete absence could not be proven",
            cause: Some(cause),
        };
        let mut request_sources = plan.sources.clone();
        request_sources.extend(&continuation.sources);
        let mut reads = async {
            match plan.kind {
                Kind::Pool => {
                    let rows = self.pools(ctx, plan.glb, &request_sources).await?;
                    self.delete_reads(ctx, plan, (POOL, rows), &request_sources, |row| {
                        (row.id, row.status)
                    })
                    .await
                }
                Kind::Listener => {
                    let rows = self.listeners(ctx, plan.glb, &request_sources).await?;
                    self.delete_reads(ctx, plan, (LISTENER, rows), &request_sources, |row| {
                        (row.id, row.status)
                    })
                    .await
                }
            }
        }
        .await
        .map_err(|cause| interrupted(continuation.preserve_cause(&self.0.evidence, cause)))?;
        let mut sources = plan.sources.clone();
        sources.extend(&reads.continuation.sources);
        let evidence = &self.0.evidence;
        let decision = decide_with_sources(evidence, &sources, |_| reads.decision(plan.id))
            .map_err(|cause| unproven(reads.continuation.preserve_cause(evidence, cause)))??;
        match decision {
            DeleteState::Pending => {
                *continuation = reads.continuation;
                Ok(false)
            }
            DeleteState::Absent => {
                let survivors = self.survivors(ctx, plan, &sources).await.map_err(|cause| {
                    unproven(reads.continuation.preserve_cause(&self.0.evidence, cause))
                })?;
                sources.extend(&survivors);
                reads.continuation.sources = sources;
                *continuation = reads.continuation;
                Ok(true)
            }
        }
    }

    async fn delete_reads<T: GuardModel>(
        &mut self,
        ctx: &RequestContext,
        plan: &DeletePlan<'_>,
        (template, rows): (&'static str, Guarded<Vec<T>>),
        request_sources: &SourceSet,
        fields: impl Fn(T) -> (String, String),
    ) -> Result<DeleteReads, Box<Error>> {
        let (rows, proof) = rows.into_checked_parts(&self.0.evidence)?;
        let listed = rows.into_iter().any(|row| fields(row).0 == plan.id);
        let mut sources = proof.sources()?.clone();
        let mut request_sources = request_sources.clone();
        request_sources.extend(&sources);
        let (detail, absence) = match self
            .read_guard_reply(ctx, template, &[plan.glb, plan.id], false, &request_sources)
            .await?
        {
            GuardReply::Present(row) => {
                sources.extend(row.sources()?);
                (Some(fields(row.into_checked(&self.0.evidence)?)), None)
            }
            GuardReply::Absent {
                error,
                sources: absent,
            } => {
                sources.extend(&absent);
                (
                    None,
                    Some(DeleteAbsence {
                        error,
                        sources: absent,
                    }),
                )
            }
        };
        Ok(DeleteReads {
            listed,
            detail,
            continuation: DeleteContinuation { sources, absence },
        })
    }

    async fn survivors(
        &mut self,
        ctx: &RequestContext,
        plan: &DeletePlan<'_>,
        sources: &SourceSet,
    ) -> Result<SourceSet, Box<Error>> {
        let parent = self.parent(ctx, plan.glb, sources).await?;
        let mut request_sources = sources.clone();
        request_sources.extend(parent.sources()?);
        let mut proofs = parent.sources()?.clone();
        let expected = &plan.group.recheck(&self.0.evidence)?.id;
        match plan.kind {
            Kind::Pool => {
                let reply = self
                    .read_guard_reply::<Vec<Group>>(
                        ctx,
                        GROUPS,
                        &[plan.glb, plan.pool],
                        false,
                        &request_sources,
                    )
                    .await?;
                match reply {
                    GuardReply::Present(groups) => {
                        let rows = groups.recheck(&self.0.evidence)?;
                        self.unique(rows.iter().map(|row| row.id.as_str()), PathIds::Strict)?;
                        if rows.iter().any(|row| row.id == *expected) {
                            return Err(refuse("the member group is still listed"));
                        }
                        proofs.extend(groups.sources()?);
                    }
                    GuardReply::Absent { .. } => {
                        return Err(refuse("the member group list is unavailable"));
                    }
                }
            }
            Kind::Listener => {
                let pool = self
                    .in_pool(ctx, plan.glb, plan.pool, &request_sources)
                    .await?;
                request_sources.extend(pool.sources()?);
                let groups = self
                    .groups(ctx, plan.glb, &request_sources, plan.pool)
                    .await?;
                if !groups
                    .recheck(&self.0.evidence)?
                    .iter()
                    .any(|row| row.id == *expected)
                {
                    return Err(refuse("the member group did not survive"));
                }
                proofs.extend(pool.sources()?);
                proofs.extend(groups.sources()?);
            }
        }
        Ok(proofs)
    }
}

struct CheckFailure {
    reason: &'static str,
    cause: Option<Box<Error>>,
}

impl From<&'static str> for CheckFailure {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            cause: None,
        }
    }
}

#[derive(Default)]
struct DeleteContinuation {
    sources: SourceSet,
    absence: Option<DeleteAbsence>,
}

struct DeleteAbsence {
    error: Box<Error>,
    sources: SourceSet,
}

impl DeleteContinuation {
    fn preserve_cause(&mut self, evidence: &Evidence, cause: Box<Error>) -> Box<Error> {
        if cause.class() == ErrorClass::InvalidInput
            && cause.http_status().is_none()
            && cause.detail::<RefusedGuard>().is_some()
            && let Some(absence) = self
                .absence
                .take_if(|absence| decide_with_sources(evidence, &absence.sources, |_| ()).is_err())
        {
            return absence.error;
        }
        cause
    }
}

struct DeleteReads {
    listed: bool,
    detail: Option<(String, String)>,
    continuation: DeleteContinuation,
}

enum DeleteState {
    Pending,
    Absent,
}

impl DeleteReads {
    fn decision(&self, id: &str) -> Result<DeleteState, &'static str> {
        match &self.detail {
            Some((actual, _)) if actual != id => Err("delete detail ID mismatch"),
            Some((_, status)) if !deleting(status) => Err("delete status unrecognized"),
            Some(_) => Ok(DeleteState::Pending),
            None if self.listed => Ok(DeleteState::Pending),
            None => Ok(DeleteState::Absent),
        }
    }
}

fn stable(pool: &PoolWire) -> bool {
    active(&pool.status) && pool.health.as_ref().is_some_and(|h| active(&h.status))
}

fn deleting(status: &str) -> bool {
    healthy(status)
        || matches!(
            crate::go_text::go_upper(status).as_str(),
            "ACTIVE" | "DELETING" | "PENDING"
        )
}

#[cfg(test)]
#[path = "../tests/child/delete.rs"]
mod tests;
