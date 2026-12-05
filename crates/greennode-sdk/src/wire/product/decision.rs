mod identity;
#[cfg(test)]
mod tests;

pub(crate) use identity::{CallerIdentity, Gate, read_caller, read_project};

use super::{
    evidence::Evidence,
    exit,
    guard::{SourceSet, decide_with_sources},
    operation,
    options::{Options, PathIds},
    sender::{self, BearerSource, BearerToken},
    unauthorized::ObtainedAt,
};
use crate::{Error, RequestContext, Secret, config::Session, discovery::ProjectRead};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::{future::Future, pin::Pin, sync::Mutex, task::Poll};
use zeroize::Zeroizing;

const CACHE_LIMIT: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::wire::product) enum UnauthorizedAction {
    Active,
    Restart,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) operation: &'static str,
    pub(crate) template: &'static str,
    pub(crate) product: &'static str,
    pub(crate) probe_project: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    route: Route,
    region: String,
    project: Option<String>,
}

struct Entry {
    bearer: Zeroizing<[u8; 32]>,
    key: CacheKey,
    sources: SourceSet,
}

#[derive(Default)]
struct State {
    key: Option<Zeroizing<[u8; 32]>>,
    caller: Option<Zeroizing<[u8; 32]>>,
    revoked: bool,
    cache: Vec<Entry>,
}

impl State {
    fn ensure_key(&mut self) -> Result<(), ()> {
        if self.key.is_none() {
            let mut key = Zeroizing::new([0; 32]);
            getrandom::fill(key.as_mut()).map_err(|_| ())?;
            self.key = Some(key);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in crate::wire::product) struct Scope {
    gate: std::sync::Arc<tokio::sync::Mutex<()>>,
    state: Mutex<State>,
}

pub(in crate::wire::product) fn revoked() -> bool {
    exit::with_decision(|scope| scope.state.lock().map_or(true, |state| state.revoked))
        .unwrap_or(false)
}

pub(in crate::wire::product) fn record_caller(
    operation: &'static str,
    caller: &CallerIdentity,
) -> Option<Result<(), Box<Error>>> {
    let refusal = || Box::new(operation::unsafe_guard_response(operation));
    exit::with_decision(|scope| {
        let mut state = scope.state.lock().map_err(|_| refusal())?;
        if state.revoked {
            return Err(refusal());
        }
        state.ensure_key().map_err(|_| refusal())?;
        let State {
            key,
            caller: stored,
            revoked,
            ..
        } = &mut *state;
        let key = key.as_ref().ok_or_else(refusal)?;
        let mac = caller.mac(key.as_ref()).ok_or_else(refusal)?;
        if let Some(expected) = stored {
            if mac.verify_slice(expected.as_ref()).is_err() {
                *revoked = true;
                return Err(refusal());
            }
        } else {
            let mut digest = Zeroizing::new([0; 32]);
            digest.copy_from_slice(&mac.finalize().into_bytes());
            *stored = Some(digest);
        }
        Ok(())
    })
}

fn bearer_digest(
    operation: &'static str,
    bearer: &Secret,
) -> Result<Zeroizing<[u8; 32]>, Box<Error>> {
    let refusal = || Box::new(operation::unsafe_guard_response(operation));
    exit::with_decision(|scope| {
        let mut state = scope.state.lock().map_err(|_| refusal())?;
        state.ensure_key().map_err(|_| refusal())?;
        let key = state.key.as_ref().ok_or_else(refusal)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_ref()).map_err(|_| refusal())?;
        mac.update(b"greennode decision bearer\0");
        mac.update(bearer.expose_secret().as_bytes());
        let mut digest = Zeroizing::new([0; 32]);
        digest.copy_from_slice(&mac.finalize().into_bytes());
        Ok(digest)
    })
    .unwrap_or_else(|| Err(refusal()))
}

pub(crate) struct Pass {
    operation: &'static str,
    state: Mutex<PassState>,
}

#[derive(Default)]
struct PassState {
    recovery_used: bool,
    restart_pending: bool,
}

impl std::fmt::Debug for Pass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pass")
    }
}

impl Pass {
    fn new(operation: &'static str) -> Self {
        Self {
            operation,
            state: Mutex::new(PassState::default()),
        }
    }

    fn refusal(&self) -> Box<Error> {
        Box::new(operation::unsafe_guard_response(self.operation))
    }

    pub(in crate::wire::product) fn before_send(&self) -> Result<(), Box<Error>> {
        let state = self.state.lock().map_err(|_| self.refusal())?;
        if state.restart_pending || revoked() {
            return Err(self.refusal());
        }
        Ok(())
    }

    pub(in crate::wire::product) fn unauthorized_action(
        &self,
        can_retry: bool,
    ) -> UnauthorizedAction {
        let Ok(mut state) = self.state.lock() else {
            return UnauthorizedAction::Exhausted;
        };
        if !revoked() && !state.recovery_used && can_retry {
            state.recovery_used = true;
            state.restart_pending = true;
            UnauthorizedAction::Restart
        } else {
            UnauthorizedAction::Exhausted
        }
    }

