mod glb;
mod identity;
mod monitor;
mod project;
mod rebind;
use super::decision::CallerIdentity;
pub(super) use super::decision::UnauthorizedAction;
pub(crate) use identity::{verify_route, verify_route_after, verify_route_after_screened};
pub(crate) use project::UNRESOLVED_PROJECT;

use super::guard::{Guarded, SourceSet, decide_with_sources};
use super::{evidence::Evidence, operation};
use crate::{Error, Secret};
use hmac::{Hmac, KeyInit, Mac};
use http::Method;
use sha2::Sha256;
use std::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

fn same_deletion_target(preflight: &TargetRequest, write: &TargetRequest) -> bool {
    if write.method == Method::DELETE {
        return preflight.route == write.route && preflight.url == write.url;
    }
    if write.operation != "database.DeleteDatabaseInstance"
        || write.method != Method::POST
        || preflight.route != "vdb-relational/v1/database-instances/id/{}"
        || write.route != "vdb-relational/v1/database-instances/{}/delete"
        || preflight.url.query().is_some()
    {
        return false;
    }
    let Some((prefix, id)) = preflight.url.path().rsplit_once("/id/") else {
        return false;
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return false;
    }
    let mut expected = preflight.url.clone();
    expected.set_path(&format!("{prefix}/{id}/delete"));
    expected == write.url
}

#[derive(Clone)]
pub(crate) struct TargetRequest {
    operation: &'static str,
    method: Method,
    route: &'static str,
    url: Url,
    body: bytes::Bytes,
    project_scoped: bool,
}

impl TargetRequest {
    pub(crate) fn new(
        operation: &'static str,
        method: Method,
        route: &'static str,
        url: Url,
        body: bytes::Bytes,
    ) -> Self {
        Self {
            operation,
            method,
            route,
            url,
            body,
            project_scoped: true,
        }
    }

    pub(crate) fn without_project(mut self) -> Self {
        self.project_scoped = false;
        self
    }

    fn matches(
        &self,
        operation: &str,
        method: &Method,
        route: &str,
        url: &Url,
        body: &[u8],
    ) -> bool {
        self.operation == operation
            && self.method == *method
            && self.route == route
            && self.url == *url
            && self.body.as_ref() == body
    }

    fn in_sources(&self, sources: &SourceSet) -> bool {
        sources.receipts().any(|receipt| {
            receipt.request().is_some_and(|request| {
                request.matches_target(self.operation, self.method.as_str(), self.route, &self.url)
            })
        })
    }
}

struct State {
    digest: Option<Zeroizing<[u8; 32]>>,
    caller_digest: Option<Zeroizing<[u8; 32]>>,
    shared: Option<Zeroizing<[u8; 32]>>,
    revoked: bool,
    active: bool,
    recovery_used: bool,
    restart_pending: bool,
    origin_project: Option<Option<String>>,
    sources: SourceSet,
    verified_routes: Vec<(&'static str, Method, &'static str)>,
}

pub(crate) struct Handoff<'a> {
    lock: &'a TargetLock,
    request: (&'a str, &'a Method, &'a str, &'a Url, &'a [u8]),
    bearer: &'a Secret,
    sources: Option<&'a SourceSet>,
    discovery: Option<&'a crate::discovery::Discovery>,
}

pub(crate) struct HandoffGuard<'a> {
    _state: std::sync::MutexGuard<'a, State>,
}

impl<'a> Handoff<'a> {
    pub(crate) fn new(
        lock: &'a TargetLock,
        request: (&'a str, &'a Method, &'a str, &'a Url, &'a [u8]),
        bearer: &'a Secret,
        sources: Option<&'a SourceSet>,
        discovery: Option<&'a crate::discovery::Discovery>,
    ) -> Self {
        Self {
            lock,
            request,
            bearer,
            sources,
            discovery,
        }
    }

    pub(crate) fn acquire(&self) -> Result<HandoffGuard<'_>, Box<Error>> {
        self.lock
            .checked(
                self.request,
                self.bearer,
                self.sources,
                self.discovery,
                true,
            )
            .map(|state| HandoffGuard { _state: state })
    }
}

pub(crate) struct TargetLock {
    key: Zeroizing<[u8; 32]>,
    preflight: TargetRequest,
    probes: Vec<TargetRequest>,
    guards: Vec<TargetRequest>,
    write: TargetRequest,
    confirmations: Vec<TargetRequest>,
    _region: String,
    _product: &'static str,
    project: Option<(String, String)>,
    verified_project: Option<std::sync::Arc<crate::discovery::Discovery>>,
    require_project_probe: bool,
    identity_gate: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

impl std::fmt::Debug for TargetLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TargetLock")
    }
}

