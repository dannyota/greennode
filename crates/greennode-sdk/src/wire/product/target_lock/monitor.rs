use super::*;

impl TargetLock {
    pub(crate) fn authorize_monitor_detail(&self) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        if self.write.operation != "monitor.DeleteSyntheticQuota" {
            return Err(refusal());
        }
        let detail = self
            .confirmations
            .iter()
            .find(|request| {
                request.operation == self.write.operation
                    && request.method == Method::GET
                    && request.route == "billing-api/v2/synthetic/{}/quota-detail"
            })
            .ok_or_else(refusal)?;
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if !state.active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        if !state.verified_routes.iter().any(|(id, method, route)| {
            *id == detail.operation && *method == detail.method && *route == detail.route
        }) {
            state
                .verified_routes
                .push((detail.operation, detail.method.clone(), detail.route));
        }
        Ok(())
    }

    pub(crate) fn resume_monitor(&self, evidence: &Evidence) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        if !matches!(
            self.write.operation,
            "monitor.DeleteNotificationQuota" | "monitor.DeleteSyntheticQuota"
        ) {
            return Err(refusal());
        }
        let mut state = self.state.lock().map_err(|_| refusal())?;
        if !state.active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        let cached = state.sources.clone().into_cached()?;
        let sources = cached.sources(evidence)?;
        decide_with_sources(evidence, &sources, |_| ())?;
        state.sources = sources;
        Ok(())
    }
}
