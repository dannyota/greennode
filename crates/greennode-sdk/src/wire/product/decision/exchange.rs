use super::{
    CacheKey, Hit, Pass, Route, bearer_digest, cache,
    identity::{read_caller, read_project, with_attempt_sources},
};
use crate::wire::product::{
    evidence::Evidence,
    exit,
    guard::{SourceSet, decide_with_sources},
    operation,
    options::{self, Options, PathIds},
    sender::{self, BearerSource, BearerToken},
    unauthorized::ObtainedAt,
};
use crate::{Error, RequestContext, Secret, config::Session, discovery::ProjectRead};
use std::{future::Future, pin::Pin, task::Poll};

fn product_base<'a>(
    set: &'a crate::endpoint::EndpointSet,
    product: &str,
) -> Option<&'a crate::endpoint::Base> {
    match product {
        "vserver" => &set.vserver,
        "glb" => &set.global_load_balancer,
        "vlb" => &set.vlb,
        "vnetwork" => &set.vnetwork,
        "global_load_balancer" => &set.global_load_balancer,
        "dns" => &set.dns,
        "container_registry" => &set.container_registry,
        "portal" => &set.portal,
        "dashboard" => &set.dashboard,
        "billing" => &set.billing,
        "monitor" => &set.monitor,
        "iam" => &set.iam,
        "storage" => &set.storage,
        "cdn" => &set.cdn,
        "vks" => &set.vks,
        "vserver_backup" => &set.vserver_backup,
        "backup_center" => &set.backup_center,
        "database" => &set.database,
        _ => &None,
    }
    .as_ref()
}

pub(in crate::wire::product) struct Selected<'a> {
    inner: &'a dyn BearerSource,
    bearer: BearerToken,
}

fn duplicate(bearer: &BearerToken) -> BearerToken {
    BearerToken {
        token: bearer.token.clone(),
        obtained_at: bearer.obtained_at.as_ref().map(|at| match at {
            ObtainedAt::InProcess(time) => ObtainedAt::InProcess(*time),
            ObtainedAt::Disk(time) => ObtainedAt::Disk(*time),
        }),
        signin_credentials: bearer.signin_credentials.clone(),
    }
}

impl<'a> Selected<'a> {
    pub(in crate::wire::product) async fn select(
        ctx: &RequestContext,
        clock: &dyn crate::Clock,
        inner: &'a dyn BearerSource,
        operation: &'static str,
    ) -> Result<Self, Box<Error>> {
        let mut credentials = sender::SentCredentials::default();
        let result = sender::acquire_bearer(ctx, clock, inner, &mut credentials).await;
        exit::observe_sent(&credentials);
        match result {
            Ok(bearer) => Ok(Self { inner, bearer }),
            Err(sender::Error::Provider(error)) => Err(error),
            Err(sender::Error::Context(end)) => Err(Box::new(end.into())),
            Err(_) => Err(Box::new(operation::unsafe_guard_response(operation))),
        }
    }

    pub(in crate::wire::product) fn secret(&self) -> &Secret {
        &self.bearer.token.access_token
    }
}

impl BearerSource for Selected<'_> {
    fn refreshable(&self) -> bool {
        self.inner.refreshable()
    }

    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, Error>> + Send + 'a>> {
        Box::pin(async move { Ok(duplicate(&self.bearer)) })
    }

    fn rejected<'a>(
        &'a self,
        ctx: &'a RequestContext,
        sent: &'a Secret,
        evict: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        self.inner.rejected(ctx, sent, evict)
    }
}

pub(crate) struct Verified<'a> {
    selected: Selected<'a>,
    sources: SourceSet,
    identity: SourceSet,
    project: Option<String>,
    pass: &'a Pass,
}

impl Verified<'_> {
    pub(crate) fn source(&self) -> &dyn BearerSource {
        &self.selected
    }

    #[allow(
        dead_code,
        reason = "Services adopt the exchange one decision at a time"
    )]
    pub(crate) fn route(&self) -> &Route {
        &self.pass.route
    }

    pub(crate) fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub(crate) fn sources(&self) -> &SourceSet {
        &self.sources
    }

    pub(crate) fn identity_sources(&self) -> &SourceSet {
        &self.identity
    }

    pub(crate) fn joined(&self, resource: &SourceSet) -> SourceSet {
        let mut sources = self.sources.clone();
        sources.extend(resource);
        sources
    }

    pub(crate) fn options(&self) -> Options<'_> {
        Options {
            decision: Some(self.pass),
            ..Options::with_sources(&self.sources)
        }
    }
}

pub(crate) struct Exchange<'a> {
    session: &'a Session,
    ctx: &'a RequestContext,
    project: Option<&'a str>,
    prerequisites: &'a SourceSet,
    resolve_project: bool,
    pass: Pass,
}

