use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::model::pricing::{DiscoveryMetadata, DiscoveryPrice, discovery_notes, note};
use crate::pricing::failure as pricing_failure;
use crate::quote::{
    catalog::{self, Catalog},
    input,
    request::{self, Product, Request, decode},
};
use crate::wire::product::{guard::SourceSet, options::PathIds};
use crate::{Error, Failure, RequestContext, WriteDispatch};

use super::wire::{failure, invalid};
use super::{Client, VolumeType, path_id};

const OP: &str = "volume.ListVolumePrices";
const QUOTE: &str = "pricing.GetQuote";

/// Selects offerings, quoted size and encryption, and discovery limits.
#[derive(Clone, Default)]
pub struct ListVolumePricesInput {
    /// Exact catalog zone. Empty includes all catalog zones.
    pub zone_id: String,
    /// Exact volume type ID. Empty includes every type.
    pub volume_type_id: String,
    /// Exact IOPS. Zero includes every offered rate.
    pub iops: i64,
    /// Quoted size in GB. Zero selects each offering's minimum.
    pub size: i64,
    /// `all`, `none`, or an exact encryption key. Empty selects `all`.
    pub encryption: String,
    /// Logical request limit. Zero selects 500, and the maximum is 2000.
    pub max_requests: i64,
    /// Return safe completed rows alongside an incomplete-discovery error.
    pub allow_partial: bool,
}

crate::error::debug_record!(ListVolumePricesInput {
    zone_id,
    volume_type_id,
    iops,
    size,
    encryption,
    max_requests,
    allow_partial
});

/// Available volume offerings with their quoted prices and coverage.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ListVolumePricesOutput {
    /// Rows in zone, type name, type ID, and encryption order.
    pub items: Vec<VolumePrice>,
    /// Discovery coverage and caveats.
    pub metadata: DiscoveryMetadata,
}

crate::wire::product::output::public_fields!(ListVolumePricesOutput { items, metadata });

/// One volume offering and the price quoted for the requested size.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct VolumePrice {
    /// Volume type and supported size bounds.
    pub volume_type: VolumeType,
    /// Zone identifier.
    #[serde(rename = "ZoneID")]
    pub zone_id: String,
    /// Zone display name.
    pub zone_name: String,
    /// Encryption key. Empty represents an unencrypted volume.
    #[serde(rename = "EncryptionTypeID")]
    pub encryption_type_id: String,
    /// Whether the catalog marked the zone enabled.
    pub zone_enabled: Option<bool>,
    /// Size used for the quote.
    #[serde(rename = "SizeGB")]
    pub size_gb: i64,
    /// Effective monthly price per provisioned GB.
    #[serde(rename = "PricePerGB")]
    pub price_per_gb: Option<f64>,
    /// Monthly quote and status.
    pub price: DiscoveryPrice,
}

crate::wire::product::output::public_fields!(VolumePrice {
    volume_type,
    zone_id,
    zone_name,
    encryption_type_id,
    zone_enabled,
    size_gb,
    price_per_gb,
    price
});

impl VolumePrice {
    fn type_id(&self) -> &str {
        if self.volume_type.volume_type_id.is_empty() {
            &self.volume_type.id
        } else {
            &self.volume_type.volume_type_id
        }
    }

    fn order(&self) -> (&str, &str, &str, &str) {
        (
            &self.zone_id,
            &self.volume_type.name,
            self.type_id(),
            &self.encryption_type_id,
        )
    }

    fn item_key(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.zone_id,
            self.volume_type.volume_type_zone_id,
            self.type_id(),
            self.encryption_type_id
        )
    }
}

struct Discovery<'a> {
    catalog: Catalog<'a>,
    out: ListVolumePricesOutput,
    errors: Vec<Error>,
    allow_partial: bool,
}

#[derive(Default)]
struct QuoteGroups {
    indexes: HashMap<Value, usize>,
    groups: Vec<QuoteGroup>,
}

struct QuoteGroup {
    body: Value,
    rows: Vec<usize>,
    sources: SourceSet,
}

