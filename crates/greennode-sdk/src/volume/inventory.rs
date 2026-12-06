use crate::wire::strict_json::FieldNames;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    operation::{self, Reflection, RouteAuth},
    options::{Options, PathIds},
};
use crate::{Error, Failure, List, PagedList, RequestContext};

use super::wire::{DETAIL_SHAPE, FromWire, Object, PAGE_SHAPE, Redact, ShapeResult, api, screen};
use super::{Client, Read, Volume, decode, output, page_query, path_id};

const VOLUMES: Read = Read::vserver("volume.ListVolumes", "v2/{}/volumes", PAGE_SHAPE);
pub(super) const VOLUME: Read = Read::vserver("volume.GetVolume", "v2/{}/volumes/{}", DETAIL_SHAPE);
pub(super) const VOLUME_ABSENCE: crate::wire::product::absence::AbsenceRoute =
    crate::wire::product::absence::AbsenceRoute::in_project(
        "volume.GetVolume",
        "GET",
        VOLUME.route,
    );
const UNDERLYING: Read = Read::vserver(
    "volume.GetUnderlyingVolume",
    "v2/{}/volumes/{}/mapping",
    DETAIL_SHAPE,
);
const BY_SERVER: Read = Read::vserver(
    "volume.ListVolumesByServer",
    "v2/{}/volumes/servers/{}",
    "invalid response shape; body withheld",
);

/// Name filter and page selection for the volume inventory.
#[derive(Clone, Default)]
pub struct ListVolumesInput {
    /// Volume name filter.
    pub name: String,
    /// One-based page number. A nonpositive value selects the default.
    pub page: i64,
    /// Requested page size. A nonpositive value selects the default.
    pub size: i64,
}

crate::error::debug_record!(ListVolumesInput { name, page, size });

/// Indicates that the service did not return a volume status.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct UnexpectedStatus;

crate::error::debug_record!(UnexpectedStatus unit);

/// One page of volumes.
pub type ListVolumesOutput = PagedList<Volume>;

/// Identifies a volume to read.
#[derive(Clone, Default)]
pub struct GetVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
}

crate::error::debug_record!(GetVolumeInput { volume_id });

/// The requested volume.
#[derive(Clone, PartialEq, Serialize)]
pub struct GetVolumeOutput {
    /// Current volume details.
    #[serde(rename = "Volume")]
    pub volume: Volume,
}

crate::wire::product::output::public_fields!(GetVolumeOutput { volume });

/// Identifies a volume whose backing volume should be read.
#[derive(Clone, Default)]
pub struct GetUnderlyingVolumeInput {
    /// Volume UUID.
    pub volume_id: String,
}

crate::error::debug_record!(GetUnderlyingVolumeInput { volume_id });

/// The requested backing volume.
pub type GetUnderlyingVolumeOutput = GetVolumeOutput;

/// Identifies the server whose attached volumes should be read.
#[derive(Clone, Default)]
pub struct ListVolumesByServerInput {
    /// Server UUID.
    pub server_id: String,
}

crate::error::debug_record!(ListVolumesByServerInput { server_id });

/// Volumes attached to the server, including the boot volume.
pub type ListVolumesByServerOutput = List<Volume>;

#[derive(Serialize)]
pub(super) struct VolumeDetail {
    pub(super) volume: Volume,
    #[serde(skip)]
    pub(super) attachment_known: bool,
}

crate::error::debug_record!(VolumeDetail {
    volume,
    attachment_known
});

