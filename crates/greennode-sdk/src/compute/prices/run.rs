use std::{collections::HashMap, sync::Arc};

use serde::Deserialize;

use crate::compute::quotes::path_id;
use crate::model::pricing::{DiscoveryMetadata, discovery_notes, note};
use crate::pricing::failure as pricing_failure;
use crate::quote::catalog::{self, Catalog, Image, VolumeType, Zone};
use crate::wire::product::guard::{Guarded, SourceSet};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::super::{
    Client, Flavor, failure,
    wire::{api, invalid_input},
};
use super::{
    FlavorPrice, FlavorPriceReference, ListFlavorPricesInput, ListFlavorPricesOutput,
    catalog::stops,
};

const OP: &str = "compute.ListFlavorPrices";
mod quotes;

pub(super) struct Run<'a> {
    pub(super) catalog: Catalog<'a>,
    pub(super) input: &'a ListFlavorPricesInput,
    pub(super) output: ListFlavorPricesOutput,
    pub(super) identities: HashMap<(String, String), Flavor>,
    pub(super) tuples: HashMap<String, Flavor>,
    pub(super) row_sources: Vec<Arc<SourceSet>>,
    pub(super) stopped: bool,
    errors: Vec<Error>,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Quotes the monthly instance component of each matching reference server.
    pub async fn list_flavor_prices(
        &self,
        ctx: &RequestContext,
        input: ListFlavorPricesInput,
    ) -> Result<ListFlavorPricesOutput, Failure<ListFlavorPricesOutput>> {
        crate::wire::product::exit::finish!("compute.ListFlavorPrices", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListFlavorPricesInput; zone_id, root_disk_type_id, family, platform, name, min_ram, max_ram, include_non_public, available_only, max_requests, allow_partial);
            validate(&input).map_err(|error| failure(*error))?;
            let mut run = Run {
                catalog: Catalog::new(&self.session, ctx, input.max_requests),
                input: &input,
                output: ListFlavorPricesOutput {
                    items: Vec::new(),
                    metadata: DiscoveryMetadata {
                        region: self.region.clone(),
                        complete: true,
                        requests: 0,
                        quoted_at: self.session.clock().utc_now(),
                        failures: Vec::new(),
                        notes: discovery_notes()
                            .into_iter()
                            .filter(|note| {
                                !matches!(
                                    note.scope.as_str(),
                                    "storage" | "object-storage" | "network"
                                )
                            })
                            .collect(),
                        excluded_groups: None,
                    },
                },
                identities: HashMap::new(),
                tuples: HashMap::new(),
                row_sources: Vec::new(),
                stopped: false,
                errors: Vec::new(),
            };
            run.note("visibility", "compute", "Console-family scope excludes custom, partner, and legacy catalogs unless requested. Catalog visibility establishes no sale eligibility.");
            run.note("reference-component", "compute", "Each price is the instance component of its recorded reference configuration. The root disk and other excluded costs are not included.");
            if let Err(error) = run.discover().await {
                return Err(failure(pricing_failure::screen(
                    *error,
                    &run.catalog.evidence,
                )));
            }
            run.finish()
        })
    }
}

fn validate(input: &ListFlavorPricesInput) -> Result<(), Box<Error>> {
    if input.min_ram < 0
        || input.max_ram < 0
        || (input.max_ram > 0 && input.min_ram > input.max_ram)
    {
        return Err(Box::new(invalid_input("invalid raw RAM bounds")));
    }
    if !(0..=2000).contains(&input.max_requests) {
        return Err(Box::new(invalid_input(
            "MaxRequests must be between 1 and 2000",
        )));
    }
    for (name, value) in [
        ("ZoneID", &input.zone_id),
        ("Family", &input.family),
        ("Platform", &input.platform),
        ("RootDiskTypeID", &input.root_disk_type_id),
    ] {
        if !value.is_empty() {
            path_id(OP, name, value)?;
        }
    }
    Ok(())
}

