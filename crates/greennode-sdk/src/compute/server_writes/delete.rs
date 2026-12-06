use super::*;
use crate::wire::product::{absence::AbsenceRoute, guard::Decision};
use std::collections::HashSet;

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Deletes a server and reports attached volumes, with optional reconciliation after confirmation.
    pub async fn delete_server(
        &self,
        ctx: &RequestContext,
        input: DeleteServerInput,
    ) -> Result<DeleteServerOutput, Failure<DeleteServerOutput>> {
        crate::wire::product::exit::finish!("compute.DeleteServer", async {
            crate::wire::product::exit::record_origins!(self.session, input, DeleteServerInput; server_id, delete_volumes, no_wait);
            let id = &input.server_id;
            path_id(DELETE.id, "ServerID", id).map_err(|error| not_sent(*error))?;
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
            }
            let mut evidence = Evidence::for_write();
            let body = json!({"deleteAllVolume": input.delete_volumes});
            self.guard_write(ctx, &json!([id, body]), &mut evidence)
                .map_err(|error| not_sent(*error))?;
            let project = self
                .session
                .require_project_id_with_evidence(ctx, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let base = self
                .session
                .endpoints()
                .vserver
                .as_ref()
                .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
            let dashboard = self
                .session
                .endpoints()
                .dashboard
                .as_ref()
                .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
            let invalid = || {
                not_sent(crate::wire::product::operation::unsafe_guard_response(
                    DELETE.id,
                ))
            };
            let target_url = url::Url::parse(
                &base
                    .route("v2", &[&project, "servers", id])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let project_url =
                url::Url::parse(&base.route("v1/projects", &[]).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?;
            let caller_url = url::Url::parse(
                &dashboard
                    .route("accounts-api/v1/auth/userinfo", &[])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let encoded = crate::model::sorted_value::to_vec(&body).map_err(|_| invalid())?;
            let request = |operation, method, route, url, body| {
                crate::wire::product::target_lock::TargetRequest::new(
                    operation, method, route, url, body,
                )
            };
            let lock = crate::wire::product::target_lock::TargetLock::new(
                request(
                    "compute.GetServer",
                    Method::GET,
                    "v2/{}/servers/{}",
                    target_url.clone(),
                    bytes::Bytes::new(),
                ),
                vec![
                    request(
                        "iam.GetCallerIdentity",
                        Method::GET,
                        "accounts-api/v1/auth/userinfo",
                        caller_url,
                        bytes::Bytes::new(),
                    ),
                    request(
                        "project.ListProjects",
                        Method::GET,
                        "v1/projects",
                        project_url,
                        bytes::Bytes::new(),
                    ),
                ],
                request(
                    DELETE.id,
                    Method::DELETE,
                    DELETE.template,
                    target_url.clone(),
                    bytes::Bytes::from(encoded),
                ),
                vec![request(
                    "compute.GetServer",
                    Method::GET,
                    "v2/{}/servers/{}",
                    target_url,
                    bytes::Bytes::new(),
                )],
                (
                    self.session.region(),
                    "vserver",
                    Some((project.clone(), self.session.region().to_owned())),
                    true,
                ),
            )
            .map_err(|error| not_sent(*error))?;
            let (server_guarded, identity_sources) = loop {
                let pass = async {
                    let sources = crate::wire::product::target_lock::verify_route(
                        &self.session,
                        ctx,
                        &lock,
                        &mut evidence,
                        ("compute.GetServer", Method::GET, "v2/{}/servers/{}"),
                    )
                    .await?;
                    let server = self
                        .server_guard_source_locked::<()>(
                            ctx,
                            id,
                            &mut evidence,
                            (None, &sources, Some(&lock)),
                        )
                        .await
                        .map_err(|failure| {
                            Box::new(preflight_error(failure, id, &evidence).into_parts().0)
                        })?;
                    Ok::<_, Box<Error>>((server, sources))
                }
                .await;
                match pass {
                    Ok(result) => break result,
                    Err(_) if lock.restart_after_unauthorized() => continue,
                    Err(error) => return Err(not_sent(*error)),
                }
            };
            let mut server_sources = server_guarded
                .sources()
                .map_err(|error| not_sent(*error))?
                .clone();
            server_sources.extend(&identity_sources);
            let mut server = server_guarded
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            if serde_json::to_value(&server).map_or(true, |value| evidence.output_reflects(&value))
            {
                return Err(not_sent(delete_inventory_error(&evidence)));
            }
            let inventory = self
                .volume
                .list_volumes_by_server_source(ctx, id, &mut evidence, &server_sources)
                .await
                .map_err(|error| not_sent(*error))?;
            let mut volume_sources = server_sources;
            volume_sources.extend(inventory.sources().map_err(|error| not_sent(*error))?);
            let volumes = inventory
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            let mut settlement_sources = volume_sources.clone();
            let boot = &server.boot_volume_id;
            let mut ids = Vec::with_capacity(volumes.items.len());
            let mut unique = HashSet::new();
            if evidence.text_reflects(boot) {
                return Err(not_sent(delete_inventory_error(&evidence)));
            }
            for volume in volumes.items {
                let id = volume.uuid;
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                    || evidence.text_reflects(&id)
                    || !unique.insert(id.clone())
                {
                    return Err(not_sent(delete_inventory_error(&evidence)));
                }
                if input.delete_volumes || id != *boot {
                    ids.push(id);
                }
            }
            lock.activate(&evidence, &volume_sources, Some(&project))
                .map_err(|error| not_sent(*error))?;
            volume_sources = crate::wire::product::target_lock::verify_route(
                &self.session,
                ctx,
                &lock,
                &mut evidence,
                (DELETE.id, Method::DELETE, DELETE.template),
            )
            .await
            .map_err(|error| not_sent(*error))?;
            settlement_sources.extend(&volume_sources);
            self.send_mutation_locked(
                ctx,
                &DELETE,
                (&[id], Some(&body)),
                (ReplyPolicy::Ordinary, &volume_sources, Some(&lock)),
                &mut evidence,
            )
            .await
            .map(drop)
            .map_err(write_error)?;
            if !input.no_wait {
                let deleted_sources = match self
                    .settle_server_locked(
                        ctx,
                        (id, Settlement::Deleted),
                        &volume_sources,
                        &mut server,
                        &mut evidence,
                        (None, Some(&lock)),
                    )
                    .await
                {
                    Ok(sources) => sources,
                    Err(error) => {
                        let partial =
                            decide_with_sources(&evidence, &settlement_sources, |decision| {
                                delete_output(decision, ids, input.delete_volumes)
                            })
                            .ok()
                            .flatten();
                        return Err(Failure::new(
                            settlement_error(
                                DELETE.id,
                                *error,
                                "call GetServer to check its status",
                                &evidence,
                            ),
                            partial,
                            WriteDispatch::MayHaveBeenSent,
                        ));
                    }
                };
                volume_sources.extend(&deleted_sources);
                settlement_sources.extend(&deleted_sources);
                if !input.delete_volumes {
                    let mut kept = Vec::with_capacity(ids.len());
                    for volume_id in ids {
                        let (result, sources) = match self
                            .volume
                            .volume_absence_decision(
                                ctx,
                                &volume_id,
                                &mut evidence,
                                &volume_sources,
                            )
                            .await
                        {
                            Ok(result) => result,
                            Err(error)
                                if crate::wire::product::decision::probe_status(&error)
                                    .is_some() =>
                            {
                                kept.push(volume_id);
                                continue;
                            }
                            Err(error) => {
                                return Err(Failure::new(
                                    settlement_error(
                                        DELETE.id,
                                        *error,
                                        "read the volume to confirm it was kept",
                                        &evidence,
                                    ),
                                    None,
                                    WriteDispatch::MayHaveBeenSent,
                                ));
                            }
                        };
                        decide_with_sources(&evidence, &sources, |_| ()).map_err(|error| {
                            Failure::new(
                                settlement_error(
                                    DELETE.id,
                                    *error,
                                    "read the volume to confirm it was kept",
                                    &evidence,
                                ),
                                None,
                                WriteDispatch::MayHaveBeenSent,
                            )
                        })?;
                        volume_sources.extend(&sources);
                        settlement_sources.extend(&sources);
                        match result {
                            Ok(_) => kept.push(volume_id),
                            Err(error) => {
                                let missing = match error
                                    .message_id_absence_sources(VOLUME_ABSENCE, &[&volume_id])
                                {
                                    Ok(missing) => missing,
                                    Err(refusal) => {
                                        let cause = *refusal.into_error(*error);
                                        let partial = decide_with_sources(
                                            &evidence,
                                            &settlement_sources,
                                            |decision| delete_output(decision, kept, false),
                                        )
                                        .ok()
                                        .flatten();
                                        return Err(Failure::new(
                                            settlement_error(
                                                DELETE.id,
                                                cause,
                                                "read the volume to confirm it was kept",
                                                &evidence,
                                            ),
                                            partial,
                                            WriteDispatch::MayHaveBeenSent,
                                        ));
                                    }
                                };
                                if let Some(absence) = missing {
                                    decide_with_sources(&evidence, &absence, |_| ()).map_err(
                                        |error| {
                                            Failure::new(
                                                *error,
                                                None,
                                                WriteDispatch::MayHaveBeenSent,
                                            )
                                        },
                                    )?;
                                    volume_sources.extend(&absence);
                                    settlement_sources.extend(&absence);
                                    continue;
                                }
                                let source =
                                    match error.absence_sources(VOLUME_ABSENCE, &[&volume_id]) {
                                        Ok(source) => source,
                                        Err(refusal) => {
                                            let cause = *refusal.into_error(*error);
                                            let partial = decide_with_sources(
                                                &evidence,
                                                &settlement_sources,
                                                |decision| delete_output(decision, kept, false),
                                            )
                                            .ok()
                                            .flatten();
                                            return Err(Failure::new(
                                                settlement_error(
                                                    DELETE.id,
                                                    cause,
                                                    "read the volume to confirm it was kept",
                                                    &evidence,
                                                ),
                                                partial,
                                                WriteDispatch::MayHaveBeenSent,
                                            ));
                                        }
                                    };
                                if let Some(source) = source {
                                    decide_with_sources(&evidence, &source, |_| ()).map_err(
                                        |error| {
                                            Failure::new(
                                                *error,
                                                None,
                                                WriteDispatch::MayHaveBeenSent,
                                            )
                                        },
                                    )?;
                                    volume_sources.extend(&source);
                                    settlement_sources.extend(&source);
                                    kept.push(volume_id);
                                    continue;
                                }
                                if !error.is_body_too_large()
                                    && !error.is_credential_exhaustion()
                                    && error.api_error().is_some_and(|api| {
                                        api.code() != "InvalidResponse"
                                            && api.observed_status() != Some(403)
                                            && (crate::wire::product::operation::is_scoped_read_failure(&error)
                                                || crate::wire::product::operation::retryable_confirmation_read(&error))
                                    })
                                {
                                    kept.push(volume_id);
                                    continue;
                                }
                                let partial = decide_with_sources(
                                    &evidence,
                                    &settlement_sources,
                                    |decision| delete_output(decision, kept, false),
                                )
                                .ok()
                                .flatten();
                                return Err(Failure::new(
                                    settlement_error(
                                        DELETE.id,
                                        *error,
                                        "read the volume to confirm it was kept",
                                        &evidence,
                                    ),
                                    partial,
                                    WriteDispatch::MayHaveBeenSent,
                                ));
                            }
                        }
                    }
                    ids = kept;
                }
            }
            decide_with_sources(&evidence, &settlement_sources, |decision| {
                delete_output(decision, ids, input.delete_volumes)
            })
            .map_err(|error| {
                Failure::new(
                    settlement_error(
                        DELETE.id,
                        *error,
                        "read the volumes to confirm which were kept",
                        &evidence,
                    ),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                )
            })?
            .ok_or_else(|| {
                Failure::new(
                    delete_inventory_error(&evidence),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                )
            })
        })
    }
}

pub(super) fn delete_inventory_error(evidence: &Evidence) -> Error {
    api(
        DELETE.id,
        None,
        "InvalidResponse",
        "invalid attached volume inventory; body withheld",
        evidence,
    )
}

pub(super) fn delete_output(
    decision: Decision<'_>,
    ids: Vec<String>,
    delete: bool,
) -> Option<DeleteServerOutput> {
    let evidence = decision.evidence();
    if !evidence.can_retain_partial() {
        return None;
    }
    let retained = ids
        .into_iter()
        .map(|id| {
            if evidence.text_reflects(&id) {
                "<redacted>".into()
            } else {
                id
            }
        })
        .collect();
    Some(if delete {
        DeleteServerOutput {
            deleted_volume_ids: retained,
            kept_volume_ids: Vec::new(),
        }
    } else {
        DeleteServerOutput {
            deleted_volume_ids: Vec::new(),
            kept_volume_ids: retained,
        }
    })
}

pub(super) const VOLUME_ABSENCE: AbsenceRoute =
    AbsenceRoute::in_project("volume.GetVolume", "GET", "v2/{}/volumes/{}");

pub(super) fn preflight_error(
    failure: Failure<()>,
    id: &str,
    evidence: &Evidence,
) -> Failure<super::DeleteServerOutput> {
    let error = failure.into_parts().0;
    if crate::wire::product::absence::is_not_found_diagnostic(&error) {
        match error.message_id_absence_sources(super::super::inventory::GET_SERVER_ABSENCE, &[id]) {
            Ok(Some(sources)) if decide_with_sources(evidence, &sources, |_| ()).is_ok() => {
                return not_sent(crate::wire::product::absence::proven_not_found(
                    DELETE.id, evidence,
                ));
            }
            Err(refusal) => {
                return not_sent(refusal.map_preflight(error, |cause| {
                    crate::wire::product::operation::unsafe_guard_response(DELETE.id)
                        .with_cause(cause)
                }));
            }
            _ => {}
        }
        return not_sent(crate::wire::product::operation::unsafe_guard_response(
            DELETE.id,
        ));
    }
    not_sent(error)
}

pub(super) fn write_error<O>(failure: Failure<O>) -> Failure<O> {
    let (error, partial, dispatch) = failure.into_parts();
    let error = if crate::wire::product::absence::is_not_found_diagnostic(&error) {
        crate::wire::product::operation::unsafe_guard_response(DELETE.id)
    } else if error
        .api_error()
        .and_then(crate::ApiError::observed_status)
        .is_some_and(|status| (300..400).contains(&status))
    {
        Error::new(ErrorClass::NotSettled).with_cause(error)
    } else {
        error
    };
    Failure::new(error, partial, dispatch)
}
