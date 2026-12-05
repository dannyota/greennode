use serde::Serialize;

use super::Client;
use super::catalog::{QUOTE, monthly};
use super::reads::read_failure;
use super::wire::invalid_input;
use crate::model::pricing::{
    DiscoveryFailure, DiscoveryMetadata, DiscoveryPrice, PricingNote, discovery_notes, note,
};
use crate::quote::catalog::storage::storage_price_key;
use crate::quote::catalog::{self, Catalog, storage_region_name};
use crate::quote::input;
use crate::quote::request::{self, Product, Request, decode};
use crate::wire::product::guard::SourceSet;
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

const OP: &str = "storage.ListStoragePrices";

/// Filters regional storage offerings and sets discovery limits.
#[derive(Clone, Default)]
pub struct ListStoragePricesInput {
    /// The name or ID from the account's region catalog.
    pub region: String,
    /// Exact package type, or empty for every qualifying type.
    pub type_name: String,
    /// Quota to quote, or zero for the minimum package.
    pub quota_gb: i64,
    /// Request limit. Zero selects the default of 500.
    pub max_requests: i64,
    /// Retain completed rows on incomplete discovery.
    pub allow_partial: bool,
}

/// Monthly storage prices and discovery coverage.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ListStoragePricesOutput {
    /// Storage offerings in catalog sort order.
    pub items: Vec<StoragePrice>,
    /// Coverage and qualifications for the discovery run.
    pub metadata: DiscoveryMetadata,
}

/// A storage offering and its discovered package price.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct StoragePrice {
    /// Canonical storage region name.
    pub region: String,
    /// Package type name.
    #[serde(rename = "Type")]
    pub type_name: String,
    /// Purchase type title.
    pub purchase_type: String,
    /// Provider price key.
    pub price_key: String,
    /// Package type ID.
    #[serde(rename = "TypeID")]
    pub type_id: i64,
    /// Purchase type ID.
    #[serde(rename = "PurchaseTypeID")]
    pub purchase_type_id: i64,
    /// Requested or minimum quota in GB.
    #[serde(rename = "QuotaGB")]
    pub quota_gb: i64,
    /// Minimum regional quota in GB.
    #[serde(rename = "MinQuotaGB")]
    pub min_quota_gb: i64,
    /// Maximum regional quota in GB.
    #[serde(rename = "MaxQuotaGB")]
    pub max_quota_gb: i64,
    /// Supported monthly terms.
    pub allow_period: Vec<i64>,
    /// Effective monthly price per GB.
    #[serde(rename = "PricePerGB")]
    pub price_per_gb: Option<f64>,
    /// Monthly quote and status.
    pub price: DiscoveryPrice,
}

crate::wire::product::output::public_fields!(ListStoragePricesOutput { items, metadata });
crate::wire::product::output::public_fields!(StoragePrice {
    region,
    type_name,
    purchase_type,
    price_key,
    type_id,
    purchase_type_id,
    quota_gb,
    min_quota_gb,
    max_quota_gb,
    allow_period,
    price_per_gb,
    price
});

