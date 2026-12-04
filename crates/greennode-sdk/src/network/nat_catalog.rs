use crate::endpoint::Base;
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    options::{Options, PathIds},
    sender::Response,
};
use crate::{Error, ErrorClass, Failure, List, PagedList, RequestContext};

use super::inventory::{Selection, screen};
use super::nat::failure;
pub(super) use super::nat_catalog_decode::{
    catalog_data, catalog_invalid, check_nulls, decode_guard_instances, decode_rows, numeric_code,
    reflects,
};
use super::nat_catalog_decode::{decode_instances, require_nonnull};
use super::wire::{Read, Style, bind_source, use_selected_id};
use super::{Client, NatAvailabilityZone, NatInstance, NatPackageOffer};

pub(super) const INSTANCES: Read = Read::new(
    "network.ListNATInstances",
    "vnetwork/v1/{}/{}/nats",
    Style::NatList,
);
const ZONES: Read = Read::new(
    "network.ListNATZones",
    "vnetwork/v1/{}/{}/nats/zones",
    Style::NatCatalog,
);
const PACKAGES: Read = Read::new(
    "network.ListNATPackages",
    "vnetwork/v1/{}/{}/nats/nat-package",
    Style::NatCatalog,
);

/// Selects one page of Public NAT inventory.
#[derive(Clone, Default)]
pub struct ListNatInstancesInput {
    /// Regional zone identifier. An empty value discovers the zone.
    pub zone_id: String,
    /// One-based page. Zero selects page one.
    pub page: i64,
    /// Page size. Zero selects ten.
    pub size: i64,
}

crate::error::debug_record!(ListNatInstancesInput {
    zone_id,
    page,
    size
});

/// Inventory rows and pagination for one Public NAT page.
pub type ListNatInstancesOutput = PagedList<NatInstance>;

/// Selects the regional Public NAT availability-zone catalog.
#[derive(Clone, Default)]
pub struct ListNatZonesInput {
    /// Regional zone identifier. An empty value discovers the zone.
    pub zone_id: String,
}

crate::error::debug_record!(ListNatZonesInput { zone_id });

/// Public NAT availability-zone catalog rows.
pub type ListNatZonesOutput = List<NatAvailabilityZone>;

/// Selects the Public NAT package catalog for one availability zone.
#[derive(Clone)]
pub struct ListNatPackagesInput {
    /// Regional zone identifier. An empty value discovers the zone.
    pub zone_id: String,
    /// Availability-zone identifier.
    pub availability_zone_id: String,
}

crate::error::debug_record!(ListNatPackagesInput {
    zone_id,
    availability_zone_id
});

impl ListNatPackagesInput {
    /// Selects a package catalog by availability-zone identifier.
    pub fn new(availability_zone_id: impl Into<String>) -> Self {
        Self {
            zone_id: String::new(),
            availability_zone_id: availability_zone_id.into(),
        }
    }
}

/// Public NAT package catalog rows.
pub type ListNatPackagesOutput = List<NatPackageOffer>;

pub(super) struct NatScope {
    pub(super) sources: SourceSet,
    pub(super) base: Base,
    pub(super) project: String,
    pub(super) zone: String,
}