impl Run<'_> {
    async fn discover(&mut self) -> Result<(), Box<Error>> {
        let project = self.catalog.project().await?;
        let inventory = self.catalog.zones_source(&project, catalog::ZONES).await?;
        let zone_sources = inventory.sources()?;
        let selected = &self.input.zone_id;
        let zones: Vec<_> = inventory
            .recheck(&self.catalog.evidence)?
            .iter()
            .filter(|zone| selected.is_empty() || zone.id == *selected)
            .collect();
        if !selected.is_empty() && zones.is_empty() {
            return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
        }
        let empty = SourceSet::default();
        let selected_zone_sources = if selected.is_empty() {
            &empty
        } else {
            zone_sources
        };
        let platforms = self.platforms(&project, selected_zone_sources).await?;
        for zone in &zones {
            if selected.is_empty() && zone.enabled == Some(false) {
                self.note(
                    "inapplicable",
                    &zone.id,
                    "The zone is disabled; discovery retains its catalog rows without quotes.",
                );
            }
            if let Err(error) = self.console(&project, zone, zone_sources, &platforms).await {
                self.record(OP, &zone.id, error)?;
            }
            if self.stopped {
                return Ok(());
            }
        }
        if self.input.include_non_public
            && let Err(error) = self
                .non_public(&project, &zones, zone_sources, selected_zone_sources)
                .await
        {
            self.record(OP, "non-public", error)?;
        }
        if self.stopped {
            return Ok(());
        }
        if self.output.items.is_empty() && self.errors.is_empty() {
            self.note(
                "unmatched-scope",
                "compute",
                "No supported flavor matches the requested catalog scope and exact filters.",
            );
        }
        let custom = &self.input.root_disk_type_id;
        let eligible = self
            .output
            .items
            .iter()
            .zip(&self.row_sources)
            .find(|(row, _)| row.price.status != "inapplicable")
            .map(|(_, sources)| sources.as_ref());
        let has_rows = eligible.is_some();
        let mut reference_sources = eligible.cloned().unwrap_or_default();
        if !has_rows && custom.is_empty() {
            return Ok(());
        }
        reference_sources.extend(selected_zone_sources);
        let mut disks = match self
            .catalog
            .volume_catalog_source(&project, &reference_sources)
            .await
        {
            Ok(disks) => disks,
            Err(error) => {
                self.record(catalog::TYPES, "reference-disks", error)?;
                return Ok(());
            }
        };
        if !custom.is_empty() {
            disks = disks.try_map(&self.catalog.evidence, |mut rows| {
                rows.retain(|disk| disk.quote_id() == custom);
                if rows.is_empty() {
                    return Err(Box::new(invalid_input("unknown RootDiskTypeID")));
                }
                Ok(rows)
            })?;
        }
        if !has_rows {
            return Ok(());
        }
        let mut image_lookup_sources = reference_sources.clone();
        image_lookup_sources.extend(zone_sources);
        let mut image_sources = HashMap::new();
        for zone in zones {
            if selected.is_empty() && zone.enabled == Some(false) {
                continue;
            }
            if let Some(sources) = self
                .references(&project, zone, &image_lookup_sources, &disks)
                .await?
            {
                image_sources.insert(zone.id.as_str(), sources);
            }
            if self.stopped {
                return Ok(());
            }
        }
        reference_sources.extend(disks.sources()?);
        self.quotes(&reference_sources, &image_sources).await
    }

    async fn references(
        &mut self,
        project: &str,
        zone: &Zone,
        sources: &SourceSet,
        disk_inventory: &Guarded<Vec<VolumeType>>,
    ) -> Result<Option<SourceSet>, Box<Error>> {
        let custom = !self.input.root_disk_type_id.is_empty();
        let mut lookup_sources = sources.clone();
        if custom {
            lookup_sources.extend(disk_inventory.sources()?);
        }
        let images = match self
            .catalog
            .images_source(project, &zone.id, &lookup_sources)
            .await
        {
            Ok(images) => images,
            Err(error) => {
                self.record(catalog::IMAGES, &zone.id, error)?;
                return Ok(None);
            }
        };
        let (disks, image_rows) =
            match disk_inventory
                .recheck(&self.catalog.evidence)
                .and_then(|disks| {
                    images
                        .recheck(&self.catalog.evidence)
                        .map(|images| (disks, images))
                }) {
                Ok(rows) => rows,
                Err(error) => {
                    self.record(catalog::IMAGES, &zone.id, error)?;
                    return Ok(None);
                }
            };
        for index in 0..self.output.items.len() {
            let row = &mut self.output.items[index];
            if row.zone_id != zone.id {
                continue;
            }
            let selected = reference(&row.flavor, image_rows, disks, custom, || {
                self.catalog.preflight(0)
            });
            let selected = selected.and_then(|selection| {
                if let Reference::Found(candidate) = &selection {
                    self.catalog
                        .rows_with_bytes(0, candidate.retained_bytes())?;
                }
                Ok(selection)
            });
            match selected {
                Ok(Reference::Found(candidate)) => row.reference = Some(candidate.into_owned()),
                Ok(Reference::Unavailable) => {
                    let key = row.key();
                    let message = if custom {
                        "No supported unlicensed Ubuntu image and bounded root disk pair is available."
                    } else {
                        "No supported unlicensed Ubuntu image and bounded 3000 IOPS root pair is available."
                    };
                    self.note("reference-unavailable", &key, message);
                }
                Ok(Reference::OutsideBounds) => {
                    row.price.status = "inapplicable".into();
                    let key = row.key();
                    self.note(
                        "inapplicable",
                        &key,
                        "The reference root disk size exceeds the selected type's maximum.",
                    );
                }
                Err(error) => {
                    let key = row.key();
                    self.record(OP, &key, error)?;
                    return Ok(None);
                }
            }
        }
        Ok(Some(images.sources()?.clone()))
    }

    pub(super) fn note(&mut self, topic: &str, scope: &str, text: &str) {
        self.output
            .metadata
            .notes
            .push(note(topic, scope, text, "", "observed"));
    }

    pub(super) fn record(
        &mut self,
        operation: &'static str,
        key: &str,
        error: Box<Error>,
    ) -> Result<(), Box<Error>> {
        if !self.input.allow_partial {
            return Err(error);
        }
        self.record_metadata(operation, key, &error);
        self.stopped = stops(&error);
        self.errors.push(*error);
        Ok(())
    }

    fn record_metadata(&mut self, operation: &'static str, key: &str, error: &Error) {
        self.output.metadata.complete = false;
        self.output.metadata.failures.push(pricing_failure::row(
            operation,
            key,
            error,
            pricing_failure::CodePolicy::Catalog,
        ));
    }

    #[expect(
        clippy::result_large_err,
        reason = "The public API returns Failure by value"
    )]
    fn finish(mut self) -> Result<ListFlavorPricesOutput, Failure<ListFlavorPricesOutput>> {
        if self.output.items.is_empty() && !self.errors.is_empty() {
            let error = self.errors.remove(0);
            return Err(failure(pricing_failure::screen(
                error,
                &self.catalog.evidence,
            )));
        }
        self.output
            .items
            .sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        self.output.metadata.requests = i64::try_from(self.catalog.requests()).unwrap_or(i64::MAX);
        self.output.metadata.quoted_at = self.catalog.session.clock().utc_now();
        let evidence = &self.catalog.evidence;
        pricing_failure::screen_rows(&mut self.output.metadata.failures, evidence);
        if !evidence.can_retain_partial()
            || serde_json::to_value(&self.output)
                .map_or(true, |value| evidence.output_reflects(&value))
            || self
                .output
                .items
                .iter()
                .flat_map(|row| [row.price.monthly_price, row.price_per_ram_unit])
                .flatten()
                .any(|amount| evidence.reflects_fixed_two(amount))
        {
            return Err(failure(api(
                OP,
                Some(200),
                "InvalidResponse",
                "invalid discovery response; body withheld",
                evidence,
            )));
        }
        if self.errors.is_empty() {
            return Ok(self.output);
        }
        let error = pricing_failure::incomplete(
            self.errors
                .into_iter()
                .map(|error| pricing_failure::screen(error, evidence)),
        );
        Err(Failure::new(
            error,
            Some(self.output),
            WriteDispatch::NotAWrite,
        ))
    }
}