#[expect(
    clippy::result_large_err,
    reason = "Discovery failures retain partial results"
)]
impl Client {
    /// Quotes the supported monthly vStorage offerings in a region.
    pub async fn list_storage_prices(
        &self,
        ctx: &RequestContext,
        input: ListStoragePricesInput,
    ) -> Result<ListStoragePricesOutput, Failure<ListStoragePricesOutput>> {
        crate::wire::product::exit::finish!("storage.ListStoragePrices", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListStoragePricesInput; region, type_name, quota_gb, max_requests, allow_partial);
            if input.quota_gb < 0 {
                return Err(read_failure(*invalid_input("QuotaGB must be nonnegative")));
            }
            self.validate_catalog_region(OP, &input.region)
                .map_err(|error| read_failure(*error))?;
            if !(0..=2000).contains(&input.max_requests) {
                return Err(read_failure(*invalid_input(
                    "discovery limit must be between 1 and 2000",
                )));
            }
            let name =
                storage_region_name(&self.configured_region, &input.region).ok_or_else(|| {
                    read_failure(*invalid_input("storage.ListStoragePrices requires Region"))
                })?;
            let mut discovery = Catalog::new(&self.session, ctx, input.max_requests);
            discovery
                .evidence
                .absorb(self.session.configured_credentials());
            if discovery.evidence.text_reflects(&input.region)
                || discovery.evidence.text_reflects(&input.type_name)
                || (input.quota_gb != 0
                    && discovery
                        .evidence
                        .text_reflects(&input.quota_gb.to_string()))
            {
                return Err(read_failure(*invalid_input(
                    "storage.ListStoragePrices requires safe inputs",
                )));
            }
            let region = match self
                .cached_region(&name, &mut discovery.evidence)
                .map_err(|error| read_failure(*error))?
            {
                Some(region) => Some(region),
                None => {
                    let regions = discovery
                        .storage_regions_for_cache_source()
                        .await
                        .map_err(|error| read_failure(*error))?;
                    self.cache_selected_region(&name, regions, &discovery.evidence)
                        .map_err(|error| read_failure(*error))?
                }
            }
            .ok_or_else(|| {
                read_failure(*invalid_input(
                    "storage.ListStoragePrices: unknown vStorage region",
                ))
            })?;
            let id = &region.region_id;
            let name = &region.region_name;
            let catalog = discovery
                .storage_catalog_source(OP, id, &region.sources, false)
                .await
                .map_err(|error| read_failure(*error))?;
            let mut sources = region.sources;
            sources.extend(catalog.sources().map_err(|error| read_failure(*error))?);
            let catalog = catalog
                .into_checked(&discovery.evidence)
                .map_err(|error| read_failure(*error))?;
            let purchase = monthly(OP, &catalog).map_err(|error| read_failure(*error))?;
            let mut notes = discovery_notes();
            notes.retain(|note| !matches!(note.scope.as_str(), "compute" | "network"));
            discovery
                .rows_with_bytes(0, name.len())
                .map_err(|error| read_failure(*error))?;
            price_note(
                &mut discovery,
                &mut notes,
                "excluded-purchase",
                name,
                "PAYG, egress, and request charges are excluded from monthly quota quotes.",
            )
            .map_err(|error| read_failure(*error))?;
            for row in &catalog.purchases {
                if purchase.is_none_or(|purchase| row.id != purchase.id) {
                    price_note(
                        &mut discovery,
                        &mut notes,
                        "excluded-purchase",
                        name,
                        "Non-monthly and unknown purchase types, including PAYG, are not quoted.",
                    )
                    .map_err(|error| read_failure(*error))?;
                }
            }
            let offerings = catalog.types.iter().filter(|kind| {
                kind.status == 1
                    && kind.allow_period.contains(&1)
                    && (input.type_name.is_empty() || kind.name == input.type_name)
            });
            let terminal_failure_budget = if input.allow_partial && purchase.is_some() {
                offerings
                    .clone()
                    .map(|kind| failure_bytes(OP, TERMINAL_CODE, (name, Some(&kind.name))))
                    .max()
                    .map(|bytes| bytes.max(failure_bytes(OP, TERMINAL_CODE, ("quotes", None))))
            } else {
                None
            };
            if let Some(bytes) = terminal_failure_budget {
                discovery
                    .rows_with_bytes(0, bytes)
                    .map_err(|error| read_failure(*error))?;
            }
            let mut run = Run {
                catalog: discovery,
                output: ListStoragePricesOutput {
                    items: Vec::new(),
                    metadata: DiscoveryMetadata {
                        region: name.clone(),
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
                terminal_failure_budget,
            };
            if let Some(purchase) = purchase {
                for kind in offerings {
                    let Some(price_key) = storage_price_key(kind, purchase.id) else {
                        if run.record(
                            FailureKey::Offering(name, &kind.name),
                            *request::invalid(OP, 200),
                        )? {
                            return run.finish();
                        }
                        continue;
                    };
                    let quota = if input.quota_gb == 0 {
                        catalog.min_quota
                    } else {
                        input.quota_gb
                    };
                    let applicable = (catalog.min_quota..=catalog.max_quota).contains(&quota);
                    let row_bytes = [
                        name.len(),
                        kind.name.len(),
                        purchase.title.len(),
                        price_key.len(),
                        std::mem::size_of_val(kind.allow_period.as_slice()),
                        QUOTE.len(),
                        "inapplicable".len(),
                        std::mem::size_of::<StoragePrice>(),
                    ]
                    .into_iter()
                    .fold(0, usize::saturating_add);
                    if let Err(error) = run.catalog.rows_with_bytes(1, row_bytes) {
                        run.record(FailureKey::Literal("rows"), *error)?;
                        return run.finish();
                    }
                    if !applicable
                        && let Err(error) = price_note(
                            &mut run.catalog,
                            &mut run.output.metadata.notes,
                            "inapplicable",
                            &kind.name,
                            "The requested quota is outside the offering's bounds.",
                        )
                    {
                        run.record(FailureKey::Literal("rows"), *error)?;
                        return run.finish();
                    }
                    run.output.items.push(StoragePrice {
                        region: name.clone(),
                        type_name: kind.name.clone(),
                        purchase_type: purchase.title.clone(),
                        price_key: price_key.into(),
                        type_id: kind.id,
                        purchase_type_id: purchase.id,
                        quota_gb: quota,
                        min_quota_gb: catalog.min_quota,
                        max_quota_gb: catalog.max_quota,
                        allow_period: kind.allow_period.clone(),
                        price_per_gb: None,
                        price: DiscoveryPrice {
                            status: if applicable {
                                "unknown"
                            } else {
                                "inapplicable"
                            }
                            .into(),
                            source: QUOTE.into(),
                            ..Default::default()
                        },
                    });
                }
            }
            run.quote(id, &sources).await?;
            run.finish()
        })
    }
}