pub(super) fn params(page: i64, size: i64) -> String {
    format!(r#"{{"search":[],"sort":{{}},"page":{page},"size":{size}}}"#)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl Client {
    /// Reads one page of Public NAT instances.
    pub async fn list_nat_instances(
        &self,
        ctx: &RequestContext,
        input: ListNatInstancesInput,
    ) -> Result<ListNatInstancesOutput, Failure<ListNatInstancesOutput>> {
        crate::wire::product::exit::finish!("network.ListNATInstances", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListNatInstancesInput; zone_id, page, size);
            let mut evidence = self.request_evidence(ctx).map_err(failure)?;
            INSTANCES
                .nat_catalog_zone(&input.zone_id, &evidence)
                .map_err(failure)?;
            if input.page < 0 || input.size < 0 {
                return Err(failure(
                    INSTANCES.nat_input_error("requires nonnegative Page and Size", &evidence),
                ));
            }
            let scope = self
                .nat_scope(ctx, INSTANCES, input.zone_id, &mut evidence, true)
                .await
                .map_err(failure)?;
            let params = params(
                input.page.max(1),
                if input.size == 0 { 10 } else { input.size },
            );
            self.nat_catalog_request(
                ctx,
                INSTANCES,
                &scope,
                &[("params", &params)],
                &mut evidence,
                |body, evidence| decode_instances(&go_json(body), evidence),
            )
            .await
            .map_err(failure)
        })
    }

    /// Lists the Public NAT availability-zone catalog.
    pub async fn list_nat_zones(
        &self,
        ctx: &RequestContext,
        input: ListNatZonesInput,
    ) -> Result<ListNatZonesOutput, Failure<ListNatZonesOutput>> {
        crate::wire::product::exit::finish!("network.ListNATZones", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListNatZonesInput; zone_id);
            let mut evidence = self.request_evidence(ctx).map_err(failure)?;
            ZONES
                .nat_catalog_zone(&input.zone_id, &evidence)
                .map_err(failure)?;
            let scope = self
                .nat_scope(ctx, ZONES, input.zone_id, &mut evidence, false)
                .await
                .map_err(failure)?;
            let items = self
                .nat_zones(ctx, ZONES.id, &scope, &mut evidence)
                .await
                .map_err(failure)?;
            let items = items
                .into_checked(&evidence)
                .map_err(|error| failure(*error))?;
            Ok(List { items })
        })
    }

    /// Lists Public NAT packages for the selected availability zone.
    pub async fn list_nat_packages(
        &self,
        ctx: &RequestContext,
        input: ListNatPackagesInput,
    ) -> Result<ListNatPackagesOutput, Failure<ListNatPackagesOutput>> {
        crate::wire::product::exit::finish!("network.ListNATPackages", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; zone_id, availability_zone_id);
            let mut evidence = self.request_evidence(ctx).map_err(failure)?;
            if input.availability_zone_id.is_empty() {
                return Err(failure(
                    PACKAGES.nat_input_error("requires AvailabilityZoneID", &evidence),
                ));
            }
            PACKAGES
                .nat_path("AvailabilityZoneID", &input.availability_zone_id, &evidence)
                .map_err(failure)?;
            if evidence.id_reflects(&input.availability_zone_id) {
                return Err(failure(Error::new(ErrorClass::InvalidInput)));
            }
            PACKAGES
                .nat_catalog_zone(&input.zone_id, &evidence)
                .map_err(failure)?;
            let scope = self
                .nat_scope(ctx, PACKAGES, input.zone_id, &mut evidence, false)
                .await
                .map_err(failure)?;
            let items = self
                .nat_packages(
                    ctx,
                    PACKAGES.id,
                    &scope,
                    &input.availability_zone_id,
                    &mut evidence,
                )
                .await
                .map_err(failure)?;
            let items = items
                .into_checked(&evidence)
                .map_err(|error| failure(*error))?;
            Ok(List { items })
        })
    }

    pub(super) async fn nat_scope(
        &self,
        ctx: &RequestContext,
        read: Read,
        mut zone: String,
        evidence: &mut Evidence,
        use_shared_project: bool,
    ) -> Result<NatScope, Error> {
        let configured = self
            .session
            .project_id_context(ctx)
            .await
            .map_err(|error| *error)?;
        if let Some(project) = &configured {
            read.nat_path("ProjectID", project, evidence)?;
            if evidence.id_reflects(project) {
                return Err(Error::new(ErrorClass::InvalidInput));
            }
        }
        let base = self.nat_base(evidence)?;
        let mut sources = SourceSet::default();
        let project = match configured {
            Some(project) => project,
            None if use_shared_project => self
                .session
                .require_project_id_with_evidence(ctx, evidence)
                .await
                .map_err(|error| {
                    screen(
                        super::wire::shared_nat_project_error(*error, &self.region, evidence),
                        evidence,
                    )
                })?,
            None => {
                let vserver = self
                    .session
                    .endpoints()
                    .vserver
                    .as_ref()
                    .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
                let selected = self
                    .discover_project(
                        ctx,
                        vserver,
                        read.at("v1/projects", Style::NatCatalogProject),
                        evidence,
                    )
                    .await
                    .map_err(|error| read.nat_safe_error(error, evidence))?;
                use_selected_id(selected, &mut sources, evidence)?
            }
        };
        read.nat_path("ProjectID", &project, evidence)?;
        if zone.is_empty() {
            let selected = self
                .nat_zone(ctx, &base, Style::NatCatalogRegion, evidence)
                .await
                .map_err(|error| {
                    if use_shared_project {
                        error
                    } else {
                        read.nat_safe_error(error, evidence)
                    }
                })?;
            zone = use_selected_id(selected, &mut sources, evidence)?;
        }
        if evidence.id_reflects(&project) || evidence.id_reflects(&zone) {
            return Err(catalog_invalid(read, evidence));
        }
        Ok(NatScope {
            base,
            project,
            zone,
            sources,
        })
    }

    pub(super) async fn nat_catalog_request<T: serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: Read,
        scope: &NatScope,
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        decode: impl FnOnce(&[u8], &Evidence) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.read_query(
            ctx,
            &scope.base,
            read,
            Selection {
                path: &[&scope.zone, &scope.project],
                query,
                options: Options::with_sources(&scope.sources),
            },
            evidence,
            decode,
        )
        .await
    }

    pub(super) async fn nat_catalog_response(
        &self,
        ctx: &RequestContext,
        read: Read,
        scope: &NatScope,
        query: &[(&str, &str)],
        (sources, receipt_class): (&SourceSet, ReceiptClass),
        evidence: &mut Evidence,
    ) -> Result<Response, Error> {
        self.read_response(
            ctx,
            &scope.base,
            read,
            Selection {
                path: &[&scope.zone, &scope.project],
                query,
                options: Options {
                    receipt_class,
                    ..Options::with_sources(sources)
                },
            },
            evidence,
        )
        .await
    }

    pub(super) async fn nat_zones(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        scope: &NatScope,
        evidence: &mut Evidence,
    ) -> Result<Guarded<Vec<NatAvailabilityZone>>, Error> {
        let read = Read { id: op, ..ZONES };
        let params = params(1, 1000);
        let reply = self
            .nat_catalog_response(
                ctx,
                read,
                scope,
                &[("params", &params)],
                (&scope.sources, ReceiptClass::Ordinary),
                evidence,
            )
            .await?;
        bind_source(
            &reply,
            evidence,
            || catalog_invalid(read, evidence),
            |body| {
                let text = go_json(body);
                let invalid = || catalog_invalid(read, evidence);
                let raw = catalog_data(&text, 200, evidence).map_err(|()| invalid())?;
                decode_rows(
                    raw,
                    &["uuid", "zoneType", "isEnabled", "isDefault"],
                    |row, item: &NatAvailabilityZone| {
                        check_nulls(row, &["name", "description"])?;
                        if PathIds::WithUnderscore.allows(&item.uuid)
                            && !evidence.id_reflects(&item.uuid)
                            && !item.zone_type.is_empty()
                        {
                            Ok(())
                        } else {
                            Err(())
                        }
                    },
                    evidence,
                )
                .map_err(|()| invalid())
            },
        )
    }

    pub(super) async fn nat_packages(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        scope: &NatScope,
        az: &str,
        evidence: &mut Evidence,
    ) -> Result<Guarded<Vec<NatPackageOffer>>, Error> {
        let read = Read { id: op, ..PACKAGES };
        let params = params(1, 1000);
        let reply = self
            .nat_catalog_response(
                ctx,
                read,
                scope,
                &[("params", &params), ("zoneUuid", az)],
                (&scope.sources, ReceiptClass::Ordinary),
                evidence,
            )
            .await?;
        bind_source(
            &reply,
            evidence,
            || catalog_invalid(read, evidence),
            |body| {
                let text = go_json(body);
                let invalid = || catalog_invalid(read, evidence);
                let raw = catalog_data(&text, 200, evidence).map_err(|()| invalid())?;
                decode_rows(
                    raw,
                    &[
                        "uuid",
                        "billingSku",
                        "currencyUnit",
                        "isDefault",
                        "monthlyPrice",
                        "price",
                    ],
                    |row, item: &NatPackageOffer| {
                        check_nulls(
                            row,
                            &[
                                "name",
                                "packageId",
                                "resourceServiceId",
                                "serviceName",
                                "createdAt",
                            ],
                        )?;
                        require_nonnull(
                            &row.required("price")?,
                            &[
                                "optimumPrice",
                                "originalPrice",
                                "discountPrice",
                                "discountPercent",
                            ],
                        )?;
                        if PathIds::WithUnderscore.allows(&item.uuid)
                            && !evidence.id_reflects(&item.uuid)
                            && !item.billing_sku.is_empty()
                        {
                            Ok(())
                        } else {
                            Err(())
                        }
                    },
                    evidence,
                )
                .map_err(|()| invalid())
            },
        )
    }
}
