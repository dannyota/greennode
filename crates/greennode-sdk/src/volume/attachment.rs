use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet, decide_with_sources},
};
use http::Method;
use serde::Serialize;
use serde_json::json;

use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::wire::{DETAIL_SHAPE, Object, Redact, api, shape};
use super::write::{
    Mutation, Settlement, attached, available, finish, in_use, not_sent, screen_state,
};
use super::{Client, Read, Volume, path_id};

const ATTACH: Mutation = Mutation {
    id: "volume.AttachVolume",
    route: "v2/{}/volumes/{}/servers/{}/attach",
    method: Method::PUT,
    once: false,
};
const DETACH: Mutation = Mutation {
    id: "volume.DetachVolume",
    route: "v2/{}/volumes/{}/servers/{}/detach",
    method: Method::PUT,
    once: false,
};
const DELETE: Mutation = Mutation {
    id: "volume.DeleteVolume",
    route: "v2/{}/volumes/{}",
    method: Method::DELETE,
    once: false,
};

/// Identifies the volume and server for an attachment.
#[derive(Clone, Default)]
pub struct AttachVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
    /// Target server UUID.
    pub server_id: String,
    /// Returns current state once the attachment is accepted.
    pub no_wait: bool,
}

crate::error::debug_record!(AttachVolumeInput {
    volume_id,
    server_id,
    no_wait
});

/// Identifies the volume and server for a detachment.
#[derive(Clone, Default)]
pub struct DetachVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
    /// Server UUID from which to detach the volume.
    pub server_id: String,
    /// Allows detachment without requiring a stopped server.
    pub allow_running: bool,
    /// Returns current state once the detachment is accepted.
    pub no_wait: bool,
}

crate::error::debug_record!(DetachVolumeInput {
    volume_id,
    server_id,
    allow_running,
    no_wait
});

/// The attachment state and whether the request changed it.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct AttachVolumeOutput {
    /// Last observed or pre-write volume state.
    pub volume: Volume,
    /// Whether an attachment write was accepted.
    pub changed: bool,
}

crate::wire::product::output::public_fields!(AttachVolumeOutput { volume, changed });

/// The detachment state and whether the request changed it.
pub type DetachVolumeOutput = AttachVolumeOutput;

impl Redact for AttachVolumeOutput {
    fn redact(&mut self, evidence: &Evidence) {
        self.volume.redact(evidence);
    }
}

/// Identifies a detached volume whose data should be deleted.
#[derive(Clone, Default)]
pub struct DeleteVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
    /// Returns once the deletion is accepted.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteVolumeInput { volume_id, no_wait });

/// The deletion acknowledgement has no result fields.
#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize)]
pub struct DeleteVolumeOutput {}

crate::wire::product::output::public_fields!(DeleteVolumeOutput {});

impl Redact for DeleteVolumeOutput {
    fn redact(&mut self, _: &Evidence) {}
}

/// Safety check that stopped a volume write before dispatch.
#[derive(Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum WriteRefusal {
    /// The volume is attached to a server.
    VolumeInUse,
    /// The volume is a boot volume or its role could not be confirmed.
    BootVolume,
    /// The server must be stopped before detachment.
    ServerRunning,
}

crate::error::debug_record!(WriteRefusal; VolumeInUse, BootVolume, ServerRunning);

#[derive(Default, Serialize)]
struct DetachServerState {
    status: String,
    boot_volume_id: String,
}

crate::error::debug_record!(DetachServerState {
    status,
    boot_volume_id
});

impl crate::wire::product::output::PublicOutput for DetachServerState {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.status, identifier, "status", "status")
            || scan.field(
                &self.boot_volume_id,
                identifier,
                "bootVolumeId",
                "boot_volume_id",
            )
    }
}

struct Attachment<'a> {
    volume: &'a str,
    server: &'a str,
    no_wait: bool,
    mode: AttachmentMode,
}