impl TargetLock {
    pub(crate) fn new(
        preflight: TargetRequest,
        probes: Vec<TargetRequest>,
        write: TargetRequest,
        confirmations: Vec<TargetRequest>,
        (region, product, project, require_project_probe): (
            &str,
            &'static str,
            Option<(String, String)>,
            bool,
        ),
    ) -> Result<Self, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(write.operation));
        let requires_project_probe = matches!(
            write.operation,
            "compute.DeleteServer"
                | "volume.DeleteVolume"
                | "network.DeleteVPC"
                | "network.DeleteRouteTable"
                | "loadbalancer.DeleteLoadBalancer"
                | "loadbalancer.DeleteListener"
                | "loadbalancer.DeletePool"
        );
        if region.is_empty()
            || product.is_empty()
            || requires_project_probe != require_project_probe
            || (!write.project_scoped && (project.is_some() || require_project_probe))
            || preflight.project_scoped != write.project_scoped
            || confirmations
                .iter()
                .any(|read| read.project_scoped != write.project_scoped)
            || preflight.method != Method::GET
            || !same_deletion_target(&preflight, &write)
            || (write.method != Method::DELETE
                && !(write.operation == "database.DeleteDatabaseInstance"
                    && write.method == Method::POST))
            || probes.iter().any(|probe| probe.method != Method::GET)
            || confirmations.iter().any(|read| read.method != Method::GET)
            || probes
                .iter()
                .filter(|probe| {
                    probe.operation == "iam.GetCallerIdentity"
                        && probe.route == "accounts-api/v1/auth/userinfo"
                })
                .count()
                != 1
            || probes
                .iter()
                .filter(|probe| {
                    probe.operation == "project.ListProjects" && probe.route == "v1/projects"
                })
                .count()
                != usize::from(require_project_probe)
            || (require_project_probe && project.is_none())
        {
            return Err(refusal());
        }
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut()).map_err(|_| refusal())?;
        Ok(Self {
            key,
            preflight,
            probes,
            guards: Vec::new(),
            write,
            confirmations,
            _region: region.to_owned(),
            _product: product,
            project,
            verified_project: None,
            require_project_probe,
            identity_gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(State {
                digest: None,
                caller_digest: None,
                shared: None,
                revoked: false,
                active: false,
                recovery_used: false,
                restart_pending: false,
                origin_project: None,
                sources: SourceSet::default(),
                verified_routes: Vec::new(),
            }),
        })
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn mark_verified_for_test(
        &self,
        operation: &'static str,
        method: Method,
        route: &'static str,
    ) {
        self.state
            .lock()
            .unwrap()
            .verified_routes
            .push((operation, method, route));
    }

    pub(crate) fn declare_guard(&mut self, guard: TargetRequest) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let state = self.state.lock().map_err(|_| refusal())?;
        if state.digest.is_some() || state.active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        drop(state);
        if guard.project_scoped != self.write.project_scoped {
            return Err(refusal());
        }
        if matches!(
            self.write.operation,
            "globalloadbalancer.DeleteListener" | "globalloadbalancer.DeletePool"
        ) {
            let child = if self.write.operation == "globalloadbalancer.DeleteListener" {
                "/global-listeners/"
            } else {
                "/global-pools/"
            };
            let (parent_path, id) = self
                .preflight
                .url
                .path()
                .rsplit_once(child)
                .ok_or_else(refusal)?;
            if id.is_empty() || id.contains('/') || self.preflight.url.query().is_some() {
                return Err(refusal());
            }
            let mut expected = self.preflight.url.clone();
            let suffix = match guard.route {
                "v1/global-load-balancers/{}" => String::new(),
                "v1/global-load-balancers/{}/global-pools" => "/global-pools".to_owned(),
                "v1/global-load-balancers/{}/global-listeners" => "/global-listeners".to_owned(),
                "v1/global-load-balancers/{}/global-pools/{}/pool-members"
                    if self.write.operation == "globalloadbalancer.DeletePool" =>
                {
                    format!("{child}{id}/pool-members")
                }
                _ => return Err(refusal()),
            };
            expected.set_path(&format!("{parent_path}{suffix}"));
            if guard.operation != self.write.operation
                || guard.method != Method::GET
                || !guard.body.is_empty()
                || guard.url != expected
                || self.guards.iter().any(|existing| {
                    existing.operation == guard.operation && existing.url == guard.url
                })
            {
                return Err(refusal());
            }
            self.guards.push(guard);
            return Ok(());
        }
        let child = match self.write.operation {
            "loadbalancer.DeleteListener" => "/listeners/",
            "loadbalancer.DeletePool" => "/pools/",
            _ => return Err(refusal()),
        };
        let (parent_path, child_id) = self
            .preflight
            .url
            .path()
            .rsplit_once(child)
            .ok_or_else(refusal)?;
        if child_id.is_empty() || child_id.contains('/') || self.preflight.url.query().is_some() {
            return Err(refusal());
        }
        let mut parent = self.preflight.url.clone();
        parent.set_path(parent_path);
        let allowed_parent = guard.operation == "loadbalancer.GetLoadBalancer"
            && guard.route == "v2/{}/loadBalancers/{}"
            && guard.url == parent;
        let mut listeners = parent.clone();
        listeners.set_path(&format!("{parent_path}/listeners"));
        let allowed_list = self.write.operation == "loadbalancer.DeletePool"
            && guard.operation == "loadbalancer.ListListeners"
            && guard.route == "v2/{}/loadBalancers/{}/listeners"
            && guard.url == listeners;
        if guard.method != Method::GET
            || !guard.body.is_empty()
            || !(allowed_parent || allowed_list)
            || self
                .guards
                .iter()
                .any(|existing| existing.operation == guard.operation && existing.url == guard.url)
        {
            return Err(refusal());
        }
        self.guards.push(guard);
        Ok(())
    }

    pub(crate) fn activate(
        &self,
        evidence: &Evidence,
        preflight: &SourceSet,
        origin_project: Option<&str>,
    ) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let identity_sources = {
            let state = self.state.lock().map_err(|_| refusal())?;
            if state.revoked
                || state.active
                || state.digest.is_none()
                || state.caller_digest.is_none()
                || !state.verified_routes.iter().any(|(id, method, route)| {
                    *id == self.preflight.operation
                        && method == self.preflight.method
                        && *route == self.preflight.route
                })
                || self.guards.iter().any(|guard| {
                    !state.verified_routes.iter().any(|(id, method, route)| {
                        *id == guard.operation && method == guard.method && *route == guard.route
                    })
                })
            {
                return Err(refusal());
            }
            state.sources.clone()
        };
        let child_delete = matches!(
            self.write.operation,
            "loadbalancer.DeleteListener" | "loadbalancer.DeletePool"
        );
        let has_parent = self
            .guards
            .iter()
            .any(|guard| guard.operation == "loadbalancer.GetLoadBalancer");
        let has_listeners = self
            .guards
            .iter()
            .any(|guard| guard.operation == "loadbalancer.ListListeners");
        if (child_delete && !has_parent)
            || (self.write.operation == "loadbalancer.DeletePool" && !has_listeners)
            || (self.write.project_scoped
                && self
                    .project
                    .as_ref()
                    .is_some_and(|(id, _)| Some(id.as_str()) != origin_project))
            || !self.preflight.in_sources(preflight)
            || self.guards.iter().any(|guard| !guard.in_sources(preflight))
            || self
                .probes
                .iter()
                .any(|probe| !probe.in_sources(&identity_sources))
        {
            self.revoke();
            return Err(refusal());
        }
        let mut sources = preflight.clone();
        sources.extend(&identity_sources);
        decide_with_sources(evidence, &sources, |_| ()).inspect_err(|_| self.revoke())?;
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.active || state.restart_pending {
            state.revoked = true;
            return Err(refusal());
        }
        state.sources.extend(&sources);
        state.origin_project = self
            .write
            .project_scoped
            .then(|| origin_project.map(str::to_owned));
        state.active = true;
        Ok(())
    }

    pub(super) fn unauthorized_action(&self, can_retry: bool) -> UnauthorizedAction {
        let Ok(mut state) = self.state.lock() else {
            return UnauthorizedAction::Exhausted;
        };
        if state.active {
            UnauthorizedAction::Active
        } else if !state.revoked && !state.recovery_used && can_retry {
            state.recovery_used = true;
            state.restart_pending = true;
            UnauthorizedAction::Restart
        } else {
            UnauthorizedAction::Exhausted
        }
    }

    fn probe_sources(&self) -> Result<SourceSet, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending {
            return Err(refusal());
        }
        Ok(state.sources.clone())
    }

    pub(crate) fn sources(&self) -> Result<SourceSet, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let state = self.state.lock().map_err(|_| refusal())?;
        if !state.active || state.revoked {
            return Err(refusal());
        }
        Ok(state.sources.clone())
    }

    pub(crate) fn restart_after_unauthorized(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !state.restart_pending || state.active || state.revoked {
            return false;
        }
        state.restart_pending = false;
        state.digest = None;
        if let Some(shared) = state.shared.take() {
            super::decision::cache::evict(self.write.operation, &shared);
        }
        state.sources = SourceSet::default();
        state.verified_routes.clear();
        true
    }

    fn record_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mac = caller.mac(self.key.as_ref()).ok_or_else(refusal)?;
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked {
            return Err(refusal());
        }
        if let Some(expected) = &state.caller_digest {
            if mac.verify_slice(expected.as_ref()).is_err() {
                state.revoked = true;
                return Err(refusal());
            }
        } else {
            let mut digest = Zeroizing::new([0; 32]);
            digest.copy_from_slice(&mac.finalize().into_bytes());
            state.caller_digest = Some(digest);
        }
        Ok(())
    }

    fn revoke(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.revoked = true;
        }
    }

    pub(crate) fn before_credential(
        &self,
        discovery: Option<&crate::discovery::Discovery>,
    ) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending {
            return Err(refusal());
        }
        if state.active && self.write.project_scoped {
            let actual = self
                .project_discovery()
                .or(discovery)
                .and_then(|discovery| discovery.project_snapshot().ok());
            if actual.as_ref().map(|value| value.as_deref())
                != state.origin_project.as_ref().map(|value| value.as_deref())
            {
                state.revoked = true;
                return Err(refusal());
            }
        }
        Ok(())
    }

    pub(crate) fn check(
        &self,
        request: (&str, &Method, &str, &Url, &[u8]),
        bearer: &Secret,
        sources: Option<&SourceSet>,
        discovery: Option<&crate::discovery::Discovery>,
        pin: bool,
    ) -> Result<(), Box<Error>> {
        self.checked(request, bearer, sources, discovery, pin)
            .map(drop)
    }

    fn checked<'a>(
        &'a self,
        (operation, method, route, url, body): (&str, &Method, &str, &Url, &[u8]),
        bearer: &Secret,
        sources: Option<&SourceSet>,
        discovery: Option<&crate::discovery::Discovery>,
        pin: bool,
    ) -> Result<std::sync::MutexGuard<'a, State>, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.restart_pending {
            return Err(refusal());
        }
        if state.active && self.write.project_scoped {
            let actual = self
                .project_discovery()
                .or(discovery)
                .and_then(|discovery| discovery.project_snapshot().ok());
            if actual.as_ref().map(|value| value.as_deref())
                != state.origin_project.as_ref().map(|value| value.as_deref())
            {
                state.revoked = true;
                return Err(refusal());
            }
        }
        let probe = self
            .probes
            .iter()
            .any(|request| request.matches(operation, method, route, url, body));
        let verified = state
            .verified_routes
            .iter()
            .any(|(id, verb, template)| *id == operation && verb == method && *template == route);
        let decision = if state.active {
            self.write.matches(operation, method, route, url, body)
                || self
                    .confirmations
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body))
                || self
                    .guards
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body))
        } else {
            self.preflight.matches(operation, method, route, url, body)
                || self
                    .guards
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body))
        };
        let permitted = (probe || (decision && verified))
            && sources.is_some_and(|sources| {
                state
                    .sources
                    .receipts()
                    .all(|receipt| sources.contains(receipt))
                    && sources.receipts().all(|receipt| {
                        state.sources.contains(receipt)
                            || receipt.request().is_some_and(|request| {
                                std::iter::once(&self.preflight)
                                    .chain(std::iter::once(&self.write))
                                    .chain(self.confirmations.iter())
                                    .chain(self.guards.iter())
                                    .chain(self.probes.iter())
                                    .any(|allowed| {
                                        request.matches_target(
                                            allowed.operation,
                                            allowed.method.as_str(),
                                            allowed.route,
                                            &allowed.url,
                                        )
                                    })
                            })
                    })
            });
        if !permitted {
            state.revoked = true;
            return Err(refusal());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref()).map_err(|_| refusal())?;
        mac.update(bearer.expose_secret().as_bytes());
        if let Some(expected) = state.digest.as_ref() {
            if mac.verify_slice(expected.as_ref()).is_err() {
                state.revoked = true;
                return Err(refusal());
            }
        } else if pin {
            let mut digest = Zeroizing::new([0; 32]);
            digest.copy_from_slice(&mac.finalize().into_bytes());
            state.digest = Some(digest);
            state.shared = super::decision::bearer_digest(self.write.operation, bearer).ok();
        }
        Ok(state)
    }
}

#[cfg(test)]
mod rebind_tests;
#[cfg(test)]
mod tests;
