use super::Client;
use crate::wire::product::{
    evidence::Evidence,
    operation,
    target_lock::{TargetLock, TargetRequest, UNRESOLVED_PROJECT},
};
use crate::{Error, ErrorClass, RequestContext};
use http::Method;

pub(super) struct DeleteLock {
    pub(super) lock: TargetLock,
    pub(super) project: String,
}

impl Client {
    pub(super) async fn delete_lock(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
        operation_id: &'static str,
        parent: &str,
        child: Option<(&str, &str)>,
    ) -> Result<DeleteLock, Box<Error>> {
        let session = &self.session;
        let base = session
            .endpoints()
            .vlb
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let project_base = session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let dashboard = session
            .endpoints()
            .dashboard
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let invalid = || Box::new(operation::unsafe_guard_response(operation_id));
        let target_url = match child {
            Some((kind, id)) => url::Url::parse(
                &base
                    .route(
                        "v2",
                        &[UNRESOLVED_PROJECT, "loadBalancers", parent, kind, id],
                    )
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?,
            None => url::Url::parse(
                &base
                    .route("v2", &[UNRESOLVED_PROJECT, "loadBalancers", parent])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?,
        };
        let parent_url = url::Url::parse(
            &base
                .route("v2", &[UNRESOLVED_PROJECT, "loadBalancers", parent])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let caller_url = url::Url::parse(
            &dashboard
                .route("accounts-api/v1/auth/userinfo", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let project_url = url::Url::parse(
            &project_base
                .route("v1/projects", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let (read_id, route, list_id, list_route, list_url) = match child {
            Some(("listeners", _)) => (
                "loadbalancer.GetListener",
                "v2/{}/loadBalancers/{}/listeners/{}",
                Some("loadbalancer.ListListeners"),
                Some("v2/{}/loadBalancers/{}/listeners"),
                Some(
                    url::Url::parse(
                        &base
                            .route(
                                "v2",
                                &[UNRESOLVED_PROJECT, "loadBalancers", parent, "listeners"],
                            )
                            .map_err(|_| invalid())?,
                    )
                    .map_err(|_| invalid())?,
                ),
            ),
            Some(("pools", _)) => (
                "loadbalancer.GetPool",
                "v2/{}/loadBalancers/{}/pools/{}",
                Some("loadbalancer.ListPools"),
                Some("v2/{}/loadBalancers/{}/pools"),
                Some(
                    url::Url::parse(
                        &base
                            .route(
                                "v2",
                                &[UNRESOLVED_PROJECT, "loadBalancers", parent, "pools"],
                            )
                            .map_err(|_| invalid())?,
                    )
                    .map_err(|_| invalid())?,
                ),
            ),
            None => (
                "loadbalancer.GetLoadBalancer",
                "v2/{}/loadBalancers/{}",
                None,
                None,
                None,
            ),
            _ => return Err(invalid()),
        };
        let spec = |id, method, route, url| {
            TargetRequest::new(id, method, route, url, bytes::Bytes::new())
        };
        let mut confirmations = vec![spec(read_id, Method::GET, route, target_url.clone())];
        if child.is_some() {
            confirmations.push(spec(
                "loadbalancer.GetLoadBalancer",
                Method::GET,
                "v2/{}/loadBalancers/{}",
                parent_url.clone(),
            ));
            if let (Some(id), Some(route), Some(url)) = (list_id, list_route, list_url) {
                confirmations.push(spec(id, Method::GET, route, url));
            }
        }
        let mut lock = TargetLock::new_unresolved_project(
            spec(read_id, Method::GET, route, target_url.clone()),
            vec![
                spec(
                    "iam.GetCallerIdentity",
                    Method::GET,
                    "accounts-api/v1/auth/userinfo",
                    caller_url,
                ),
                spec(
                    "project.ListProjects",
                    Method::GET,
                    "v1/projects",
                    project_url,
                ),
            ],
            spec(operation_id, Method::DELETE, route, target_url),
            confirmations,
            session.region(),
        )?;
        if child.is_some() {
            lock.declare_guard(spec(
                "loadbalancer.GetLoadBalancer",
                Method::GET,
                "v2/{}/loadBalancers/{}",
                parent_url.clone(),
            ))?;
            if matches!(child, Some(("pools", _))) {
                let listeners = url::Url::parse(
                    &base
                        .route(
                            "v2",
                            &[UNRESOLVED_PROJECT, "loadBalancers", parent, "listeners"],
                        )
                        .map_err(|_| invalid())?,
                )
                .map_err(|_| invalid())?;
                lock.declare_guard(spec(
                    "loadbalancer.ListListeners",
                    Method::GET,
                    "v2/{}/loadBalancers/{}/listeners",
                    listeners,
                ))?;
            }
        }
        let project = loop {
            match lock.bootstrap_project(session, ctx, evidence).await {
                Ok(project) => break project,
                Err(_) if lock.restart_after_unauthorized() => continue,
                Err(error) => return Err(error),
            }
        };
        Ok(DeleteLock { lock, project })
    }
}