    fn restart(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !state.restart_pending || revoked() {
            return false;
        }
        state.restart_pending = false;
        true
    }
}

impl Gate for Pass {
    fn operation(&self) -> &'static str {
        self.operation
    }

    fn options<'a>(&'a self, options: Options<'a>) -> Options<'a> {
        Options {
            decision: Some(self),
            ..options
        }
    }

    fn accept_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>> {
        record_caller(self.operation, caller).unwrap_or_else(|| Err(self.refusal()))
    }

    fn refuse(&self) {}
}

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
pub(crate) struct Selected<'a> {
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

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
impl<'a> Selected<'a> {
    async fn select(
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

    fn secret(&self) -> &Secret {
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

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
pub(crate) struct Verified<'a> {
    selected: Selected<'a>,
    sources: SourceSet,
    pass: &'a Pass,
}

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
impl Verified<'_> {
    pub(crate) fn source(&self) -> &dyn BearerSource {
        &self.selected
    }

    pub(crate) fn sources(&self) -> &SourceSet {
        &self.sources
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

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
pub(crate) struct Exchange<'a> {
    session: &'a Session,
    ctx: &'a RequestContext,
    route: Route,
    project: Option<&'a str>,
    prerequisites: &'a SourceSet,
    resolve_project: bool,
    pass: Pass,
}

#[allow(
    dead_code,
    reason = "Services adopt the exchange one decision at a time"
)]
impl<'a> Exchange<'a> {
    pub(crate) fn new(
        session: &'a Session,
        ctx: &'a RequestContext,
        route: Route,
        project: Option<&'a str>,
        prerequisites: &'a SourceSet,
    ) -> Result<Self, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(route.operation));
        if route.operation.is_empty()
            || route.template.is_empty()
            || route.product.is_empty()
            || (project.is_some() && !route.probe_project)
            || project.is_some_and(|id| !PathIds::Strict.allows(id))
            || !session.locked_delete_endpoints_allowed()
            || exit::with_decision(|_| ()).is_none()
        {
            return Err(refusal());
        }
        Ok(Self {
            session,
            ctx,
            route,
            project,
            prerequisites,
            resolve_project: false,
            pass: Pass::new(route.operation),
        })
    }

    pub(crate) fn resolving_project(mut self) -> Self {
        self.resolve_project = self.route.probe_project;
        self
    }

    pub(crate) fn restart(&self) -> bool {
        self.pass.restart()
    }

    pub(crate) async fn verify(&self, evidence: &mut Evidence) -> Result<Verified<'_>, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.route.operation));
        self.pass.before_send()?;
        let clock = self.session.clock();
        if let Some(end) = self.ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        let selected = Selected::select(
            self.ctx,
            clock,
            self.session.bearer_source(),
            self.route.operation,
        )
        .await?;
        let digest = bearer_digest(self.route.operation, selected.secret())?;
        let key = CacheKey {
            route: self.route,
            region: self.session.region().to_owned(),
            project: self.project.map(str::to_owned),
        };
        let _guard = self.acquire_gate().await?;
        let mut sources = self.prerequisites.clone();
        let cached = exit::with_decision(|scope| {
            scope.state.lock().ok().and_then(|state| {
                state
                    .cache
                    .iter()
                    .find(|entry| *entry.bearer == *digest && entry.key == key)
                    .map(|entry| entry.sources.clone())
            })
        })
        .ok_or_else(refusal)?;
        if let Some(cached) = cached {
            if revoked() {
                return Err(refusal());
            }
            sources.extend(&cached);
            decide_with_sources(evidence, &sources, |_| ())?;
            return Ok(Verified {
                selected,
                sources,
                pass: &self.pass,
            });
        }
        let caller = read_caller(
            self.session,
            self.ctx,
            &self.pass,
            evidence,
            &sources,
            &selected,
        )
        .await?;
        let mut identity = caller.sources()?.clone();
        sources.extend(&identity);
        if self.route.probe_project {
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
            .await?;
            if self.project.is_some_and(|expected| project.id != expected) {
                return Err(refusal());
            }
            identity.extend(project.sources()?);
            sources.extend(project.sources()?);
        }
        decide_with_sources(evidence, &sources, |_| ())?;
        exit::with_decision(|scope| {
            let mut state = scope.state.lock().map_err(|_| refusal())?;
            if state.revoked {
                return Err(refusal());
            }
            if state.cache.len() >= CACHE_LIMIT {
                state.cache.remove(0);
            }
            state.cache.push(Entry {
                bearer: digest,
                key,
                sources: identity,
            });
            Ok(())
        })
        .unwrap_or_else(|| Err(refusal()))?;
        Ok(Verified {
            selected,
            sources,
            pass: &self.pass,
        })
    }

    async fn acquire_gate(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, Box<Error>> {
        let clock = self.session.clock();
        let gate = exit::with_decision(|scope| scope.gate.clone())
            .ok_or_else(|| Box::new(operation::unsafe_guard_response(self.route.operation)))?;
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
