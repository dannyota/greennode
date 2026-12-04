use serde_json::value::RawValue;

use crate::config::session::AuthKind;
use crate::endpoint::{Base, vnetwork_regional_gateway};
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
};
use crate::{Error, ErrorClass, RequestContext};

use super::Client;
use super::endpoint_filters::{Filter, FilterField};
use super::endpoint_quote::{OP, QuoteCreateEndpointInput, fields, local_error};
use super::endpoint_quote_scan::Scan;
use super::inventory::Selection;
use super::nat_catalog::reflects;
use super::wire::{Fields, PAGING, Read, SelectedId, Style, bind_source};

const PROJECTS: Read = Read::new(OP, "v1/projects", Style::EndpointQuote);
const REGIONS: Read = PROJECTS.at("vnetwork/v1/regions", Style::EndpointQuote);
const ZONES: Read = PROJECTS.at("vnetwork/v1/{}/{}/endpoints/zones", Style::EndpointQuote);
const CATEGORIES: Read = PROJECTS.at(
    "vnetwork/v1/{}/{}/endpoints/categories",
    Style::EndpointQuote,
);
const SERVICES: Read = PROJECTS.at(
    "vnetwork/v1/{}/{}/endpoints/{}/services",
    Style::EndpointQuote,
);
const PACKAGES: Read = PROJECTS.at(
    "vnetwork/v1/{}/{}/endpoints/{}/packages",
    Style::EndpointQuote,
);
const VPCS: Read = PROJECTS.at("vnetwork/v1/{}/{}/endpoints/vpcs", Style::EndpointQuote);
const SUBNETS: Read = PROJECTS.at(
    "vnetwork/v1/{}/{}/endpoints/vpcs/{}/subnets",
    Style::EndpointQuote,
);
const ORIGIN: &str = "https://hcm-3-vnetwork.console.greennode.ai";
const OTHER_ORIGIN: &str = "https://han-1-vnetwork.console.greennode.ai";

pub(super) struct EndpointQuote<'a> {
    pub(super) client: &'a Client,
    pub(super) operation: &'static str,
    pub(super) ctx: &'a RequestContext,
    pub(super) evidence: &'a mut Evidence,
    pub(super) base: Base,
    pub(super) project: String,
    pub(super) zone: String,
    pub(super) sources: SourceSet,
}

