use super::*;

impl TargetLock {
    pub(crate) fn rebind(
        &self,
        evidence: &Evidence,
        fresh: &SourceSet,
    ) -> Result<Self, Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if !matches!(
            self.write.operation,
            "loadbalancer.DeleteListener" | "loadbalancer.DeletePool"
        ) || !state.active
            || state.revoked
            || state.restart_pending
            || state.digest.is_none()
            || state.caller_digest.is_none()
        {
            state.revoked = true;
            return Err(refusal());
        }
        let matches = |target: &TargetRequest, receipt: &super::super::exit::RetainedReceipt| {
            receipt.request().is_some_and(|request| {
                request.matches_target(
                    target.operation,
                    target.method.as_str(),
                    target.route,
                    &target.url,
                )
            })
        };
        let targets: Vec<_> = std::iter::once(&self.preflight)
            .chain(self.guards.iter())
            .collect();
        if targets.iter().any(|target| {
            !fresh
                .receipts()
                .any(|receipt| matches(target, receipt) && !state.sources.contains(receipt))
        }) || fresh.receipts().any(|receipt| {
            targets.iter().any(|target| matches(target, receipt)) && state.sources.contains(receipt)
        }) {
            state.revoked = true;
            return Err(refusal());
        }
        let mut sources = fresh.clone();
        for receipt in state.sources.receipts() {
            if self.probes.iter().any(|probe| matches(probe, receipt)) {
                sources.extend(&SourceSet::one(receipt.clone()));
            }
        }
        if self.probes.iter().any(|probe| !probe.in_sources(&sources)) {
            state.revoked = true;
            return Err(refusal());
        }
        if let Err(error) = decide_with_sources(evidence, &sources, |_| ()) {
            state.revoked = true;
            return Err(error);
        }
        Ok(Self {
            key: self.key.clone(),
            preflight: self.preflight.clone(),
            probes: self.probes.clone(),
            guards: self.guards.clone(),
            write: self.write.clone(),
            confirmations: self.confirmations.clone(),
            _region: self._region.clone(),
            _product: self._product,
            project: self.project.clone(),
            verified_project: self.verified_project.clone(),
            require_project_probe: self.require_project_probe,
            identity_gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(State {
                digest: state.digest.clone(),
                caller_digest: state.caller_digest.clone(),
                shared: state.shared.clone(),
                revoked: false,
                active: true,
                recovery_used: true,
                restart_pending: false,
                origin_project: state.origin_project.clone(),
                sources,
                verified_routes: state.verified_routes.clone(),
            }),
        })
    }
}