impl<'a> Exchange<'a> {
    pub(crate) fn new(
        session: &'a Session,
        ctx: &'a RequestContext,
        route: Route,
        project: Option<&'a str>,
        prerequisites: &'a SourceSet,
    ) -> Result<Self, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(route.operation));
        let endpoints = session.endpoints();
        let base = product_base(endpoints, route.product).and_then(|base| base.route("", &[]).ok());
        let probes = endpoints
            .dashboard
            .as_ref()
            .zip(endpoints.vserver.as_ref())
            .and_then(|(dashboard, vserver)| {
                Some((dashboard.route("", &[]).ok()?, vserver.route("", &[]).ok()?))
            });
        if route.operation.is_empty()
            || route.template.is_empty()
            || route.product.is_empty()
            || (project.is_some() && !route.probe_project)
            || project.is_some_and(|id| !PathIds::Strict.allows(id))
            || !session.decision_endpoints_allowed(route.product, route.probe_project)
            || exit::with_decision(|_| ()).is_none()
        {
            return Err(refusal());
        }
        let (base, probes) = base.zip(probes).ok_or_else(refusal)?;
        Ok(Self {
            session,
            ctx,
            project,
            prerequisites,
            resolve_project: false,
            pass: Pass::new(route, (base, probes), project.map(str::to_owned)),
        })
    }

    pub(crate) fn keeping_probe_failures(mut self) -> Result<Self, Box<Error>> {
        self.pass.probe_failures = http::StatusCode::from_u16(599).ok().and_then(|last| {
            options::FailureRule::range(http::StatusCode::BAD_REQUEST, last, false)
        });
        if self.pass.probe_failures.is_none() {
            return Err(self.pass.refusal());
        }
        Ok(self)
    }

    pub(crate) fn resolving_project(mut self) -> Self {
        self.resolve_project = self.pass.route.probe_project;
        self
    }

    pub(crate) fn restart(&self) -> bool {
        self.pass.restart()
    }

    fn validate_project(&self, project: Option<&str>) -> Result<(), Box<Error>> {
        if self
            .project
            .is_some_and(|expected| Some(expected) != project)
            || (self.resolve_project && project.is_none_or(|id| !PathIds::Strict.allows(id)))
        {
            return Err(self.pass.refusal());
        }
        Ok(())
    }

    pub(crate) async fn verify(&self, evidence: &mut Evidence) -> Result<Verified<'_>, Box<Error>> {
        let route = &self.pass.route;
        self.pass.check_open()?;
        let clock = self.session.clock();
        if let Some(end) = self.ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        let selected = Selected::select(
            self.ctx,
            clock,
            self.session.bearer_source(),
            route.operation,
        )
        .await?;
        let digest = bearer_digest(route.operation, selected.secret())?;
        let key = CacheKey::new(route, self.session.region(), self.project);
        let _guard = self.acquire_gate().await?;
        let mut sources = self.prerequisites.clone();
        if let Some(hit) = cache::lookup(route.operation, &key, &digest)? {
            self.validate_project(hit.project.as_deref())?;
            sources.extend(&hit.sources);
            decide_with_sources(evidence, &sources, |_| ())?;
            self.pass.set_verified(digest, hit.project.clone())?;
            return Ok(Verified {
                selected,
                sources,
                identity: hit.sources,
                project: hit.project,
                pass: &self.pass,
            });
        }
        let (caller, accepted) = read_caller(
            self.session,
            self.ctx,
            &self.pass,
            evidence,
            &sources,
            &selected,
        )
        .await
        .map_err(|error| with_attempt_sources(error, &sources))?;
        let mut identity = caller.sources()?.clone();
        sources.extend(&identity);
        let mut resolved = None;
        if route.probe_project {
            let read = if self.resolve_project {
                ProjectRead::DecisionBootstrap
            } else {
                ProjectRead::GuardedMetadata
            };
            let project = read_project(
                self.session,
                self.ctx,
                &self.pass,
                evidence,
                &sources,
                (&selected, read),
            )
            .await
            .map_err(|error| with_attempt_sources(error, &sources))?;
            self.validate_project(Some(&project.id))?;
            identity.extend(project.sources()?);
            sources.extend(project.sources()?);
            resolved = Some(project.id.clone());
        }
        decide_with_sources(evidence, &sources, |_| ())?;
        let hit = Hit {
            caller: accepted,
            sources: identity,
            project: resolved.clone(),
        };
        let identity = hit.sources.clone();
        cache::store(route.operation, key, digest.clone(), hit)?;
        self.pass.set_verified(digest, resolved.clone())?;
        Ok(Verified {
            selected,
            sources,
            identity,
            project: resolved,
            pass: &self.pass,
        })
    }

    async fn acquire_gate(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, Box<Error>> {
        let clock = self.session.clock();
        let gate =
            exit::with_decision(|scope| scope.gate.clone()).ok_or_else(|| self.pass.refusal())?;
        let mut acquire = Box::pin(gate.lock_owned());
        let mut ended = Box::pin(self.ctx.wait(clock));
        std::future::poll_fn(|cx| {
            if let Poll::Ready(end) = ended.as_mut().poll(cx) {
                return Poll::Ready(Err(Box::new(Error::from(end))));
            }
            acquire.as_mut().poll(cx).map(Ok)
        })
        .await
    }
}
