pub(in crate::wire::product) mod cache;
mod exchange;
mod identity;
mod request;
#[cfg(test)]
mod tests;

pub(crate) use cache::{CacheKey, Hit};
pub(crate) use exchange::Exchange;
pub(in crate::wire::product) use exchange::Selected;
pub(crate) use identity::{CallerIdentity, Gate, ProbeStatus, mark_probe, read_caller};
pub(in crate::wire::product) use request::admit;

use super::{exit, guard::SourceSet, operation, options, options::Options};
use crate::{Error, Secret};
use hmac::{Hmac, KeyInit, Mac};
use http::Method;
use sha2::Sha256;
use std::sync::Mutex;
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::wire::product) enum UnauthorizedAction {
    Active,
    Restart,
    Exhausted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) operation: &'static str,
    pub(crate) method: Method,
    pub(crate) template: &'static str,
    pub(crate) product: &'static str,
    pub(crate) probe_project: bool,
    pub(crate) recovery: bool,
}

#[derive(Default)]
struct State {
    key: Option<Zeroizing<[u8; 32]>>,
    caller: Option<Zeroizing<[u8; 32]>>,
    revoked: bool,
    cache: Vec<cache::Entry>,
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

pub(crate) fn probe_status(error: &Error) -> Option<u16> {
    error
        .internal_detail::<ProbeStatus>()
        .map(|probe| probe.status)
}

pub(crate) fn probe_failure_sources(error: &Error) -> Option<&SourceSet> {
    error
        .internal_detail::<ProbeStatus>()
        .and_then(|probe| probe.sources.as_ref())
}

pub(crate) fn revoked() -> bool {
    exit::with_decision(|scope| scope.state.lock().map_or(true, |state| state.revoked))
        .unwrap_or(false)
}

pub(in crate::wire::product) fn revoke() {
    exit::with_decision(|scope| match scope.state.lock() {
        Ok(mut state) => state.revoked = true,
        Err(poisoned) => poisoned.into_inner().revoked = true,
    });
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

pub(in crate::wire::product) fn bearer_digest(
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
    route: Route,
    base: String,
    probes: (String, String),
    expected: Option<String>,
    probe_failures: Option<options::FailureRule>,
    state: Mutex<PassState>,
}

#[derive(Default)]
struct PassState {
    bearer: Option<Zeroizing<[u8; 32]>>,
    recovery_used: bool,
    restart_pending: bool,
    project: Option<String>,
}

impl std::fmt::Debug for Pass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pass")
    }
}

impl Pass {
    fn new(
        route: Route,
        (base, probes): (String, (String, String)),
        expected: Option<String>,
    ) -> Self {
        Self {
            operation: route.operation,
            route,
            base,
            probes,
            expected,
            probe_failures: None,
            state: Mutex::new(PassState::default()),
        }
    }

    fn refusal(&self) -> Box<Error> {
        Box::new(operation::unsafe_guard_response(self.operation))
    }

    fn check_open(&self) -> Result<(), Box<Error>> {
        let state = self.state.lock().map_err(|_| self.refusal())?;
        if state.restart_pending || revoked() {
            return Err(self.refusal());
        }
        Ok(())
    }

    fn set_verified(
        &self,
        bearer: Zeroizing<[u8; 32]>,
        project: Option<String>,
    ) -> Result<(), Box<Error>> {
        let mut state = self.state.lock().map_err(|_| self.refusal())?;
        state.bearer = Some(bearer);
        state.project = project;
        Ok(())
    }

    pub(in crate::wire::product) fn unauthorized_action(
        &self,
        descriptor: Option<(&'static str, &'static str)>,
        (can_retry, resource_resend): (bool, bool),
    ) -> UnauthorizedAction {
        let Ok(mut state) = self.state.lock() else {
            return UnauthorizedAction::Exhausted;
        };
        let resource = descriptor == Some((self.route.operation, self.route.template));
        let eligible = !resource || resource_resend;
        if !revoked() && !state.recovery_used && can_retry && eligible {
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
        state.project = None;
        if let Some(bearer) = state.bearer.take() {
            cache::evict(self.operation, &bearer);
        }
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
            failure_rule: self.probe_failures.or(options.failure_rule),
            ..options
        }
    }

    fn accept_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>> {
        record_caller(self.operation, caller).unwrap_or_else(|| Err(self.refusal()))
    }

    fn refuse(&self) {}
}
