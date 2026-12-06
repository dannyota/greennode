use super::{Error, Evidence, TargetLock, TargetRequest, decide_with_sources, operation};
use crate::{RequestContext, config::Session};

pub(crate) const UNRESOLVED_PROJECT: &str = "__greennode_project__";

impl TargetLock {
    pub(crate) fn with_verified_project(mut self, project: &str) -> Result<Self, Box<Error>> {
        if !self.require_project_probe
            || self.verified_project.is_some()
            || self
                .project
                .as_ref()
                .is_none_or(|(id, region)| id != project || region != &self._region)
            || !crate::wire::product::options::PathIds::Strict.allows(project)
        {
            return Err(Box::new(operation::unsafe_guard_response(
                self.write.operation,
            )));
        }
        let operation = self.write.operation;
        let state = self
            .state
            .get_mut()
            .map_err(|_| Box::new(operation::unsafe_guard_response(operation)))?;
        if state.digest.is_some()
            || state.caller_digest.is_some()
            || state.recovery_used
            || state.active
            || state.revoked
            || state.restart_pending
        {
            return Err(Box::new(operation::unsafe_guard_response(operation)));
        }
        self.verified_project = Some(std::sync::Arc::new(crate::discovery::Discovery::new(
            Some(project.to_owned()),
            &self._region,
        )));
        Ok(self)
    }

    pub(crate) fn project_discovery(&self) -> Option<&crate::discovery::Discovery> {
        self.verified_project.as_deref()
    }

    pub(crate) fn new_unresolved_project(
        preflight: TargetRequest,
        probes: Vec<TargetRequest>,
        write: TargetRequest,
        confirmations: Vec<TargetRequest>,
        region: &str,
    ) -> Result<Self, Box<Error>> {
        if !matches!(
            write.operation,
            "loadbalancer.DeleteLoadBalancer"
                | "loadbalancer.DeleteListener"
                | "loadbalancer.DeletePool"
        ) {
            return Err(Box::new(operation::unsafe_guard_response(write.operation)));
        }
        let lock = Self::new(
            preflight,
            probes,
            write,
            confirmations,
            (
                region,
                "vlb",
                Some((UNRESOLVED_PROJECT.to_owned(), region.to_owned())),
                true,
            ),
        )?;
        if !lock
            .preflight
            .url
            .path()
            .split('/')
            .any(|part| part == UNRESOLVED_PROJECT)
        {
            return Err(Box::new(operation::unsafe_guard_response(
                lock.write.operation,
            )));
        }
        Ok(lock)
    }

    pub(crate) async fn bootstrap_project(
        &mut self,
        session: &Session,
        ctx: &RequestContext,
        evidence: &mut Evidence,
    ) -> Result<String, Box<Error>> {
        let operation_id = self.write.operation;
        let refusal = || Box::new(operation::unsafe_guard_response(operation_id));
        let mut sources = self.probe_sources()?;
        let caller = super::identity::read_caller(session, ctx, self, evidence, &sources).await?;
        sources.extend(caller.sources()?);
        let project = session
            .require_project_for_bootstrap(ctx, evidence, self, &sources)
            .await?;
        let id = project.id.clone();
        if project.region != self._region
            || !crate::wire::product::options::PathIds::Strict.allows(&id)
            || self.project.as_ref().is_none_or(|(old, region)| {
                region != &self._region || (old != UNRESOLVED_PROJECT && old != &id)
            })
        {
            self.revoke();
            return Err(refusal());
        }
        sources.extend(project.sources()?);
        decide_with_sources(evidence, &sources, |_| ())?;
        if self
            .project
            .as_ref()
            .is_some_and(|(old, _)| old == UNRESOLVED_PROJECT)
        {
            let mut urls = std::iter::once(&self.preflight)
                .chain(std::iter::once(&self.write))
                .chain(self.confirmations.iter())
                .chain(self.guards.iter())
                .map(|request| bind_url(request, &id))
                .collect::<Result<Vec<_>, _>>()?;
            let expected = 2 + self.confirmations.len() + self.guards.len();
            if urls.len() != expected {
                self.revoke();
                return Err(refusal());
            }
            let mut urls = urls.drain(..);
            self.preflight.url = urls.next().ok_or_else(refusal)?;
            self.write.url = urls.next().ok_or_else(refusal)?;
            for request in self.confirmations.iter_mut().chain(self.guards.iter_mut()) {
                request.url = urls.next().ok_or_else(refusal)?;
            }
            self.project = Some((id.clone(), self._region.clone()));
        }
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if state.revoked
            || state.active
            || state.restart_pending
            || state.digest.is_none()
            || state.caller_digest.is_none()
        {
            state.revoked = true;
            return Err(refusal());
        }
        state.sources.extend(&sources);
        Ok(id)
    }
}

fn bind_url(request: &TargetRequest, project: &str) -> Result<url::Url, Box<Error>> {
    let refusal = || Box::new(operation::unsafe_guard_response(request.operation));
    let marker = format!("/{UNRESOLVED_PROJECT}/");
    let raw = request.url.as_str();
    if raw.matches(&marker).count() != 1 {
        return Err(refusal());
    }
    let replaced = raw.replacen(&marker, &format!("/{project}/"), 1);
    url::Url::parse(&replaced).map_err(|_| refusal())
}