impl FlavorPrice {
    pub(super) fn key(&self) -> String {
        format!(
            "{}/{}/{}/{}/{}",
            self.zone_id,
            self.flavor.flavor_zone_id,
            self.flavor.flavor_id,
            self.family,
            self.platform
        )
    }

    pub(super) fn sort_key(&self) -> (&str, &str, &str, i64, i64, &str) {
        (
            &self.zone_id,
            &self.family,
            &self.platform,
            self.flavor.memory,
            self.flavor.cpu,
            &self.flavor.flavor_id,
        )
    }
}

#[derive(Deserialize)]
struct ImageSupport {
    #[serde(rename = "imageTypeSupport")]
    image_types: Vec<String>,
}

enum Reference<'a> {
    Found(ReferenceCandidate<'a>),
    Unavailable,
    OutsideBounds,
}

struct ReferenceCandidate<'a> {
    image: &'a Image,
    disk_type_id: &'a str,
    size: i64,
}

impl ReferenceCandidate<'_> {
    fn sort_key(&self) -> (i64, &str, &str, &str) {
        (
            self.size,
            &self.image.image_version,
            &self.image.id,
            self.disk_type_id,
        )
    }

    fn retained_bytes(&self) -> usize {
        [
            self.image.id.len(),
            self.image.image_type.len(),
            self.image.image_version.len(),
            self.disk_type_id.len(),
        ]
        .into_iter()
        .fold(0, usize::saturating_add)
    }

    fn into_owned(self) -> FlavorPriceReference {
        FlavorPriceReference {
            image_id: self.image.id.clone(),
            image_type: self.image.image_type.clone(),
            image_version: self.image.image_version.clone(),
            root_disk_type_id: self.disk_type_id.into(),
            root_disk_size_gb: self.size,
        }
    }
}