fn price_note(
    catalog: &mut Catalog<'_>,
    notes: &mut Vec<PricingNote>,
    topic: &str,
    scope: &str,
    text: &str,
) -> Result<(), Box<Error>> {
    let bytes = [
        std::mem::size_of::<PricingNote>(),
        topic.len(),
        scope.len(),
        text.len(),
        "observed".len(),
    ]
    .into_iter()
    .fold(0, usize::saturating_add);
    catalog.rows_with_bytes(0, bytes)?;
    notes.push(note(topic, scope, text, "", "observed"));
    Ok(())
}

enum FailureKey<'a> {
    Literal(&'a str),
    Offering(&'a str, &'a str),
    Row(usize),
}

struct Run<'a> {
    catalog: Catalog<'a>,
    output: ListStoragePricesOutput,
    errors: Vec<Error>,
    allow_partial: bool,
    terminal_failure_budget: Option<usize>,
}

const TERMINAL_CODE: &str = "DiscoveryIncomplete";

fn requires_reserved_failure(error: &Error) -> bool {
    error.has_identity(ErrorClass::EstimateLimit)
        || error.has_class(ErrorClass::Cancelled)
        || error.has_class(ErrorClass::DeadlineExceeded)
}

fn failure_bytes(operation: &str, code: &str, location: (&str, Option<&str>)) -> usize {
    [
        std::mem::size_of::<DiscoveryFailure>(),
        std::mem::size_of::<Error>(),
        location.0.len(),
        location.1.map_or(0, |kind| kind.len().saturating_add(1)),
        operation.len(),
        code.len(),
    ]
    .into_iter()
    .fold(0, usize::saturating_add)
}