pub(super) struct Offer {
    pub(super) category: String,
    pub(super) service: String,
    pub(super) package: String,
    pub(super) package_name: String,
    pub(super) zone: String,
    pub(super) service_name: String,
    pub(super) package_sources: SourceSet,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl<'a> EndpointQuote<'a> {
    pub(super) async fn new(
        client: &'a Client,
        ctx: &'a RequestContext,
        evidence: &'a mut Evidence,
        operation: &'static str,
    ) -> Result<Self, Error> {
        let write = operation != OP;
        let session = &client.session;
        let endpoints = session.endpoints();
        let defaults = session.default_endpoints();
        let vserver = endpoints.vserver.as_ref();
        let vnetwork = endpoints.vnetwork.as_ref();
        let is_default = |current: Option<&Base>, default: Option<&Base>| {
            current.zip(default).is_some_and(|(current, default)| {
                current.configured_url() == default.configured_url()
            })
        };
        let trusted_fixture = {
            #[cfg(any(test, feature = "test-support"))]
            {
                use crate::testing::Product;
                let fixture = |product| {
                    if write {
                        session.is_write_fixture(product)
                    } else {
                        #[cfg(test)]
                        if session.is_write_fixture(product) {
                            return true;
                        }
                        session.has_product_fixture(product)
                    }
                };
                fixture(Product::Vserver) && fixture(Product::Vnetwork)
            }
            #[cfg(not(any(test, feature = "test-support")))]
            {
                let _ = write;
                false
            }
        };
        let refused = || {
            local_error(
                ErrorClass::InvalidConfig,
                " requires hcm-3, SDK IAM-user login, and default endpoints",
            )
        };
        if client.region != "hcm-3"
            || !(trusted_fixture
                || (session.auth_kind() == AuthKind::IamUser
                    && session.uses_default_auth_endpoints()
                    && is_default(vserver, defaults.vserver.as_ref())
                    && is_default(vnetwork, defaults.vnetwork.as_ref())
                    && vnetwork.is_some_and(|base| !base.is_explicit_override())))
        {
            return Err(refused());
        }
        let vserver = vserver.ok_or_else(refused)?;
        let base = if trusted_fixture {
            Base::parse(vnetwork.ok_or_else(refused)?.configured_url()).ok()
        } else {
            vnetwork_regional_gateway("hcm-3")
        }
        .ok_or_else(refused)?;
        let configured = session.configured_project_id();
        if configured.is_some_and(|id| evidence.id_reflects(id)) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let projects = Read {
            id: operation,
            ..PROJECTS
        };
        let regions = Read {
            id: operation,
            ..REGIONS
        };
        let project = read_scope_id(
            client,
            ctx,
            vserver,
            projects,
            evidence,
            |text, evidence| project(text, configured, evidence),
        )
        .await?;
        let mut sources = project.sources().map_err(|error| *error)?.clone();
        let project = project.into_checked(evidence).map_err(|error| *error)?.uuid;
        let zone = if write {
            let zone = read_scope_id(client, ctx, &base, regions, evidence, region).await?;
            sources.extend(zone.sources().map_err(|error| *error)?);
            zone.into_checked(evidence).map_err(|error| *error)?.uuid
        } else if let Some(cached) = client.endpoint_verified_zone.get() {
            let (zone, proof) = cached.get();
            sources.extend(&proof.sources(evidence).map_err(|error| *error)?);
            zone.uuid.clone()
        } else {
            let zone = read_scope_id(client, ctx, &base, regions, evidence, region).await?;
            let entry = std::sync::Arc::new(zone.into_cached().map_err(|error| *error)?);
            let published = client
                .endpoint_verified_zone
                .get_or_init(|| std::sync::Arc::clone(&entry));
            let (zone, proof) = entry.get();
            sources.extend(&proof.sources(evidence).map_err(|error| *error)?);
            if !std::sync::Arc::ptr_eq(published, &entry) {
                let (published_zone, published_proof) = published.get();
                if published_zone.uuid != zone.uuid {
                    return Err(REGIONS.invalid(evidence));
                }
                sources.extend(&published_proof.sources(evidence).map_err(|error| *error)?);
            }
            let _ = client.endpoint_zone.set(std::sync::Arc::clone(published));
            zone.uuid.clone()
        };
        if evidence.id_reflects(&project) || evidence.id_reflects(&zone) {
            return Err(PROJECTS.invalid(evidence));
        }
        Ok(Self {
            client,
            operation,
            ctx,
            evidence,
            base,
            project,
            zone,
            sources,
        })
    }

    pub(super) async fn offer(&mut self, input: &QuoteCreateEndpointInput) -> Result<Offer, Error> {
        let zone = default(&input.availability_zone_id, "HCM03-1C");
        let (zones, zone_sources) = self
            .scan(Scan::new(ZONES, &["uuid", "zoneType", "isEnabled"]))
            .await?;
        let found = one(&zones, "uuid", zone, "zone is not eligible exactly once")?;
        if !get::<bool>(found, "isEnabled")? || get::<String>(found, "zoneType")? != "AVAILABILITY"
        {
            return Err(refusal("zone is not eligible exactly once"));
        }
        let (categories, category_sources) = self
            .scan(Scan::new(CATEGORIES, &["uuid", "isDefault"]))
            .await?;
        let category = if input.category_id.is_empty() {
            let [row] = categories.as_slice() else {
                return Err(refusal("category is not offered exactly once"));
            };
            if !get::<bool>(row, "isDefault")? {
                return Err(refusal("category is not offered exactly once"));
            }
            get::<String>(row, "uuid")?
        } else {
            get::<String>(
                one(
                    &categories,
                    "uuid",
                    &input.category_id,
                    "category is not offered exactly once",
                )?,
                "uuid",
            )?
        };
        if !hex24(&category) {
            return Err(refusal("category is not offered exactly once"));
        }
        self.sources.extend(&zone_sources);
        self.sources.extend(&category_sources);
        let (services, service_sources) = self
            .scan(Scan {
                suffix: &[&category],
                query: &[("zoneUuid", zone)],
                ..Scan::new(SERVICES, &["uuid", "name", "endpointType"])
            })
            .await?;
        let service = one(
            &services,
            if input.service_id.is_empty() {
                "name"
            } else {
                "uuid"
            },
            default(&input.service_id, "vstorage.hcm03"),
            "service is not offered exactly once",
        )?;
        let service_name = get::<String>(service, "name")?;
        let service = if get::<String>(service, "endpointType")? == "Gateway"
            && !service_name.trim().is_empty()
        {
            get::<String>(service, "uuid")?
        } else {
            return Err(refusal("service is not offered exactly once"));
        };
        if !uuid(&service) {
            return Err(refusal("service is not offered exactly once"));
        }
        self.sources.extend(&service_sources);
        let (packages, package_sources) = self
            .scan(Scan {
                suffix: &[&service],
                ..Scan::new(PACKAGES, &["uuid", "name", "serviceName", "currencyUnit"])
            })
            .await?;
        let selection = one(
            &packages,
            if input.package_id.is_empty() {
                "name"
            } else {
                "uuid"
            },
            default(&input.package_id, "Standard"),
            "package is not offered exactly once",
        )?;
        let package = get::<String>(selection, "uuid")?;
        let package_name = get::<String>(selection, "name")?;
        if !uuid(&package)
            || package_name.trim().is_empty()
            || get::<String>(selection, "serviceName")? != service_name
            || get::<String>(selection, "currencyUnit")? != "VND"
        {
            return Err(refusal("package is not offered exactly once"));
        }
        one(
            &packages,
            "name",
            &package_name,
            "package is not offered exactly once",
        )?;
        Ok(Offer {
            category,
            service,
            package,
            package_name,
            zone: zone.into(),
            service_name,
            package_sources,
        })
    }

    pub(super) async fn check_placement(
        &mut self,
        input: &QuoteCreateEndpointInput,
        offer: &Offer,
    ) -> Result<(), Error> {
        let (vpcs, vpc_sources) = self
            .scan(Scan {
                require_paging: true,
                filters: &[
                    Filter::new(FilterField::Status, "ACTIVE"),
                    Filter::new(FilterField::EndpointServiceId, &offer.service),
                    Filter::new(FilterField::ZoneType, "AVAILABILITY"),
                ],
                ..Scan::new(VPCS, &["uuid", "status", "projectUuid", "regionUuid"])
            })
            .await?;
        for row in &vpcs {
            if !get::<String>(row, "uuid")?
                .strip_prefix("net-")
                .is_some_and(uuid)
            {
                return Err(VPCS.invalid(self.evidence));
            }
        }
        let vpc = find(&vpcs, &input.vpc_id).ok_or_else(|| {
            local_error(
                ErrorClass::NotFound,
                ": VPC is not eligible for the endpoint offer",
            )
        })?;
        if get::<String>(vpc, "status")? != "ACTIVE"
            || get::<String>(vpc, "projectUuid")? != self.project
            || get::<String>(vpc, "regionUuid")? != self.zone
        {
            return Err(refusal("VPC is not an active VPC of the selected scope"));
        }
        self.sources.extend(&vpc_sources);
        let (subnets, subnet_sources) = self
            .scan(Scan {
                suffix: &[&input.vpc_id],
                filters: &[
                    Filter::new(FilterField::IsEndpointUsable, "true"),
                    Filter::new(FilterField::ZoneUuid, &offer.zone),
                ],
                ..Scan::new(SUBNETS, &["uuid", "status", "vpcUuid", "zone"])
            })
            .await?;
        for row in &subnets {
            if !get::<String>(row, "uuid")?
                .strip_prefix("sub-")
                .is_some_and(uuid)
            {
                return Err(SUBNETS.invalid(self.evidence));
            }
        }
        let subnet = find(&subnets, &input.subnet_id).ok_or_else(|| {
            local_error(
                ErrorClass::NotFound,
                ": subnet is not eligible for the endpoint offer",
            )
        })?;
        let zone: Fields<'_> = get(subnet, "zone")?;
        if get::<String>(subnet, "status")? != "ACTIVE"
            || get::<String>(subnet, "vpcUuid")? != input.vpc_id
            || zone
                .required::<String>("uuid")
                .map_err(|()| SUBNETS.invalid(self.evidence))?
                != offer.zone
        {
            return Err(refusal(
                "subnet is not an active subnet of the VPC in the zone",
            ));
        }
        self.sources.extend(&subnet_sources);
        Ok(())
    }

    pub(super) async fn endpoint_inventory(
        &mut self,
        create: bool,
    ) -> Result<(Vec<Box<RawValue>>, SourceSet), Error> {
        self.scan(Scan {
            require_paging: true,
            delete_projection: !create,
            ..Scan::new(
                Read::new(
                    self.operation,
                    "vnetwork/v1/{}/{}/endpoints",
                    Style::EndpointQuote,
                ),
                &[],
            )
        })
        .await
    }
}

pub(super) fn endpoint_envelope<'a>(text: &'a str, evidence: &Evidence) -> Result<Fields<'a>, ()> {
    if !evidence.guards_reads() && reflects(text, evidence) {
        return Err(());
    }
    let fields = Fields::decode(text)?;
    if !fields.required::<bool>("success")? {
        return Err(());
    }
    for field in ["code", "page", "size", "total", "totalPage"] {
        fields.raw(field)?;
    }
    Ok(fields)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
