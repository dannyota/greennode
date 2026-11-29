use serde::Serialize;

use super::Client;
use super::catalog::{QUOTE, monthly};
use super::reads::read_failure;
use super::wire::invalid_input;
use crate::model::pricing::{
    DiscoveryFailure, DiscoveryMetadata, DiscoveryPrice, discovery_notes, note,
};
use crate::quote::catalog::storage::storage_price_key;
use crate::quote::catalog::{self, Catalog, storage_region, storage_region_name};
use crate::quote::input;
use crate::quote::request::{self, Product, Request, decode};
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
        crate::wire::product::exit::finish!(async {
            if input.quota_gb < 0 {
                return Err(read_failure(*invalid_input("QuotaGB must be nonnegative")));
            }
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
            let regions = discovery
                .storage_regions()
                .await
                .map_err(|error| read_failure(*error))?;
            let region = storage_region(&regions, &name).ok_or_else(|| {
                read_failure(*invalid_input(
                    "storage.ListStoragePrices: unknown vStorage region",
                ))
            })?;
            let id = &region.region_id;
            let name = &region.region_name;
            let catalog = discovery
                .storage_discovery_catalog(OP, id)
                .await
                .map_err(|error| read_failure(*error))?;
            let purchase = monthly(OP, &catalog).map_err(|error| read_failure(*error))?;
            let mut notes = discovery_notes();
            notes.retain(|note| !matches!(note.scope.as_str(), "compute" | "network"));
            notes.push(note(
                "excluded-purchase",
                name,
                "PAYG, egress, and request charges are excluded from monthly quota quotes.",
                "",
                "observed",
            ));
            for row in &catalog.purchases {
                if purchase.is_none_or(|purchase| row.id != purchase.id) {
                    notes.push(note(
                        "excluded-purchase",
                        name,
                        "Non-monthly and unknown purchase types, including PAYG, are not quoted.",
                        "",
                        "observed",
                    ));
                }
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
            };
            if let Some(purchase) = purchase {
                for kind in &catalog.types {
                    if kind.status != 1
                        || !kind.allow_period.contains(&1)
                        || (!input.type_name.is_empty() && kind.name != input.type_name)
                    {
                        continue;
                    }
                    let Some(price_key) = storage_price_key(kind, purchase.id) else {
                        run.record(format!("{name}/{}", kind.name), *request::invalid(OP, 200))?;
                        continue;
                    };
                    let quota = if input.quota_gb == 0 {
                        catalog.min_quota
                    } else {
                        input.quota_gb
                    };
                    let applicable = (catalog.min_quota..=catalog.max_quota).contains(&quota);
                    if !applicable {
                        run.output.metadata.notes.push(note(
                            "inapplicable",
                            &kind.name,
                            "The requested quota is outside the offering's bounds.",
                            "",
                            "observed",
                        ));
                    }
                    if let Err(error) = run.catalog.rows(1) {
                        run.record("rows".into(), *error)?;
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
            run.quote(id).await?;
            run.finish()
        })
    }
}

struct Run<'a> {
    catalog: Catalog<'a>,
    output: ListStoragePricesOutput,
    errors: Vec<Error>,
    allow_partial: bool,
}

#[expect(
    clippy::result_large_err,
    reason = "Discovery failures retain partial results"
)]
impl Run<'_> {
    async fn quote(&mut self, id: &str) -> Result<(), Failure<ListStoragePricesOutput>> {
        let needed = self
            .output
            .items
            .iter()
            .filter(|row| row.price.status == "unknown")
            .count();
        if let Err(error) = self.catalog.preflight(needed) {
            return self.record("quotes".into(), *error);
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
                .exchange(Request {
                    operation: QUOTE,
                    template: "billing-api/v2/price",
                    product: Product::Storage(Some(id)),
                    path: &[],
                    query: &[("region_id", id)],
                    body: Some(&body),
                })
                .await
                .and_then(|raw| {
                    let parsed = catalog::value(QUOTE, &raw)?;
                    let data = catalog::storage_data(QUOTE, &parsed, false)?;
                    decode::monthly(QUOTE, data)
                });
            match answer {
                Ok(price) => {
                    row.price_per_gb = price
                        .monthly_price
                        .map(|amount| amount / row.quota_gb as f64);
                    row.price = price;
                    self.catalog.rows(0).map_err(|error| read_failure(*error))?;
                }
                Err(error) => {
                    row.price.status = "failed".into();
                    let key = format!("{}/{}", row.region, row.type_name);
                    let fatal = matches!(
                        error.class(),
                        ErrorClass::Cancelled
                            | ErrorClass::DeadlineExceeded
                            | ErrorClass::NoCredentials
                            | ErrorClass::Auth
                            | ErrorClass::InvalidConfig
                    );
                    self.record(key, *error)?;
                    if fatal {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn record(
        &mut self,
        key: String,
        error: Error,
    ) -> Result<(), Failure<ListStoragePricesOutput>> {
        if !self.allow_partial {
            return Err(read_failure(error));
        }
        let api = error.api_error();
        let code = api.map_or("DiscoveryIncomplete", |api| {
            if api.is_invalid_response() {
                "InvalidResponse"
            } else {
                ApiError::fallback_code(api.observed_response_status())
            }
        });
        self.output.metadata.complete = false;
        self.output.metadata.failures.push(DiscoveryFailure {
            operation: api.map_or(OP, crate::ApiError::operation).into(),
            item_key: key,
            code: code.into(),
            status: i64::from(api.and_then(crate::ApiError::status).unwrap_or_default()),
        });
        self.errors.push(error);
        Ok(())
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