#[expect(
    clippy::result_large_err,
    reason = "Discovery failures retain partial results"
)]
impl Run<'_> {
    async fn quote(
        &mut self,
        id: &str,
        sources: &SourceSet,
    ) -> Result<(), Failure<ListStoragePricesOutput>> {
        let needed = self
            .output
            .items
            .iter()
            .filter(|row| row.price.status == "unknown")
            .count();
        if let Err(error) = self.catalog.preflight(needed) {
            return self
                .record(FailureKey::Literal("quotes"), *error)
                .map(|_| ());
        }
        for index in 0..self.output.items.len() {
            let Some(row) = self
                .output
                .items
                .get_mut(index)
                .filter(|row| row.price.status == "unknown")
            else {
                continue;
            };
            let body = input::storage(row.quota_gb, row.purchase_type_id, row.type_id);
            let answer = self
                .catalog
                .exchange_with_sources(
                    Request {
                        operation: QUOTE,
                        template: "billing-api/v2/price",
                        product: Product::Storage(Some(id)),
                        path: &[],
                        query: &[("region_id", id)],
                        body: Some(&body),
                    },
                    sources,
                )
                .await
                .and_then(|raw| {
                    raw.decode(|raw| {
                        let parsed = catalog::value(QUOTE, raw)?;
                        let data = catalog::storage_data(QUOTE, &parsed, false)?;
                        decode::monthly(QUOTE, data)
                    })
                })
                .and_then(|price| self.catalog.rows(0).map(|()| price));
            match answer {
                Ok(price) => {
                    row.price_per_gb = price
                        .monthly_price
                        .map(|amount| amount / row.quota_gb as f64);
                    row.price = price;
                }
                Err(error) => {
                    row.price.status = "failed".into();
                    let fatal = !crate::pricing::failure::can_continue(&error);
                    let terminal = self.record(FailureKey::Row(index), *error)?;
                    if fatal || terminal {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn record(
        &mut self,
        key: FailureKey<'_>,
        error: Error,
    ) -> Result<bool, Failure<ListStoragePricesOutput>> {
        if !self.allow_partial {
            return Err(read_failure(error));
        }
        let terminal = requires_reserved_failure(&error);
        let api = if terminal { None } else { error.api_error() };
        let code = api.map_or(TERMINAL_CODE, |api| {
            if api.is_invalid_response() {
                "InvalidResponse"
            } else {
                ApiError::fallback_code(api.observed_response_status())
            }
        });
        let location = match key {
            FailureKey::Literal(key) => (key, None),
            FailureKey::Offering(region, kind) => (region, Some(kind)),
            FailureKey::Row(index) => {
                let row = self
                    .output
                    .items
                    .get(index)
                    .ok_or_else(|| read_failure(*request::invalid(OP, 200)))?;
                (row.region.as_str(), Some(row.type_name.as_str()))
            }
        };
        let operation = api.map_or(OP, ApiError::operation);
        let bytes = failure_bytes(operation, code, location);
        if terminal {
            if !self
                .terminal_failure_budget
                .take()
                .is_some_and(|reserved| bytes <= reserved)
            {
                return Err(read_failure(error));
            }
        } else if let Err(error) = self.catalog.rows_with_bytes(0, bytes) {
            if requires_reserved_failure(&error) {
                return self.record(key, *error);
            }
            return Err(read_failure(*error));
        }
        let key = location.1.map_or_else(
            || location.0.to_owned(),
            |kind| format!("{}/{kind}", location.0),
        );
        self.output.metadata.complete = false;
        self.output.metadata.failures.push(DiscoveryFailure {
            operation: operation.into(),
            item_key: key,
            code: code.into(),
            status: i64::from(api.and_then(crate::ApiError::status).unwrap_or_default()),
        });
        self.errors.push(error);
        Ok(terminal)
    }

    fn finish(mut self) -> Result<ListStoragePricesOutput, Failure<ListStoragePricesOutput>> {
        self.output.items.sort_by(|left, right| {
            (
                &left.region,
                &left.type_name,
                left.type_id,
                left.purchase_type_id,
            )
                .cmp(&(
                    &right.region,
                    &right.type_name,
                    right.type_id,
                    right.purchase_type_id,
                ))
        });
        self.output.metadata.requests = i64::try_from(self.catalog.requests()).unwrap_or_default();
        self.output.metadata.quoted_at = self.catalog.session.clock().utc_now();
        let evidence = &self.catalog.evidence;
        if evidence.serialized_output_reflects(&self.output)
            || self.output.items.iter().any(|row| {
                [row.price.monthly_price, row.price_per_gb]
                    .into_iter()
                    .flatten()
                    .any(|amount| evidence.reflects_fixed_two(amount))
            })
        {
            return Err(read_failure(*request::invalid(OP, 200)));
        }
        if self.errors.is_empty() {
            return Ok(self.output);
        }
        if self.output.items.is_empty() {
            return Err(read_failure(self.errors.remove(0)));
        }
        let error = self
            .errors
            .into_iter()
            .rev()
            .reduce(|tail, error| error.with_cause(tail));
        let mut outcome = Error::new(ErrorClass::DiscoveryIncomplete);
        if let Some(error) = error {
            outcome = outcome.with_cause(error);
        }
        Err(Failure::new(
            outcome,
            Some(self.output),
            WriteDispatch::NotAWrite,
        ))
    }
}

crate::error::debug_record!(ListStoragePricesInput {
    region,
    type_name,
    quota_gb,
    max_requests,
    allow_partial
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Product, Response, Server, with_product_loopback};
    use crate::{Config, ConfigOptions, Secret};

    #[tokio::test]
    async fn repeated_region_metadata_is_charged_before_output_allocation() {
        let fixture = |name: &str| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/storage")
                    .join(format!("{name}.json")),
            )
            .unwrap()
        };
        let reply = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let name = "z".repeat(1024);
        let regions = format!(
            r#"{{"success":true,"datas":[{{"regionId":"region-id-2","regionName":"{name}"}}]}}"#
        );
        let mut purchases: serde_json::Value =
            serde_json::from_str(&fixture("project_purchase_types")).unwrap();
        let entries = purchases["datas"].as_array_mut().unwrap();
        for id in 100..132 {
            entries.push(serde_json::json!({"id":id,"name":"Other","title":"Other","status":1}));
        }
        let mut replies = vec![
            reply(&regions),
            reply(&fixture("project_types")),
            reply(&purchases.to_string()),
        ];
        replies.extend(
            [
                "vos_billing_normal_min_quota",
                "vos_billing_normal_max_quota",
                "user_region_limit",
                "enable_iam_checkout",
            ]
            .map(|key| reply(&fixture(&format!("project_configuration_{key}")))),
        );
        replies.push(reply(&fixture("project_quote_gold")));
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-token"));
        let config =
            Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap();
        config
            .session()
            .test_retained_byte_limit
            .set(16 << 10)
            .unwrap();
        let (ctx, _) = RequestContext::new();
        let result = Client::new(&config)
            .list_storage_prices(
                &ctx,
                ListStoragePricesInput {
                    region: "region-id-2".into(),
                    type_name: "Gold".into(),
                    ..Default::default()
                },
            )
            .await;
        let Err(failure) = result else {
            panic!("expanded metadata exceeded the retained limit");
        };
        assert!(failure.error().has_identity(ErrorClass::EstimateLimit));
        assert_eq!(server.requests(), 7);
    }
    #[tokio::test]
    async fn project_type_offers_charge_repeated_purchase_titles_before_cloning() {
        let fixture = |name: &str| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/storage")
                    .join(format!("{name}.json")),
            )
            .unwrap()
        };
        let reply = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let mut types: serde_json::Value = serde_json::from_str(&fixture("project_types")).unwrap();
        let resources = types["datas"][0]["billableResources"]
            .as_array_mut()
            .unwrap();
        for id in 100..132 {
            resources.push(serde_json::json!({"id":id,"purchaseTypeId":77,"projectTypeId":1,"priceKey":"payg"}));
        }
        let purchase = serde_json::json!({"success":true,"datas":[{"id":77,"name":"Other","title":"z".repeat(1024),"status":1}]});
        let mut replies = vec![
            reply(&fixture("list_regions")),
            reply(&types.to_string()),
            reply(&purchase.to_string()),
        ];
        replies.extend(
            [
                "vos_billing_normal_min_quota",
                "vos_billing_normal_max_quota",
                "user_region_limit",
                "enable_iam_checkout",
            ]
            .map(|key| reply(&fixture(&format!("project_configuration_{key}")))),
        );
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-token"));
        let config =
            Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap();
        config
            .session()
            .test_retained_byte_limit
            .set(16 << 10)
            .unwrap();
        let (ctx, _) = RequestContext::new();
        let result = Client::new(&config)
            .list_project_types(&ctx, super::super::ListProjectTypesInput::default())
            .await;
        let Err(failure) = result else {
            panic!("expanded offers exceeded the memory budget");
        };
        assert!(failure.error().has_identity(ErrorClass::EstimateLimit));
        assert_eq!(server.requests(), 7);
    }
}