impl crate::wire::product::output::PublicOutput for VolumeDetail {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.volume.public_reflects(scan, identifier)
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Reads the selected page of volumes in the configured project.
    pub async fn list_volumes(
        &self,
        ctx: &RequestContext,
        input: ListVolumesInput,
    ) -> Result<ListVolumesOutput, Failure<ListVolumesOutput>> {
        crate::wire::product::exit::finish!("volume.ListVolumes", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListVolumesInput; name, page, size);
            output(self.volumes(ctx, &input, &mut Evidence::new()).await)
        })
    }

    pub(super) async fn volumes(
        &self,
        ctx: &RequestContext,
        input: &ListVolumesInput,
        evidence: &mut Evidence,
    ) -> Result<ListVolumesOutput, Box<Error>> {
        let project = self.project(ctx, evidence).await?;
        let (page, size) = page_query(input.page, input.size);
        self.read(
            ctx,
            VOLUMES,
            &[&project],
            &[("name", &input.name), ("page", &page), ("size", &size)],
            evidence,
            volume_page,
        )
        .await
    }

    pub(super) async fn volumes_source(
        &self,
        ctx: &RequestContext,
        name: &str,
        page: i64,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<ListVolumesOutput>, Box<Error>> {
        let project = self.project(ctx, evidence).await?;
        let (page, size) = page_query(page, 0);
        self.read_source(
            ctx,
            VOLUMES,
            (
                &[&project],
                &[("name", name), ("page", &page), ("size", &size)],
            ),
            evidence,
            (sources, ReceiptClass::Page),
            volume_page,
        )
        .await
    }

    /// Reads one volume and verifies its UUID and presence of a status.
    pub async fn get_volume(
        &self,
        ctx: &RequestContext,
        input: GetVolumeInput,
    ) -> Result<GetVolumeOutput, Failure<GetVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.GetVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetVolumeInput; volume_id);
            output(
                self.get_volume_with_evidence(ctx, &input.volume_id, &mut Evidence::new())
                    .await,
            )
        })
    }

    pub(crate) async fn get_volume_with_evidence(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<GetVolumeOutput, Box<Error>> {
        let mut volume = self.volume(ctx, id, evidence).await?;
        volume.redact(evidence);
        screen(evidence, GetVolumeOutput { volume }, VOLUME.id)
    }

    pub(super) async fn volume(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Volume, Box<Error>> {
        self.volume_detail(ctx, id, evidence)
            .await
            .map(|(volume, _)| volume)
    }

    pub(super) async fn volume_detail(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<(Volume, bool), Box<Error>> {
        path_id(VOLUME.id, "VolumeID", id)?;
        let project = self.project(ctx, evidence).await?;
        let (volume, attachment_known) = self
            .read_value(ctx, VOLUME, &[&project, id], &[], evidence, |raw, names| {
                decode_volume_detail(raw, names, id)
            })
            .await?;
        require_status(&volume)?;
        Ok((volume, attachment_known))
    }

    pub(super) async fn volume_source(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Guarded<Volume>, Box<Error>> {
        self.volume_source_with_sources(ctx, id, evidence, &SourceSet::default())
            .await
    }

    pub(super) async fn volume_source_with_sources(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<Volume>, Box<Error>> {
        self.volume_source_with_lock(ctx, id, evidence, sources, None)
            .await
    }

    pub(super) async fn volume_source_with_lock(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
        lock: Option<&crate::wire::product::target_lock::TargetLock>,
    ) -> Result<Guarded<Volume>, Box<Error>> {
        path_id(VOLUME.id, "VolumeID", id)?;
        let project = self.project(ctx, evidence).await?;
        let current = self
            .read_source_locked(
                ctx,
                VOLUME,
                (&[&project, id], &[]),
                evidence,
                (sources, ReceiptClass::Ordinary, lock),
                |raw, names| decode_volume_detail(raw, names, id).map(|(volume, _)| volume),
            )
            .await?;
        require_status(current.recheck(evidence)?)?;
        Ok(current)
    }

    pub(super) async fn volume_detail_source_with_lock(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
        lock: Option<&crate::wire::product::target_lock::TargetLock>,
    ) -> Result<Guarded<VolumeDetail>, Box<Error>> {
        path_id(VOLUME.id, "VolumeID", id)?;
        let project = self.project(ctx, evidence).await?;
        let current = self
            .read_source_locked(
                ctx,
                VOLUME,
                (&[&project, id], &[]),
                evidence,
                (sources, ReceiptClass::Ordinary, lock),
                |raw, names| {
                    decode_volume_detail(raw, names, id).map(|(volume, attachment_known)| {
                        VolumeDetail {
                            volume,
                            attachment_known,
                        }
                    })
                },
            )
            .await?;
        require_status(&current.recheck(evidence)?.volume)?;
        Ok(current)
    }

    pub(crate) async fn volume_absence_decision(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<(Result<Guarded<()>, Box<Error>>, SourceSet), Box<Error>> {
        path_id(VOLUME.id, "VolumeID", id)?;
        let project = self.project(ctx, evidence).await?;
        let operation = VOLUME.operation(Reflection::Guard);
        let route = crate::wire::product::decision::Route {
            operation: operation.id,
            method: operation.method.clone(),
            template: operation.template,
            product: "vserver",
            probe_project: true,
            recovery: operation.allow_recovery
                && !matches!(operation.retry, crate::wire::product::redirect::Retry::Once),
        };
        let exchange = crate::wire::product::decision::Exchange::new(
            &self.session,
            ctx,
            route,
            Some(&project),
            sources,
        )?;
        loop {
            let pass = async {
                let verified = exchange.verify(evidence).await?;
                let result = self
                    .read_inventory_source(
                        ctx,
                        VOLUME,
                        &[&project, id],
                        evidence,
                        (&verified.options(), verified.source()),
                        |raw, names| {
                            Object::parse(raw, names)
                                .map_err(|issue| VOLUME.decode_error(issue))?;
                            Ok(())
                        },
                    )
                    .await;
                let mut joined = verified.sources().clone();
                if let Ok(guarded) = &result {
                    joined = verified.joined(guarded.sources()?);
                } else if let Err(error) = &result
                    && let Some(absence) = error.absence_sources(VOLUME_ABSENCE, &[id])
                {
                    joined = verified.joined(&absence);
                }
                Ok::<_, Box<Error>>((result, joined))
            }
            .await;
            match pass {
                Ok((Err(_), _)) if exchange.restart() => continue,
                Err(_) if exchange.restart() => continue,
                other => break other,
            }
        }
    }

    /// Reads the backing volume mapping.
    pub async fn get_underlying_volume(
        &self,
        ctx: &RequestContext,
        input: GetUnderlyingVolumeInput,
    ) -> Result<GetUnderlyingVolumeOutput, Failure<GetUnderlyingVolumeOutput>> {
        crate::wire::product::exit::finish!("volume.GetUnderlyingVolume", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetUnderlyingVolumeInput; volume_id);
            output(
                async {
                    path_id(UNDERLYING.id, "VolumeID", &input.volume_id)?;
                    let mut evidence = Evidence::new();
                    let project = self.project(ctx, &mut evidence).await?;
                    let mut volume = self
                        .read_value(
                            ctx,
                            UNDERLYING,
                            &[&project, &input.volume_id],
                            &[],
                            &mut evidence,
                            Volume::from_wire,
                        )
                        .await?;
                    volume.redact(&evidence);
                    screen(&evidence, GetVolumeOutput { volume }, UNDERLYING.id)
                }
                .await,
            )
        })
    }

    /// Lists the volumes attached to the specified server, including its boot volume.
    pub async fn list_volumes_by_server(
        &self,
        ctx: &RequestContext,
        input: ListVolumesByServerInput,
    ) -> Result<ListVolumesByServerOutput, Failure<ListVolumesByServerOutput>> {
        crate::wire::product::exit::finish!("volume.ListVolumesByServer", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListVolumesByServerInput; server_id);
            output(
                self.list_volumes_by_server_with_evidence(
                    ctx,
                    &input.server_id,
                    &mut Evidence::new(),
                )
                .await,
            )
        })
    }

    pub(crate) async fn list_volumes_by_server_with_evidence(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<ListVolumesByServerOutput, Box<Error>> {
        path_id(BY_SERVER.id, "ServerID", id)?;
        let project = self.project(ctx, evidence).await?;
        self.read(
            ctx,
            BY_SERVER,
            &[&project, id],
            &[],
            evidence,
            decode_volumes_by_server,
        )
        .await
    }

    pub(crate) async fn list_volumes_by_server_source(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<ListVolumesByServerOutput>, Box<Error>> {
        path_id(BY_SERVER.id, "ServerID", id)?;
        let project = self.project(ctx, evidence).await?;
        self.read_inventory_source(
            ctx,
            BY_SERVER,
            &[&project, id],
            evidence,
            (
                &Options::with_sources(sources),
                self.session.bearer_source(),
            ),
            |raw, names| {
                decode_volumes_by_server(raw, names).map_err(|issue| BY_SERVER.decode_error(issue))
            },
        )
        .await
    }

    async fn read_inventory_source<T: Serialize + crate::wire::product::output::PublicOutput>(
        &self,
        ctx: &RequestContext,
        read: Read,
        path: &[&str],
        evidence: &mut Evidence,
        (options, bearer): (
            &Options<'_>,
            &dyn crate::wire::product::sender::BearerSource,
        ),
        from_wire: impl FnOnce(&RawValue, FieldNames) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let mut jitter = || self.session.retry_jitter();
        let (runtime, base) = self.prepare_read(ctx, read, (path, &[]), evidence, &mut jitter)?;
        let operation = read.operation(Reflection::Guard);
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            options,
            path,
            &[],
            RouteAuth::Bearer(bearer),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|failure| Box::new(failure.into_parts().0))?;
        reply.classify(
            operation.id,
            operation.success,
            (true, operation.sensitive, operation.retry),
            false,
        )?;
        let guarded = reply.decode_source(evidence, |body| {
            let text = crate::model::wire::go_json(body);
            let raw = serde_json::from_str(&text).map_err(|_| {
                Box::new(api(
                    read.id,
                    None,
                    "",
                    "response failed to decode; body withheld",
                ))
            })?;
            decode(
                &super::Document(Some(raw)),
                FieldNames::Canonical,
                |raw, names| Ok(from_wire(raw, names)),
            )
            .map_err(|issue| read.decode_error(issue))?
        })?;
        guarded.recheck(evidence)?;
        Ok(guarded)
    }
}

fn decode_volumes_by_server(
    raw: &RawValue,
    names: FieldNames,
) -> ShapeResult<ListVolumesByServerOutput> {
    let items = if raw.get().starts_with('[') {
        Vec::from_wire(raw, names)?
    } else if raw.get() == "null" {
        Vec::new()
    } else {
        let values = Object::parse(raw, names)?;
        let volumes = values.optional("volumes")?;
        let data = values.optional("data")?;
        let list_data = values.optional("listData")?;
        volumes.or(data).or(list_data).unwrap_or_default()
    };
    Ok(List { items })
}

fn volume_page(raw: &RawValue, names: FieldNames) -> ShapeResult<ListVolumesOutput> {
    paged(raw, names, "listData", "totalPage", "totalItem")
}

fn decode_volume_detail(
    raw: &RawValue,
    names: FieldNames,
    id: &str,
) -> ShapeResult<(Volume, bool)> {
    let raw = Object::parse(raw, names)?
        .get("data")?
        .ok_or(super::wire::ShapeIssue::Invalid)?;
    let volume = Volume::from_wire(raw, names)?;
    let fields = Object::parse(raw, names)?;
    let attachment_known = fields.entry("serverId")?.is_some()
        && volume.server_id.is_empty()
        && volume.server_id_list.as_ref().is_some_and(Vec::is_empty)
        && volume.server_name_list.as_ref().is_none_or(Vec::is_empty);
    if volume.uuid != id {
        return Err(super::wire::ShapeIssue::Invalid);
    }
    Ok((volume, attachment_known))
}

fn require_status(volume: &Volume) -> Result<(), Box<Error>> {
    if volume.status.trim().is_empty() {
        return Err(Box::new(
            api(
                VOLUME.id,
                Some(200),
                "InvalidResponse",
                "volume status is missing; body withheld",
            )
            .with_detail(UnexpectedStatus),
        ));
    }
    Ok(())
}

pub(super) fn paged<T: FromWire + Default>(
    raw: &RawValue,
    names: FieldNames,
    items: &str,
    total_page: &str,
    total_item: &str,
) -> ShapeResult<PagedList<T>> {
    let fields = Object::parse(raw, names)?;
    Ok(PagedList {
        items: fields.require(items)?,
        page: fields.require("page")?,
        page_size: fields.require("pageSize")?,
        total_page: fields.require(total_page)?,
        total_item: fields.require(total_item)?,
    })
}

pub(super) fn response_id(id: &str) -> bool {
    PathIds::WithUnderscore.allows(id)
}
