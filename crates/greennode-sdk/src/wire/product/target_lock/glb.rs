use super::*;

impl TargetLock {
    pub(crate) fn declare_glb_pool_waits(&mut self, pool_id: &str) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        if self.write.operation != "globalloadbalancer.DeleteListener"
            || self
                .confirmations
                .iter()
                .any(|request| request.route == "v1/global-load-balancers/{}/global-pools/{}")
            || pool_id.is_empty()
            || !pool_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(refusal());
        }
        let state = self.state.lock().map_err(|_| refusal())?;
        if state.active || state.revoked || state.restart_pending {
            return Err(refusal());
        }
        drop(state);
        let (parent, id) = self
            .preflight
            .url
            .path()
            .rsplit_once("/global-listeners/")
            .ok_or_else(refusal)?;
        if id.is_empty() || id.contains('/') || self.preflight.url.query().is_some() {
            return Err(refusal());
        }
        for (suffix, route) in [
            ("", "v1/global-load-balancers/{}/global-pools/{}"),
            (
                "/pool-members",
                "v1/global-load-balancers/{}/global-pools/{}/pool-members",
            ),
        ] {
            let mut url = self.preflight.url.clone();
            url.set_path(&format!("{parent}/global-pools/{pool_id}{suffix}"));
            if self
                .confirmations
                .iter()
                .any(|existing| existing.url == url)
            {
                return Err(refusal());
            }
            self.confirmations.push(TargetRequest::new(
                self.write.operation,
                Method::GET,
                route,
                url,
                bytes::Bytes::new(),
            ));
        }
        Ok(())
    }

    pub(crate) fn is_active(&self) -> Result<bool, Box<Error>> {
        let state = self
            .state
            .lock()
            .map_err(|_| Box::new(operation::unsafe_guard_response(self.write.operation)))?;
        if state.revoked || state.restart_pending {
            return Err(Box::new(operation::unsafe_guard_response(
                self.write.operation,
            )));
        }
        Ok(state.active)
    }

    pub(crate) fn admits_request(
        &self,
        operation: &str,
        method: &Method,
        route: &str,
        url: &Url,
    ) -> bool {
        std::iter::once(&self.preflight)
            .chain(std::iter::once(&self.write))
            .chain(self.guards.iter())
            .chain(self.confirmations.iter())
            .any(|request| request.matches(operation, method, route, url, &[]))
    }

    pub(crate) fn restart_ordinary_unauthorized(&self) -> bool {
        matches!(self.unauthorized_action(true), UnauthorizedAction::Restart)
    }

    pub(crate) fn check_ordinary_bearer(&self, bearer: &Secret) -> Result<(), Box<Error>> {
        let refusal = || Box::new(operation::unsafe_guard_response(self.write.operation));
        let mut state = self.state.lock().map_err(|_| refusal())?;
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_ref()).map_err(|_| refusal())?;
        mac.update(bearer.expose_secret().as_bytes());
        if state.revoked
            || state.restart_pending
            || state
                .digest
                .as_ref()
                .is_none_or(|expected| mac.verify_slice(expected.as_ref()).is_err())
        {
            state.revoked = true;
            return Err(refusal());
        }
        Ok(())
    }
}