impl QuoteGroups {
    fn add(&mut self, row: &VolumePrice, index: usize, types: &SourceSet, encryptions: &SourceSet) {
        let body = input::volume(
            &row.zone_id,
            row.type_id(),
            row.size_gb,
            &row.encryption_type_id,
        );
        let next = self.groups.len();
        let group = *self.indexes.entry(body.clone()).or_insert(next);
        if group == next {
            let mut sources = SourceSet::default();
            if !row.encryption_type_id.is_empty() {
                sources.extend(encryptions);
            }
            self.groups.push(QuoteGroup {
                body,
                rows: Vec::new(),
                sources,
            });
        }
        if let Some(group) = self.groups.get_mut(group) {
            group.rows.push(index);
            group.sources.extend(types);
        }
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Discovers monthly prices at the requested size or each offering's minimum.
    pub async fn list_volume_prices(
        &self,
        ctx: &RequestContext,
        input: ListVolumePricesInput,
    ) -> Result<ListVolumePricesOutput, Failure<ListVolumePricesOutput>> {
        crate::wire::product::exit::finish!("volume.ListVolumePrices", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListVolumePricesInput; zone_id, volume_type_id, iops, size, encryption, max_requests, allow_partial);
            validate(&input).map_err(failure)?;
            let mut notes = discovery_notes();
            notes.retain(|note| {
                !matches!(
                    note.scope.as_str(),
                    "compute" | "network" | "object-storage"
                )
            });
            notes.push(note(
                "exclusions",
                "volume",
                "Provisioned volume quotes exclude snapshots, backups, and server CES.",
                "",
                "observed",
            ));
            let mut run = Discovery {
                catalog: Catalog::new(&self.session, ctx, input.max_requests),
                out: ListVolumePricesOutput {
                    items: Vec::new(),
                    metadata: DiscoveryMetadata {
                        region: self.region.clone(),
                        complete: true,
                        requests: 0,
                        quoted_at: self.session.clock().utc_now(),
                        failures: Vec::new(),
                        notes,
                        excluded_groups: None,
                    },
                },
                errors: Vec::new(),
                allow_partial: input.allow_partial,
            };
            run.discover(&input).await.map_err(|error| {
                failure(Box::new(pricing_failure::screen(
                    *error,
                    &run.catalog.evidence,
                )))
            })?;
            run.finish()
        })
    }
}

fn validate(input: &ListVolumePricesInput) -> Result<(), Box<Error>> {
    if input.size < 0 || input.iops < 0 {
        return Err(invalid(
            "vngcloud: invalid input: Size and IOPS must be nonnegative",
        ));
    }
    for (name, value) in [
        ("ZoneID", &input.zone_id),
        ("VolumeTypeID", &input.volume_type_id),
    ] {
        if !value.is_empty() {
            path_id(OP, name, value)?;
        }
    }
    if !input.encryption.is_empty() && !PathIds::WithUnderscore.allows(&input.encryption) {
        return Err(invalid(format!(
            "vngcloud: invalid input: {OP} requires Encryption to match ^[A-Za-z0-9_-]+$"
        )));
    }
    if !(0..=2000).contains(&input.max_requests) {
        return Err(invalid(
            "vngcloud: invalid input: discovery limit must be between 1 and 2000",
        ));
    }
    Ok(())
}

