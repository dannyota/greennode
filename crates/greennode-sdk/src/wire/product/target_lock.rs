use super::guard::{Guarded, SourceSet, decide_with_sources};
use super::{evidence::Evidence, operation};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, Secret};
use hmac::{Hmac, KeyInit, Mac};
use http::Method;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallerIdentity {
    user_id: String,
    account_id: i64,
    user_type: String,
}

crate::error::debug_record!(CallerIdentity unit);

impl super::output::PublicOutput for CallerIdentity {
    fn public_reflects(&self, scan: &super::output::FieldScan<'_>, identifier: bool) -> bool {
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
        response: &super::sender::Response,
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

pub(crate) async fn read_caller(
    session: &crate::config::Session,
    ctx: &crate::RequestContext,
    lock: &TargetLock,
    evidence: &mut Evidence,
) -> Result<Guarded<CallerIdentity>, Box<Error>> {
    use super::{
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
    let sources = SourceSet::default();
    let options = Options {
        target_lock: Some(lock),
        ..Options::with_sources(&sources)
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
        session.bearer_source(),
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

pub(crate) struct TargetRequest {
    operation: &'static str,
    method: Method,
    route: &'static str,
    url: Url,
    body: bytes::Bytes,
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
        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UnauthorizedAction {
    Active,
    Restart,
    Exhausted,
}

struct State {
    digest: Option<Zeroizing<[u8; 32]>>,
    caller_digest: Option<Zeroizing<[u8; 32]>>,
    revoked: bool,
    active: bool,
    recovery_used: bool,
    restart_pending: bool,
    origin_project: Option<Option<String>>,
    sources: SourceSet,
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
    require_project_probe: bool,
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
        let project_scoped = matches!(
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
            || project_scoped != require_project_probe
            || preflight.method != Method::GET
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
            require_project_probe,
            state: Mutex::new(State {
                digest: None,
                caller_digest: None,
                revoked: false,
                active: false,
                recovery_used: false,
                restart_pending: false,
                origin_project: None,
                sources: SourceSet::default(),
            }),
        })
    }

    pub(crate) fn declare_guard(&mut self, guard: TargetRequest) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let state = self.state.lock().map_err(|_| refusal())?;
        if state.digest.is_some() || state.active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        drop(state);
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
        caller: &Guarded<CallerIdentity>,
        (project, origin_project): (Option<&crate::discovery::ProjectMetadata>, Option<&str>),
    ) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let identity = caller.recheck(evidence).map_err(|error| {
            self.revoke();
            error
        })?;
        if identity.user_id.trim().is_empty()
            || identity.account_id <= 0
            || !matches!(
                identity.user_type.as_str(),
                "iam-user" | "root-user" | "user-sa"
            )
            || self.require_project_probe != project.is_some()
            || self
                .project
                .as_ref()
                .is_some_and(|(id, _)| Some(id.as_str()) != origin_project)
        {
            self.revoke();
            return Err(refusal());
        }
        let mut identity_sources = caller.sources()?.clone();
        if let Some(project) = project {
            if self
                .project
                .as_ref()
                .is_none_or(|(id, region)| &project.id != id || &project.region != region)
            {
                self.revoke();
                return Err(refusal());
            }
            identity_sources.extend(project.sources()?);
        }
        if !self.preflight.in_sources(preflight)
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
        decide_with_sources(evidence, &sources, |_| ())?;
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked || state.active || state.digest.is_none() || state.caller_digest.is_none()
        {
            state.revoked = true;
            return Err(refusal());
        }
        state.sources = sources;
        state.origin_project = Some(origin_project.map(str::to_owned));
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
        state.sources = SourceSet::default();
        true
    }

    fn record_caller(&self, caller: &CallerIdentity) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref()).map_err(|_| refusal())?;
        mac.update(b"greennode caller\0");
        let user_len = u64::try_from(caller.user_id.len()).map_err(|_| refusal())?;
        let type_len = u64::try_from(caller.user_type.len()).map_err(|_| refusal())?;
        mac.update(&user_len.to_be_bytes());
        mac.update(caller.user_id.as_bytes());
        mac.update(&caller.account_id.to_be_bytes());
        mac.update(&type_len.to_be_bytes());
        mac.update(caller.user_type.as_bytes());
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
        if state.active {
            let actual = discovery.and_then(|discovery| discovery.project_snapshot().ok());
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
        if state.active {
            let actual = discovery.and_then(|discovery| discovery.project_snapshot().ok());
            if actual.as_ref().map(|value| value.as_deref())
                != state.origin_project.as_ref().map(|value| value.as_deref())
            {
                state.revoked = true;
                return Err(refusal());
            }
        }
        let permitted = if state.active {
            (self.write.matches(operation, method, route, url, body)
                || self
                    .confirmations
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body)))
                && sources.is_some_and(|sources| {
                    state
                        .sources
                        .receipts()
                        .all(|receipt| sources.contains(receipt))
                        && sources.receipts().all(|receipt| {
                            state.sources.contains(receipt)
                                || receipt.request().is_some_and(|request| {
                                    std::iter::once(&self.write)
                                        .chain(self.confirmations.iter())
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
                })
        } else {
            self.preflight.matches(operation, method, route, url, body)
                || self
                    .probes
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body))
                || self
                    .guards
                    .iter()
                    .any(|request| request.matches(operation, method, route, url, body))
        };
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
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests;
