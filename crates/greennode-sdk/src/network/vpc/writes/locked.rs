use crate::wire::product::{
    guard::Guarded,
    target_lock::{self, CallerIdentity, TargetLock, TargetRequest},
};
use crate::{Error, ErrorClass, RequestContext};
use http::Method;

use super::wire::{Request, Write};
use crate::network::{RouteTable, Vpc};

pub(super) struct LockedDelete {
    pub(super) lock: TargetLock,
    pub(super) target_read: &'static str,
    pub(super) write: &'static str,
    origin_project: String,
    caller: Option<Guarded<CallerIdentity>>,
    project: Option<crate::discovery::ProjectMetadata>,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Write<'_> {
    pub(super) async fn begin_locked_delete(
        &mut self,
        request: Request,
        id: &str,
        collection: &'static str,
        read: &'static str,
    ) -> Result<(), Error> {
        let session = &self.client.session;
        let project = session
            .require_project_id_with_evidence(self.ctx, self.reads.evidence_mut())
            .await
            .map_err(|error| *error)?;
        let base = session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let dashboard = session
            .endpoints()
            .dashboard
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let invalid = || crate::wire::product::operation::unsafe_guard_response(request.id);
        let target_url = url::Url::parse(
            &base
                .route("v2", &[&project, collection, id])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let project_url = url::Url::parse(&base.route("v1/projects", &[]).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        let caller_url = url::Url::parse(
            &dashboard
                .route("accounts-api/v1/auth/userinfo", &[])
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let route = request.template;
        let spec = |operation, method, route, url| {
            TargetRequest::new(operation, method, route, url, bytes::Bytes::new())
        };
        let lock = TargetLock::new(
            spec(read, Method::GET, route, target_url.clone()),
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
            spec(request.id, Method::DELETE, route, target_url.clone()),
            vec![spec(read, Method::GET, route, target_url)],
            (
                session.region(),
                "vserver",
                Some((project.clone(), session.region().to_owned())),
                true,
            ),
        )
        .map_err(|error| *error)?;
        self.locked = Some(LockedDelete {
            lock,
            target_read: read,
            write: request.id,
            origin_project: project,
            caller: None,
            project: None,
        });
        self.locked_probes().await
    }

    async fn locked_probes(&mut self) -> Result<(), Error> {
        loop {
            let pass = async {
                let locked = self
                    .locked
                    .as_ref()
                    .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
                let caller = target_lock::read_caller(
                    &self.client.session,
                    self.ctx,
                    &locked.lock,
                    self.reads.evidence_mut(),
                )
                .await?;
                let sources = caller.sources()?.clone();
                let project = self
                    .client
                    .session
                    .require_project_with_lock(
                        self.ctx,
                        self.reads.evidence_mut(),
                        &locked.lock,
                        &sources,
                    )
                    .await?;
                Ok::<_, Box<Error>>((caller, project))
            }
            .await;
            match pass {
                Ok((caller, project)) => {
                    let mut sources = caller.sources().map_err(|error| *error)?.clone();
                    sources.extend(project.sources().map_err(|error| *error)?);
                    self.keep_sources(&sources);
                    let locked = self
                        .locked
                        .as_mut()
                        .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
                    locked.caller = Some(caller);
                    locked.project = Some(project);
                    return Ok(());
                }
                Err(error) => {
                    if self
                        .locked
                        .as_ref()
                        .is_some_and(|locked| locked.lock.restart_after_unauthorized())
                    {
                        self.sources = Default::default();
                        continue;
                    }
                    return Err(*error);
                }
            }
        }
    }

    async fn restart_locked(&mut self) -> Result<bool, Error> {
        let Some(locked) = self.locked.as_mut() else {
            return Ok(false);
        };
        if !locked.lock.restart_after_unauthorized() {
            return Ok(false);
        }
        locked.caller = None;
        locked.project = None;
        self.sources = Default::default();
        self.locked_probes().await?;
        Ok(true)
    }

    pub(super) async fn locked_vpc(
        &mut self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<Vpc, Error> {
        loop {
            match self.vpc(ctx, id).await {
                Ok(row) => return Ok(row),
                Err(error) => {
                    if !self.restart_locked().await? {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub(super) async fn locked_table(
        &mut self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<RouteTable, Error> {
        loop {
            match self.table(ctx, id).await {
                Ok(row) => return Ok(row),
                Err(error) => {
                    if !self.restart_locked().await? {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub(super) fn activate_locked_delete(&mut self) -> Result<(), Error> {
        let sources = self.request_sources();
        let locked = self
            .locked
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let caller = locked
            .caller
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let project = locked
            .project
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        locked
            .lock
            .activate(
                self.evidence(),
                &sources,
                caller,
                (Some(project), Some(&locked.origin_project)),
            )
            .map_err(|error| *error)?;
        let sources = locked.lock.sources().map_err(|error| *error)?;
        self.keep_sources(&sources);
        Ok(())
    }
}