impl Discovery<'_> {
    async fn discover(&mut self, input: &ListVolumePricesInput) -> Result<(), Box<Error>> {
        let project = self.catalog.project().await?;
        let zones = self.catalog.zones_source(&project, OP).await?;
        let zone_rows = zones.recheck(&self.catalog.evidence)?;
        let zone_sources = zones.sources()?;
        let mut lookup_sources = SourceSet::default();
        if !input.zone_id.is_empty() {
            if !zone_rows.iter().any(|zone| zone.id == input.zone_id) {
                return Err(invalid("vngcloud: invalid input: unknown ZoneID"));
            }
            lookup_sources.extend(zone_sources);
        }
        let parents = self
            .catalog
            .volume_parents_source(&project, OP, &lookup_sources)
            .await?;
        let (choices, encryption_sources) = self
            .encryption_choices(&project, &input.encryption, &lookup_sources)
            .await?;
        lookup_sources.extend(parents.sources()?);
        let mut quotes = QuoteGroups::default();
        for parent in parents.recheck(&self.catalog.evidence)? {
            let types = match self
                .catalog
                .volume_types_source(&project, &parent.id, OP, &lookup_sources)
                .await
            {
                Ok(types) => types,
                Err(error) => {
                    if self.record(catalog::TYPES, &parent.id, error)? {
                        return Ok(());
                    }
                    continue;
                }
            };
            let type_sources = types.sources()?;
            for volume_type in types.recheck(&self.catalog.evidence)? {
                if (!input.volume_type_id.is_empty()
                    && input.volume_type_id != volume_type.quote_id())
                    || (input.iops > 0 && input.iops != volume_type.iops)
                {
                    continue;
                }
                let size = if input.size == 0 {
                    volume_type.min_size
                } else {
                    input.size
                };
                for zone in zone_rows
                    .iter()
                    .filter(|zone| input.zone_id.is_empty() || input.zone_id == zone.id)
                {
                    let disabled = input.zone_id.is_empty() && zone.enabled == Some(false);
                    let outside = !(volume_type.min_size..=volume_type.max_size).contains(&size);
                    for encryption in &choices {
                        if let Err(error) = self.catalog.rows(1) {
                            self.record(OP, "rows", error)?;
                            return Ok(());
                        }
                        let status = if disabled || outside {
                            "inapplicable"
                        } else {
                            "unknown"
                        };
                        if let Some(reason) = inapplicable(disabled, outside) {
                            self.out.metadata.notes.push(note(
                                "inapplicable",
                                &format!("{}/{}", zone.id, volume_type.quote_id()),
                                reason,
                                "",
                                "observed",
                            ));
                        }
                        let kind = VolumeType {
                            id: volume_type.id.clone(),
                            volume_type_id: volume_type.volume_type_id.clone(),
                            name: volume_type.name.clone(),
                            iops: volume_type.iops,
                            max_size: volume_type.max_size,
                            min_size: volume_type.min_size,
                            throughput: volume_type.throughput,
                            zone_id: volume_type.zone_id.clone(),
                            volume_type_zone_id: parent.id.clone(),
                        };
                        let row = VolumePrice {
                            volume_type: kind,
                            zone_id: zone.id.clone(),
                            zone_name: zone.name.clone(),
                            encryption_type_id: encryption.clone(),
                            zone_enabled: zone.enabled,
                            size_gb: size,
                            price_per_gb: None,
                            price: DiscoveryPrice {
                                status: status.into(),
                                source: QUOTE.into(),
                                ..Default::default()
                            },
                        };
                        if serde_json::to_value(&row)
                            .map_or(true, |value| self.catalog.evidence.output_reflects(&value))
                        {
                            if self.record(OP, "rows", request::invalid(OP, 200))? {
                                return Ok(());
                            }
                            continue;
                        }
                        if row.price.status == "unknown" {
                            quotes.add(
                                &row,
                                self.out.items.len(),
                                type_sources,
                                &encryption_sources,
                            );
                        }
                        self.out.items.push(row);
                    }
                }
            }
        }
        drop(encryption_sources);
        lookup_sources.extend(zone_sources);
        self.quote(quotes.groups, &lookup_sources).await
    }

    async fn encryption_choices(
        &mut self,
        project: &str,
        encryption: &str,
        sources: &SourceSet,
    ) -> Result<(Vec<String>, SourceSet), Box<Error>> {
        let encryptions = self
            .catalog
            .encryptions_source(project, OP, sources)
            .await?;
        let all = matches!(encryption, "" | "all");
        let mut choices = Vec::new();
        if all || encryption == "none" {
            choices.push(String::new());
        }
        let unencrypted = choices.len();
        choices.extend(
            encryptions
                .recheck(&self.catalog.evidence)?
                .iter()
                .filter(|row| all || encryption == row.key)
                .map(|row| row.key.clone()),
        );
        let sources = if choices.len() > unencrypted {
            encryptions.sources()?.clone()
        } else {
            SourceSet::default()
        };
        Ok((choices, sources))
    }

    async fn quote(
        &mut self,
        groups: Vec<QuoteGroup>,
        sources: &SourceSet,
    ) -> Result<(), Box<Error>> {
        if let Err(error) = self.catalog.preflight(groups.len()) {
            self.record(OP, "quotes", error)?;
            return Ok(());
        }
        for mut group in groups {
            group.sources.extend(sources);
            let result = self.quote_group(&group.body, &group.sources).await;
            let mut stop = false;
            for index in group.rows {
                let Some(row) = self.out.items.get_mut(index) else {
                    continue;
                };
                let rate = result
                    .as_ref()
                    .ok()
                    .and_then(|price| price.monthly_price)
                    .map(|amount| amount / row.size_gb as f64);
                if let Ok(price) = &result
                    && !rate.is_some_and(|rate| {
                        self.catalog.evidence.reflects_fixed_two(rate)
                            || self
                                .catalog
                                .evidence
                                .output_reflects(&serde_json::json!(rate))
                    })
                {
                    row.price.clone_from(price);
                    row.price_per_gb = rate;
                } else {
                    row.price.status = "failed".into();
                    let key = row.item_key();
                    let error = result.as_ref().err().map_or_else(
                        || request::invalid(QUOTE, 200),
                        |error| Box::new(pricing_failure::copy(error)),
                    );
                    stop |= self.record(QUOTE, &key, error)?;
                }
            }
            if stop {
                break;
            }
        }
        Ok(())
    }

    async fn quote_group(
        &mut self,
        body: &Value,
        sources: &SourceSet,
    ) -> Result<DiscoveryPrice, Box<Error>> {
        if self.catalog.evidence.output_reflects(body) {
            return Err(invalid(
                "vngcloud: invalid input: request contains credential material",
            ));
        }
        let raw = self
            .catalog
            .exchange_with_sources(
                Request {
                    operation: QUOTE,
                    template: "v1/price",
                    product: Product::Portal,
                    path: &[],
                    query: &[],
                    body: Some(body),
                },
                sources,
            )
            .await?;
        raw.decode(|raw| {
            let data = catalog::value(QUOTE, raw)?;
            let price = decode::monthly(QUOTE, &data)?;
            if serde_json::to_value(&price)
                .map_or(true, |value| self.catalog.evidence.output_reflects(&value))
                || price
                    .monthly_price
                    .is_some_and(|amount| self.catalog.evidence.reflects_fixed_two(amount))
            {
                return Err(request::invalid(QUOTE, 200));
            }
            self.catalog.rows(0)?;
            Ok(price)
        })
    }

    fn record(
        &mut self,
        operation: &'static str,
        key: &str,
        error: Box<Error>,
    ) -> Result<bool, Box<Error>> {
        if !self.allow_partial {
            return Err(Box::new(pricing_failure::screen(
                *error,
                &self.catalog.evidence,
            )));
        }
        let stop = !pricing_failure::can_continue(&error);
        self.out.metadata.failures.push(pricing_failure::row(
            operation,
            key,
            &error,
            pricing_failure::CodePolicy::Catalog,
        ));
        self.out.metadata.complete = false;
        self.errors.push(*error);
        Ok(stop)
    }

    #[expect(
        clippy::result_large_err,
        reason = "The public API returns Failure by value"
    )]
    fn finish(mut self) -> Result<ListVolumePricesOutput, Failure<ListVolumePricesOutput>> {
        self.out
            .items
            .sort_by(|left, right| left.order().cmp(&right.order()));
        self.out.metadata.requests = i64::try_from(self.catalog.requests()).unwrap_or_default();
        self.out.metadata.quoted_at = self.catalog.session.clock().utc_now();
        for note in &mut self.out.metadata.notes {
            note.scope = safe_text(&note.scope, &self.catalog.evidence);
        }
        pricing_failure::screen_rows(&mut self.out.metadata.failures, &self.catalog.evidence);
        let safe = serde_json::to_value(&self.out)
            .is_ok_and(|value| !self.catalog.evidence.output_reflects(&value));
        let rounded_reflection = self.out.items.iter().any(|row| {
            [row.price.monthly_price, row.price_per_gb]
                .into_iter()
                .flatten()
                .any(|amount| self.catalog.evidence.reflects_fixed_two(amount))
        });
        if !safe || rounded_reflection {
            return Err(failure(request::invalid(OP, 200)));
        }
        if self.errors.is_empty() {
            return Ok(self.out);
        }
        if self.out.items.is_empty() {
            return Err(failure(Box::new(pricing_failure::screen(
                self.errors.remove(0),
                &self.catalog.evidence,
            ))));
        }
        let outcome = pricing_failure::incomplete(
            self.errors
                .into_iter()
                .map(|error| pricing_failure::screen(error, &self.catalog.evidence)),
        );
        Err(Failure::new(
            outcome,
            Some(self.out),
            WriteDispatch::NotAWrite,
        ))
    }
}