async fn read_scope_id(
    client: &Client,
    ctx: &RequestContext,
    base: &Base,
    read: Read,
    evidence: &mut Evidence,
    select: impl FnOnce(&str, &Evidence) -> Result<String, Error>,
) -> Result<Guarded<SelectedId>, Error> {
    let reply = client
        .read_response(
            ctx,
            base,
            read,
            Selection::path(&[], &SourceSet::default()),
            evidence,
        )
        .await?;
    bind_source(
        &reply,
        evidence,
        || read.invalid(evidence),
        |body| select(&go_json(body), evidence).map(|uuid| SelectedId { uuid }),
    )
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn project(text: &str, configured: Option<&str>, evidence: &Evidence) -> Result<String, Error> {
    let invalid = || PROJECTS.invalid(evidence);
    if reflects(text, evidence) {
        return Err(invalid());
    }
    let fields = Fields::decode(text).map_err(|()| invalid())?;
    if fields.has_any(PAGING) {
        return Err(invalid());
    }
    let rows: Vec<Fields<'_>> = fields.required("projects").map_err(|()| invalid())?;
    let mut selected = None;
    for row in rows {
        let id: String = row
            .optional("projectId")
            .map_err(|()| invalid())?
            .unwrap_or_default();
        let region: String = row
            .optional("region")
            .map_err(|()| invalid())?
            .unwrap_or_default();
        if (!region.is_empty() && region != "hcm-3") || configured.is_some_and(|value| value != id)
        {
            continue;
        }
        if !id.strip_prefix("pro-").is_some_and(uuid) || evidence.id_reflects(&id) {
            return Err(invalid());
        }
        if selected.replace(id).is_some() {
            return Err(Error::new(ErrorClass::ProjectAmbiguous));
        }
    }
    selected.ok_or_else(|| Error::new(ErrorClass::ProjectNotFound))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn region(text: &str, evidence: &Evidence) -> Result<String, Error> {
    let invalid = || REGIONS.invalid(evidence);
    let fields = endpoint_envelope(text, evidence).map_err(|()| invalid())?;
    let rows: Vec<Fields<'_>> = fields.required("data").map_err(|()| invalid())?;
    let mut selected = None;
    for row in rows {
        let dashboard: String = row
            .optional::<Option<_>>("vnetworkDashboard")
            .map_err(|()| invalid())?
            .flatten()
            .unwrap_or_default();
        let gateway: String = row
            .optional::<Option<_>>("gatewayUrl")
            .map_err(|()| invalid())?
            .flatten()
            .unwrap_or_default();
        let matches = |origin| {
            dashboard.trim_end_matches('/') == origin
                || gateway
                    .trim_end_matches('/')
                    .strip_suffix("/vnetwork-gateway")
                    == Some(origin)
        };
        if !matches(ORIGIN) {
            continue;
        }
        if matches(OTHER_ORIGIN) {
            return Err(local_error(
                ErrorClass::InvalidConfig,
                ": conflicting region mapping",
            ));
        }
        let id: String = row.required("uuid").map_err(|()| invalid())?;
        if !hex24(&id) || evidence.id_reflects(&id) {
            return Err(invalid());
        }
        if selected.replace(id).is_some() {
            return Err(local_error(
                ErrorClass::InvalidConfig,
                ": no unique region mapping",
            ));
        }
    }
    selected.ok_or_else(|| local_error(ErrorClass::InvalidConfig, ": no unique region mapping"))
}

pub(super) fn hex24(value: &str) -> bool {
    value.len() == 24 && value.bytes().all(lower_hex)
}

pub(super) fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                lower_hex(byte)
            }
        })
}

fn lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
}

fn default<'a>(value: &'a str, default: &'a str) -> &'a str {
    if value.is_empty() { default } else { value }
}

fn refusal(reason: &str) -> Error {
    local_error(ErrorClass::InvalidInput, &format!(": {reason}"))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn get<'a, T: serde::Deserialize<'a>>(raw: &'a RawValue, name: &str) -> Result<T, Error> {
    fields(raw)
        .and_then(|row| row.required(name))
        .map_err(|()| PROJECTS.invalid(&Evidence::new()))
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
fn one<'a>(
    rows: &'a [Box<RawValue>],
    field: &str,
    value: &str,
    reason: &str,
) -> Result<&'a RawValue, Error> {
    let mut selected = None;
    for row in rows {
        if get::<String>(row, field)? == value && selected.replace(row.as_ref()).is_some() {
            return Err(refusal(reason));
        }
    }
    selected.ok_or_else(|| refusal(reason))
}

fn find<'a>(rows: &'a [Box<RawValue>], id: &str) -> Option<&'a RawValue> {
    rows.iter()
        .find(|raw| get::<String>(raw, "uuid").is_ok_and(|uuid| uuid == id))
        .map(Box::as_ref)
}
