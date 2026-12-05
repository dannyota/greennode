use super::*;
use crate::wire::product::target_lock::{TargetLock, TargetRequest};
use std::sync::Arc;

impl Client {
    pub(super) async fn quota_initial(
        &self,
        ctx: &RequestContext,
        input: &Lifecycle<'_>,
        evidence: &mut Evidence,
        sources: &mut SourceSet,
        lock: Option<&TargetLock>,
    ) -> Result<(Snapshot, SourceSet), Error> {
        loop {
            let pass = async {
                if let Some(lock) = lock {
                    let identity = crate::wire::product::target_lock::verify_route(
                        &self.session,
                        ctx,
                        lock,
                        evidence,
                        (input.op, Method::GET, input.kind.current()),
                    )
                    .await
                    .map_err(|error| *error)?;
                    sources.extend(&identity);
                }
                self.observe_quota_sources_locked(
                    ctx,
                    input.kind,
                    input.op,
                    evidence,
                    (
                        true,
                        matches!(input.action, LifecycleAction::Delete),
                        sources,
                        lock,
                    ),
                )
                .await
                .and_then(|(observation, proof)| {
                    observation.present().map(|snapshot| (snapshot, proof))
                })
            }
            .await;
            match pass {
                Ok(value) => return Ok(value),
                Err(_) if lock.is_some_and(TargetLock::restart_after_unauthorized) => {
                    *sources = SourceSet::default()
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn quota_delete_lock(
        &self,
        input: &Lifecycle<'_>,
    ) -> Result<Arc<TargetLock>, Error> {
        let invalid = || crate::wire::product::operation::unsafe_guard_response(input.op);
        let base = self
            .session
            .endpoints()
            .monitor
            .as_ref()
            .ok_or_else(invalid)?;
        let dashboard = self
            .session
            .endpoints()
            .dashboard
            .as_ref()
            .ok_or_else(invalid)?;
        let target = url::Url::parse(
            &base
                .route("billing-api/v1", &[input.kind.name(), "quota"])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let caller = url::Url::parse(
            &dashboard
                .route("accounts-api/v1/auth/userinfo", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let request = |id, method, route, url| {
            TargetRequest::new(id, method, route, url, bytes::Bytes::new()).without_project()
        };
        let mut confirmations = vec![request(
            input.op,
            Method::GET,
            input.kind.current(),
            target.clone(),
        )];
        if input.kind == Kind::Synthetic {
            let detail = url::Url::parse(
                &base
                    .route(
                        "billing-api/v2/synthetic",
                        &[input.expected, "quota-detail"],
                    )
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            confirmations.push(request(
                input.op,
                Method::GET,
                "billing-api/v2/synthetic/{}/quota-detail",
                detail,
            ));
        }
        let lock = TargetLock::new(
            request(input.op, Method::GET, input.kind.current(), target.clone()),
            vec![request(
                "iam.GetCallerIdentity",
                Method::GET,
                "accounts-api/v1/auth/userinfo",
                caller,
            )],
            request(input.op, Method::DELETE, input.kind.current(), target),
            confirmations,
            (self.session.region(), "monitor", None, false),
        )
        .map_err(|error| *error)?;
        Ok(Arc::new(lock))
    }
}