fn safe_text(text: &str, evidence: &crate::wire::product::evidence::Evidence) -> String {
    if evidence.text_reflects(text) {
        "<redacted>".into()
    } else {
        text.into()
    }
}

fn inapplicable(disabled: bool, outside: bool) -> Option<&'static str> {
    match (disabled, outside) {
        (true, true) => {
            Some("The zone is disabled and the requested size is outside the offering's bounds.")
        }
        (true, false) => Some("The zone is disabled."),
        (false, true) => Some("The requested size is outside the offering's bounds."),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn final_evidence_checks_rounded_amounts_for_success_and_partial() {
        let config = crate::Config::new(
            crate::ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(crate::Secret::new("toy-initial-bearer")),
        )
        .unwrap();
        let (ctx, _) = RequestContext::new();
        for has_failure in [false, true] {
            for (monthly, per_gb) in [(12.339, 6.172), (24.682, 12.339)] {
                let mut catalog = Catalog::new(config.session(), &ctx, 0);
                catalog.evidence.add_secret(&crate::Secret::new("12.34"));
                let out = ListVolumePricesOutput {
                    items: vec![VolumePrice {
                        volume_type: VolumeType::default(),
                        zone_id: String::new(),
                        zone_name: String::new(),
                        encryption_type_id: String::new(),
                        zone_enabled: None,
                        size_gb: 1,
                        price_per_gb: Some(per_gb),
                        price: DiscoveryPrice {
                            monthly_price: Some(monthly),
                            ..Default::default()
                        },
                    }],
                    metadata: DiscoveryMetadata {
                        region: "hcm-3".into(),
                        complete: !has_failure,
                        requests: 0,
                        quoted_at: time::OffsetDateTime::UNIX_EPOCH,
                        failures: Vec::new(),
                        notes: Vec::new(),
                        excluded_groups: None,
                    },
                };
                let errors = if has_failure {
                    vec![Error::new(crate::ErrorClass::Cancelled)]
                } else {
                    Vec::new()
                };
                let failure = Discovery {
                    catalog,
                    out,
                    errors,
                    allow_partial: true,
                }
                .finish()
                .unwrap_err();
                assert!(failure.partial().is_none());
                assert_eq!(
                    failure.error().api_error().unwrap().code(),
                    "InvalidResponse"
                );
            }
        }
    }

    #[tokio::test]
    async fn partial_volume_pricing_screens_each_failure_field_and_preserves_private_status() {
        let config = crate::Config::new(
            crate::ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(crate::Secret::new("toy-bearer")),
        )
        .unwrap();
        let (ctx, _) = RequestContext::new();
        let mut failures = Vec::new();
        for (credential, code, status) in [("403", "Forbidden", 0), ("Forbidden", "", 403)] {
            let mut catalog = Catalog::new(config.session(), &ctx, 0);
            catalog.evidence.add_secret(&crate::Secret::new(credential));
            let error = request::api(OP, Some(403), "", "provider refused", false)
                .screen_api(&|text| catalog.evidence.text_reflects(text));
            let mut run = Discovery {
                catalog,
                out: ListVolumePricesOutput {
                    items: vec![VolumePrice {
                        volume_type: VolumeType::default(),
                        zone_id: String::new(),
                        zone_name: String::new(),
                        encryption_type_id: String::new(),
                        zone_enabled: None,
                        size_gb: 1,
                        price_per_gb: None,
                        price: DiscoveryPrice::default(),
                    }],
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
                errors: Vec::new(),
                allow_partial: true,
            };
            let _ = run
                .record(OP, "toy-item", Box::new(pricing_failure::copy(&error)))
                .unwrap();
            let failure = run.finish().unwrap_err();
            if failure
                .error()
                .api_error()
                .and_then(crate::ApiError::observed_status)
                != Some(403)
                || !failure.partial().is_some_and(|out| {
                    out.metadata.failures[0].code == code
                        && out.metadata.failures[0].status == status
                })
            {
                failures.push(status);
            }
        }
        assert!(
            failures.is_empty(),
            "unexpected failure projections for visible status values {failures:?}"
        );
    }

    #[tokio::test]
    async fn bare_volume_price_overflow_keeps_its_provenance_and_public_zero_status() {
        let config = crate::Config::new(
            crate::ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(crate::Secret::new("toy-bearer")),
        )
        .unwrap();
        let (ctx, _) = RequestContext::new();
        let error = Error::from_api(
            crate::ApiError::without_fallback(
                "",
                Some(200),
                crate::error::SafeText::new("", &[]),
                crate::error::SafeText::new("transport: response body exceeds limit", &[]),
                false,
            )
            .with_status_evidence(),
        )
        .with_body_too_large();
        let mut run = Discovery {
            catalog: Catalog::new(config.session(), &ctx, 0),
            out: ListVolumePricesOutput {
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
            errors: Vec::new(),
            allow_partial: true,
        };
        let _ = run
            .record(OP, "toy", Box::new(pricing_failure::copy(&error)))
            .unwrap();
        assert_eq!(
            (
                run.out.metadata.failures[0].code.as_str(),
                run.out.metadata.failures[0].status
            ),
            ("DiscoveryIncomplete", 0)
        );
        assert!(run.finish().unwrap_err().error().is_body_too_large());
    }
}