fn reference<'a>(
    flavor: &Flavor,
    images: &'a [Image],
    disks: &'a [VolumeType],
    custom: bool,
    mut check: impl FnMut() -> Result<(), Box<Error>>,
) -> Result<Reference<'a>, Box<Error>> {
    check()?;
    let Ok(support) = serde_json::from_str::<ImageSupport>(&flavor.metadata) else {
        return Ok(Reference::Unavailable);
    };
    if support.image_types.iter().any(String::is_empty) {
        return Ok(Reference::Unavailable);
    }
    let mut best: Option<ReferenceCandidate<'_>> = None;
    let mut out_of_bounds = false;
    for image in images {
        check()?;
        if !support.image_types.contains(&image.image_type)
            || !image.unlicensed_ubuntu()
            || !image
                .minimum_cpu()
                .is_some_and(|cpu| (0..=flavor.cpu).contains(&cpu))
            || !image
                .minimum_memory()
                .is_some_and(|memory| (0..=flavor.memory).contains(&memory))
        {
            continue;
        }
        let Some(minimum) = image.root_minimum() else {
            continue;
        };
        for disk in disks {
            check()?;
            if !custom && disk.iops != 3000 {
                continue;
            }
            let size = minimum.max(disk.min_size);
            if size > disk.max_size {
                out_of_bounds = true;
                continue;
            }
            let candidate = ReferenceCandidate {
                image,
                disk_type_id: disk.quote_id(),
                size,
            };
            if best
                .as_ref()
                .is_none_or(|best| candidate.sort_key() < best.sort_key())
            {
                best = Some(candidate);
            }
        }
    }
    check()?;
    Ok(match best {
        Some(reference) => Reference::Found(reference),
        None if custom && out_of_bounds => Reference::OutsideBounds,
        None => Reference::Unavailable,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reference_checks_context_inside_the_disk_loop() {
        let image = serde_json::from_str(r#"{"id":"image-1","imageType":"ubuntu","imageVersion":"1","licence":false,"packageLimit":{"cpu":1,"memory":1,"diskSize":10}}"#).unwrap();
        let flavor = super::Flavor {
            cpu: 2,
            memory: 4,
            metadata: r#"{"imageTypeSupport":["ubuntu"]}"#.into(),
            ..Default::default()
        };
        let disks = vec![
            super::VolumeType {
                id: "disk-1".into(),
                min_size: 10,
                max_size: 20,
                iops: 3000,
                ..Default::default()
            };
            4
        ];
        let mut checks = 0;
        let images = [image];
        let result = super::reference(&flavor, &images, &disks, false, || {
            checks += 1;
            if checks < 3 {
                Ok(())
            } else {
                Err(Box::new(crate::Error::new(crate::ErrorClass::Cancelled)))
            }
        });
        assert!(matches!(result, Err(error) if error.has_class(crate::ErrorClass::Cancelled)));
    }

    #[tokio::test]
    async fn flavor_price_failure_retains_the_private_status_and_code() {
        use super::{ListFlavorPricesInput, ListFlavorPricesOutput, Run};
        use crate::model::pricing::DiscoveryMetadata;
        use crate::quote::{catalog::Catalog, request};
        use crate::{Config, ConfigOptions, ErrorClass, RequestContext, Secret};
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("403")),
        )
        .unwrap();
        let (ctx, _) = RequestContext::new();
        let mut catalog = Catalog::new(config.session(), &ctx, 0);
        catalog.evidence.add_secret(&Secret::new("403"));
        let input = ListFlavorPricesInput {
            allow_partial: true,
            ..Default::default()
        };
        let mut run = Run {
            catalog,
            input: &input,
            identities: Default::default(),
            tuples: Default::default(),
            row_sources: Vec::new(),
            stopped: false,
            errors: Vec::new(),
            output: ListFlavorPricesOutput {
                items: Vec::new(),
                metadata: DiscoveryMetadata {
                    region: "hcm-3".into(),
                    complete: true,
                    requests: 0,
                    quoted_at: time::OffsetDateTime::UNIX_EPOCH,
                    failures: Vec::new(),
                    notes: Vec::new(),
                    excluded_groups: None,
                },
            },
        };
        let error = request::api(
            "compute.ListFlavorZones",
            Some(403),
            "",
            "provider refused",
            false,
        )
        .screen_api(&|text| run.catalog.evidence.text_reflects(text));
        run.record("compute.ListFlavorZones", "", Box::new(error))
            .unwrap();
        assert_eq!(
            (
                run.output.metadata.failures[0].code.as_str(),
                run.output.metadata.failures[0].status
            ),
            ("Forbidden", 0)
        );
        let failure = run.finish().unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::PermissionDenied));
    }
}