#[derive(Clone, Copy)]
enum AttachmentMode {
    Attach,
    Detach { allow_running: bool },
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Attaches the volume unless it is already attached to the selected server.
    pub async fn attach_volume(
        &self,
        ctx: &RequestContext,
        input: AttachVolumeInput,
    ) -> Result<AttachVolumeOutput, Failure<AttachVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.AttachVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, AttachVolumeInput; volume_id, server_id, no_wait);
            self.change_attachment(
                ctx,
                Attachment {
                    volume: &input.volume_id,
                    server: &input.server_id,
                    no_wait: input.no_wait,
                    mode: AttachmentMode::Attach,
                },
            )
            .await
        })
    }

    /// Detaches a non-boot volume after confirming the server is stopped or the caller opted in.
    pub async fn detach_volume(
        &self,
        ctx: &RequestContext,
        input: DetachVolumeInput,
    ) -> Result<DetachVolumeOutput, Failure<DetachVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.DetachVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, DetachVolumeInput; volume_id, server_id, allow_running, no_wait);
            self.change_attachment(
                ctx,
                Attachment {
                    volume: &input.volume_id,
                    server: &input.server_id,
                    no_wait: input.no_wait,
                    mode: AttachmentMode::Detach {
                        allow_running: input.allow_running,
                    },
                },
            )
            .await
        })
    }

    async fn change_attachment(
        &self,
        ctx: &RequestContext,
        input: Attachment<'_>,
    ) -> Result<AttachVolumeOutput, Failure<AttachVolumeOutput>> {
        let mutation = match input.mode {
            AttachmentMode::Attach => &ATTACH,
            AttachmentMode::Detach { .. } => &DETACH,
        };
        let mut evidence = Evidence::for_write();
        path_id(mutation.id, "VolumeID", input.volume).map_err(not_sent)?;
        path_id(mutation.id, "ServerID", input.server).map_err(not_sent)?;
        let body = json!({});
        self.guard_inputs(
            ctx,
            &mut evidence,
            &[input.volume, input.server],
            Some(&body),
        )
        .map_err(not_sent)?;
        let volume = self
            .volume_source(ctx, input.volume, &mut evidence)
            .await
            .map_err(not_sent)?;
        let mut write_sources = volume.sources().map_err(not_sent)?.clone();
        let current = volume.recheck(&evidence).map_err(not_sent)?;
        screen_state(&evidence, current).map_err(not_sent)?;
        let attach = matches!(input.mode, AttachmentMode::Attach);
        if attached(current, input.server) == attach {
            let current = volume.into_checked(&evidence).map_err(not_sent)?;
            let current =
                decide_with_sources(&evidence, &write_sources, |_| current).map_err(not_sent)?;
            return finish(
                AttachVolumeOutput {
                    volume: current,
                    changed: false,
                },
                Ok(()),
                &evidence,
                mutation,
                input.volume,
                None,
                WriteDispatch::NotSent,
            );
        }
        let project = self.project(ctx, &mut evidence).await.map_err(not_sent)?;
        if let AttachmentMode::Detach { allow_running } = input.mode {
            let server_sources = self
                .check_detachment(
                    ctx,
                    (&project, &input),
                    (&volume, &write_sources),
                    allow_running,
                    &mut evidence,
                )
                .await
                .map_err(not_sent)?;
            write_sources.extend(&server_sources);
        }
        let mut volume = volume.into_checked(&evidence).map_err(not_sent)?;
        self.send_write(
            ctx,
            mutation,
            &[&project, input.volume, input.server],
            Some(&body),
            &write_sources,
            &mut evidence,
        )
        .await?;
        let result = if input.no_wait {
            Ok(())
        } else {
            let settlement = if attach {
                Settlement::Attached(input.server)
            } else {
                Settlement::Detached
            };
            self.settle(
                ctx,
                (mutation.id, input.volume),
                settlement,
                &write_sources,
                &mut volume,
                &mut evidence,
            )
            .await
        };
        finish(
            AttachVolumeOutput {
                volume,
                changed: true,
            },
            result,
            &evidence,
            mutation,
            input.volume,
            None,
            WriteDispatch::MayHaveBeenSent,
        )
    }

    async fn check_detachment(
        &self,
        ctx: &RequestContext,
        (project, input): (&str, &Attachment<'_>),
        (volume, volume_sources): (&Guarded<Volume>, &SourceSet),
        allow_running: bool,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        let read = Read::vserver(
            DETACH.id,
            "v2/{}/servers/{}",
            "invalid response shape; body withheld",
        );
        let server = self
            .read_source(
                ctx,
                read,
                (&[project, input.server], &[]),
                evidence,
                (volume_sources, ReceiptClass::Ordinary),
                |raw, names| {
                    let envelope = Object::parse(raw, names)?;
                    envelope.get("data")?.map_or_else(
                        || Ok(DetachServerState::default()),
                        |data| {
                            let row = Object::parse(data, names)?;
                            Ok(DetachServerState {
                                status: row.value("status")?,
                                boot_volume_id: row.value("bootVolumeId")?,
                            })
                        },
                    )
                },
            )
            .await?;
        let server_sources = server.sources()?.clone();
        let mut check_sources = volume_sources.clone();
        check_sources.extend(&server_sources);
        let DetachServerState {
            status,
            boot_volume_id: boot,
        } = server.recheck(evidence)?;
        let volume = volume.recheck(evidence)?;
        let server = safe_label(input.server, evidence);
        let id = safe_label(input.volume, evidence);
        if !super::inventory::response_id(boot) {
            return Err(decide_with_sources(evidence, &check_sources, |_| {
                refusal(
                    WriteRefusal::BootVolume,
                    &format!(
                        "volume: cannot detach the boot volume: volume.DetachVolume: server {server} reported no boot volume id; refusing to detach volume {id} until this is confirmed safe"
                    ),
                )
            })?);
        }
        if volume.bootable || volume.uuid == *boot {
            return Err(decide_with_sources(evidence, &check_sources, |_| {
                refusal(
                    WriteRefusal::BootVolume,
                    &format!(
                        "volume: cannot detach the boot volume: volume.DetachVolume: volume {id} is server {server}'s boot volume"
                    ),
                )
            })?);
        }
        if !allow_running && !crate::go_text::go_equal_fold(status, "STOPPED") {
            return Err(decide_with_sources(evidence, &check_sources, |_| {
                refusal(
                    WriteRefusal::ServerRunning,
                    &format!(
                        "volume: server is running: volume.DetachVolume: server {server} is {status:?}, not STOPPED; stop it first, or unmount and pass AllowRunning"
                    ),
                )
            })?);
        }
        decide_with_sources(evidence, &check_sources, |_| server_sources)
    }

    /// Deletes a volume only after a current read confirms it is detached.
    pub async fn delete_volume(
        &self,
        ctx: &RequestContext,
        input: DeleteVolumeInput,
    ) -> Result<DeleteVolumeOutput, Failure<DeleteVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.DeleteVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, DeleteVolumeInput; volume_id, no_wait);
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Box::new(Error::new(ErrorClass::InvalidConfig))));
            }
            let mut evidence = Evidence::for_write();
            let id = &input.volume_id;
            path_id(DELETE.id, "VolumeID", id).map_err(not_sent)?;
            self.guard_inputs(ctx, &mut evidence, &[id], None)
                .map_err(not_sent)?;
            let project = self.project(ctx, &mut evidence).await.map_err(not_sent)?;
            let base = self
                .session
                .endpoints()
                .vserver
                .as_ref()
                .ok_or_else(|| not_sent(Box::new(Error::new(ErrorClass::InvalidConfig))))?;
            let dashboard = self
                .session
                .endpoints()
                .dashboard
                .as_ref()
                .ok_or_else(|| not_sent(Box::new(Error::new(ErrorClass::InvalidConfig))))?;
            let invalid = || {
                not_sent(Box::new(
                    crate::wire::product::operation::unsafe_guard_response(DELETE.id),
                ))
            };
            let target_url = url::Url::parse(
                &base
                    .route("v2", &[&project, "volumes", id])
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
            let request = |operation, method, route, url| {
                crate::wire::product::target_lock::TargetRequest::new(
                    operation,
                    method,
                    route,
                    url,
                    bytes::Bytes::new(),
                )
            };
            let lock = crate::wire::product::target_lock::TargetLock::new(
                request(
                    "volume.GetVolume",
                    Method::GET,
                    "v2/{}/volumes/{}",
                    target_url.clone(),
                ),
                vec![
                    request(
                        "iam.GetCallerIdentity",
                        Method::GET,
                        "accounts-api/v1/auth/userinfo",
                        caller_url,
                    ),
                    request(
                        "project.ListProjects",
                        Method::GET,
                        "v1/projects",
                        project_url,
                    ),
                ],
                request(DELETE.id, Method::DELETE, DELETE.route, target_url.clone()),
                vec![request(
                    "volume.GetVolume",
                    Method::GET,
                    "v2/{}/volumes/{}",
                    target_url,
                )],
                (
                    self.session.region(),
                    "vserver",
                    Some((project.clone(), self.session.region().to_owned())),
                    true,
                ),
            )
            .map_err(not_sent)?;
            let (guarded, identity_sources) = loop {
                let pass = async {
                    let sources = crate::wire::product::target_lock::verify_route(
                        &self.session,
                        ctx,
                        &lock,
                        &mut evidence,
                        ("volume.GetVolume", Method::GET, "v2/{}/volumes/{}"),
                    )
                    .await?;
                    let guarded = self
                        .volume_detail_source_with_lock(
                            ctx,
                            id,
                            &mut evidence,
                            &sources,
                            Some(&lock),
                        )
                        .await?;
                    Ok::<_, Box<Error>>((guarded, sources))
                }
                .await;
                match pass {
                    Ok(result) => break result,
                    Err(_) if lock.restart_after_unauthorized() => continue,
                    Err(error) => {
                        if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                            match error
                                .message_id_absence_sources(super::inventory::VOLUME_ABSENCE, &[id])
                            {
                                Ok(Some(sources))
                                    if decide_with_sources(&evidence, &sources, |_| ()).is_ok() =>
                                {
                                    return Err(not_sent(Box::new(
                                        crate::wire::product::absence::proven_not_found(
                                            DELETE.id, &evidence,
                                        ),
                                    )));
                                }
                                Err(refusal) => {
                                    return Err(not_sent(Box::new(refusal.map_preflight(
                                        *error,
                                        |cause| {
                                            crate::wire::product::operation::unsafe_guard_response(
                                                DELETE.id,
                                            )
                                            .with_cause(cause)
                                        },
                                    ))));
                                }
                                _ => {}
                            }
                            return Err(not_sent(Box::new(
                                crate::wire::product::operation::unsafe_guard_response(DELETE.id),
                            )));
                        }
                        return Err(not_sent(error));
                    }
                }
            };
            let mut write_sources = guarded.sources().map_err(not_sent)?.clone();
            write_sources.extend(&identity_sources);
            let detail = guarded.recheck(&evidence).map_err(not_sent)?;
            let volume = &detail.volume;
            let attachment_known = detail.attachment_known;
            screen_state(&evidence, volume).map_err(not_sent)?;
            if in_use(volume)
                || !volume.server_id.is_empty()
                || volume
                    .server_id_list
                    .as_ref()
                    .is_some_and(|servers| !servers.is_empty())
            {
                return Err(not_sent(
                    decide_with_sources(&evidence, &write_sources, |_| {
                        refusal(
                            WriteRefusal::VolumeInUse,
                            &format!(
                                "volume: volume in use: volume.DeleteVolume: volume {} is attached to a server; detach it first",
                                safe_label(id, &evidence)
                            ),
                        )
                    })
                    .map_err(not_sent)?,
                ));
            }
            if !attachment_known
                || (!available(volume) && !crate::go_text::go_equal_fold(&volume.status, "ERROR"))
            {
                return Err(not_sent(
                    decide_with_sources(&evidence, &write_sources, |_| {
                        shape(DELETE.id, DETAIL_SHAPE)
                    })
                    .map_err(not_sent)?,
                ));
            }
            lock.activate(&evidence, &write_sources, Some(&project))
                .map_err(not_sent)?;
            let write_sources = crate::wire::product::target_lock::verify_route(
                &self.session,
                ctx,
                &lock,
                &mut evidence,
                (DELETE.id, Method::DELETE, DELETE.route),
            )
            .await
            .map_err(not_sent)?;
            let mut volume = guarded.into_checked(&evidence).map_err(not_sent)?.volume;
            self.send_write_locked(
                ctx,
                &DELETE,
                &[&project, id],
                None,
                (&write_sources, Some(&lock)),
                &mut evidence,
            )
            .await
            .map_err(|failure| {
                let (error, partial, dispatch) = failure.into_parts();
                if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                    Failure::new(
                        crate::wire::product::operation::unsafe_guard_response(DELETE.id),
                        partial,
                        dispatch,
                    )
                } else if error
                    .api_error()
                    .and_then(crate::ApiError::observed_status)
                    .is_some_and(|status| (300..400).contains(&status))
                {
                    Failure::new(
                        Error::new(ErrorClass::NotSettled).with_cause(error),
                        partial,
                        dispatch,
                    )
                } else {
                    Failure::new(error, partial, dispatch)
                }
            })?;
            let result = if input.no_wait {
                Ok(())
            } else {
                self.settle_locked(
                    ctx,
                    (DELETE.id, id),
                    Settlement::Deleted,
                    (&write_sources, Some(&lock)),
                    &mut volume,
                    &mut evidence,
                )
                .await
            };
            finish(
                DeleteVolumeOutput {},
                result,
                &evidence,
                &DELETE,
                id,
                None,
                WriteDispatch::MayHaveBeenSent,
            )
        })
    }
}

fn refusal(identity: WriteRefusal, message: &str) -> Box<Error> {
    Box::new(
        Error::new(ErrorClass::Api)
            .with_detail(identity)
            .with_cause(api("", None, "", message)),
    )
}

fn safe_label<'a>(text: &'a str, evidence: &Evidence) -> &'a str {
    if evidence.text_reflects(text) {
        "<redacted>"
    } else {
        text
    }
}
