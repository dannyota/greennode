mod offers;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::reads::{decode_list, read_failure};
use super::wire::{Read, error, invalid_input};
use super::write_wire::Target;
use super::{
    Client, CreateProjectInput, ListProjectTypesInput, ListProjectTypesOutput, ProjectType,
    QuoteCreateProjectOutput,
};
use crate::model::wire::{Field, WireField};
use crate::quote::catalog::storage::{
    StorageCatalog, StoragePurchase, StorageResource, StorageType,
};
use crate::quote::catalog::wire_field;
use crate::quote::input;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
    output::{FieldScan, PublicOutput},
    response::{ScanBudget, ScanWriter, active_budget},
};
use crate::wire::strict_json::{FieldNames, Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RequestContext};

const TYPES: &str = "storage.ListProjectTypes";
pub(super) const QUOTE: &str = "storage.QuoteCreateProject";
const CONFIG_PATH: &str = "billing-api/v1/configurations";
const CONFIG_KEYS: [&str; 4] = [
    "vos_billing_normal_min_quota",
    "vos_billing_normal_max_quota",
    "max_project_per_user_per_region",
    "enable_iam_checkout",
];

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Purchase {
    #[serde(deserialize_with = "wire_field")]
    id: i64,
    #[serde(deserialize_with = "wire_field")]
    name: String,
    #[serde(deserialize_with = "wire_field")]
    title: String,
    #[serde(deserialize_with = "wire_field")]
    status: i64,
}

impl WireField for Purchase {
    fn redact(&mut self, evidence: &Evidence) -> bool {
        self.id.redact(evidence)
            && self.name.redact(evidence)
            && self.title.redact(evidence)
            && self.status.redact(evidence)
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Configuration {
    key: String,
    value: String,
}

impl WireField for Configuration {
    fn redact(&mut self, evidence: &Evidence) -> bool {
        !evidence.text_reflects(&self.key) && !evidence.text_reflects(&self.value)
    }
}

impl PublicOutput for Purchase {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.field(&self.id, true, "id", "id")
            || self.name.public_reflects(scan, identifier)
            || self.title.public_reflects(scan, identifier)
            || self.status.public_reflects(scan, identifier)
    }
}

impl PublicOutput for Configuration {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.key.public_reflects(scan, identifier)
            || self.value.public_reflects(scan, identifier)
            || self
                .value
                .parse::<i64>()
                .ok()
                .public_reflects(scan, identifier)
    }
}

pub(super) struct CatalogDetail {
    pub(super) types: Vec<ProjectType>,
    pub(super) selection: StorageCatalog,
}

#[derive(Clone, Copy)]
pub(super) struct Spec {
    pub(super) quota: i64,
    pub(super) purchase: i64,
    pub(super) project: i64,
}

#[expect(
    clippy::result_large_err,
    reason = "SDK failures retain typed errors and partial output"
)]
impl Client {
    /// Lists regional package types and quotes qualifying one-month offers.
    pub async fn list_project_types(
        &self,
        ctx: &RequestContext,
        input: ListProjectTypesInput,
    ) -> Result<ListProjectTypesOutput, Failure<ListProjectTypesOutput>> {
        crate::wire::product::exit::finish!("storage.ListProjectTypes", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListProjectTypesInput; region);
            self.read_project_types(ctx, &input.region)
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    /// Quotes a regional one-month package without placing an order.
    pub async fn quote_create_project(
        &self,
        ctx: &RequestContext,
        input: CreateProjectInput,
    ) -> Result<QuoteCreateProjectOutput, Failure<QuoteCreateProjectOutput>> {
        crate::wire::product::exit::finish!("storage.QuoteCreateProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, name, type_name, quota_gb, max_price, no_wait);
            self.project_quote(ctx, &input, &mut Evidence::new())
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    pub(super) async fn project_quote(
        &self,
        ctx: &RequestContext,
        input: &CreateProjectInput,
        evidence: &mut Evidence,
    ) -> Result<QuoteCreateProjectOutput, Box<Error>> {
        validate_quote_input(QUOTE, input)?;
        self.validate_catalog_region(QUOTE, &input.region)?;
        evidence.absorb(self.session.configured_credentials());
        if evidence.text_reflects(&input.type_name)
            || evidence.text_reflects(&input.quota_gb.to_string())
        {
            return Err(invalid_input(
                "storage.QuoteCreateProject requires Type and QuotaGB",
            ));
        }
        let region = self
            .resolve_region(ctx, QUOTE, &input.region, evidence)
            .await?;
        let catalog = self
            .read_catalog(ctx, QUOTE, (&region.region_id, &region.sources), evidence)
            .await?;
        let spec = resolve(
            QUOTE,
            &catalog.recheck(evidence)?.selection,
            &input.type_name,
            input.quota_gb,
            evidence,
        )?;
        let mut sources = region.sources;
        sources.extend(catalog.sources()?);
        let quote = self
            .submit_quote(
                ctx,
                QUOTE,
                (&region.region_id, &sources),
                (spec, None),
                evidence,
            )
            .await?;
        sources.extend(quote.sources()?);
        crate::wire::product::guard::decide_with_sources(evidence, &sources, |_| {
            quote.into_checked(evidence)
        })?
    }

    pub(super) async fn submit_quote(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        target: (&str, &SourceSet),
        (spec, cap): (Spec, Option<(Option<i64>, f64)>),
        evidence: &mut Evidence,
    ) -> Result<Guarded<QuoteCreateProjectOutput>, Box<Error>> {
        let request = input::storage(spec.quota, spec.purchase, spec.project);
        Read::get(op, "billing-api/v2/price")
            .price(self, ctx, target, &request, evidence, |answer, evidence| {
                answer.require_success(op, evidence)?;
                let (quote, has_properties) = decode_quote(op, answer.data(), evidence)?;
                let wire = quote_wire(op, &quote, has_properties, evidence)?;
                let decision = cap.map(|(months, cap)| {
                    let charge = months.map_or(quote.total_price, |months| {
                        quote.monthly_price * months as f64
                    });
                    PriceOperands::new(charge, cap)
                });
                Ok(QuoteOperands {
                    wire,
                    quote,
                    decision,
                })
            })
            .await?
            .try_map(evidence, |operands| Ok(operands.quote))
    }

    pub(super) async fn read_catalog(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        (region, sources): (&str, &SourceSet),
        evidence: &mut Evidence,
    ) -> Result<Guarded<CatalogDetail>, Box<Error>> {
        let mut sources = sources.clone();
        let types = self
            .catalog_list::<ProjectType>(
                ctx,
                op,
                Target::region(region, &sources),
                "internal/v1/billing/project_types",
                evidence,
                &TYPE_SHAPE,
            )
            .await?;
        let (mut types, mut proof) = types.into_checked_parts(evidence)?;
        sources.extend(proof.sources()?);
        if conflicting_identities(
            types
                .iter()
                .map(|row| (row.id, row.name.as_str(), row.title.as_str())),
        ) {
            return Err(invalid_input(&format!(
                "{op}: conflicting project type identity"
            )));
        }
        for row in &mut types {
            row.offers.clear();
            row.storage_policy = row
                .storage_class
                .raw_json()
                .map(|raw| {
                    #[derive(Deserialize, Default)]
                    struct Class {
                        #[serde(default, rename = "storagePolicy")]
                        storage_policy: Option<String>,
                    }
                    serde_json::from_str::<Option<Class>>(raw).map(|class| {
                        class
                            .and_then(|class| class.storage_policy)
                            .unwrap_or_default()
                    })
                })
                .transpose()
                .map_err(|_| error(op, "", "invalid storage class", evidence))?
                .unwrap_or_default();
        }
        let purchases = self
            .catalog_list::<Purchase>(
                ctx,
                op,
                Target::region(region, &sources),
                "internal/v1/billing/purchase_types",
                evidence,
                &PURCHASE_SHAPE,
            )
            .await?;
        let (purchases, purchase_proof) = purchases.into_checked_parts(evidence)?;
        sources.extend(purchase_proof.sources()?);
        proof = proof.with_proofs_of(&purchase_proof);
        if conflicting_identities(
            purchases
                .iter()
                .map(|row| (row.id, row.name.as_str(), row.title.as_str())),
        ) {
            return Err(invalid_input(&format!(
                "{op}: conflicting purchase type identity"
            )));
        }
        let mut settings = Vec::new();
        for key in CONFIG_KEYS {
            let rows = self
                .catalog_list::<Configuration>(
                    ctx,
                    op,
                    Target {
                        query: &[("keys", key), ("region_id", region)],
                        ..Target::region(region, &sources)
                    },
                    CONFIG_PATH,
                    evidence,
                    &CONFIG_SHAPE,
                )
                .await?;
            let [row] = rows.recheck(evidence)?.as_slice() else {
                return Err(error(op, "", "invalid project configuration", evidence));
            };
            if row.key != key || evidence.text_reflects(&row.value) {
                return Err(error(op, "", "invalid project configuration", evidence));
            }
            settings.push(row.value.clone());
            sources.extend(rows.sources()?);
            proof = proof.with_proofs_of(&rows);
        }
        proof.try_map(evidence, |_| {
            build_catalog(op, types, purchases, &settings, evidence)
        })
    }

    async fn catalog_list<T: WireField + PublicOutput + Serialize>(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        target: Target<'_>,
        path: &'static str,
        evidence: &mut Evidence,
        shape: &Shape<'_>,
    ) -> Result<Guarded<Vec<T>>, Box<Error>> {
        Read {
            list_guard: Some(super::wire::ListGuard::Catalog(op)),
            ..Read::get(op, path)
        }
        .source(
            self,
            ctx,
            Some(target),
            false,
            evidence,
            |answer, evidence| {
                answer.require_success(op, evidence)?;
                answer.complete(op, evidence)?;
                let Some(raw) = answer.list() else {
                    return Ok(Vec::new());
                };
                decode_list(raw, shape, FieldNames::Canonical, op, evidence)
            },
        )
        .await
    }
}

const fn field(name: &'static str) -> ShapeField<'static> {
    ShapeField {
        name,
        shape: Shape::Any,
    }
}
const TYPE_SHAPE: Shape<'static> = Shape::Array(&Shape::Object(&[
    field("id"),
    field("name"),
    field("title"),
    field("status"),
    field("allowPeriod"),
    ShapeField {
        name: "billableResources",
        shape: Shape::Array(&Shape::Object(&[
            field("purchaseTypeId"),
            field("projectTypeId"),
            field("priceKey"),
            field("period"),
        ])),
    },
]));
const PURCHASE_SHAPE: Shape<'static> = Shape::Array(&Shape::Object(&[
    field("id"),
    field("name"),
    field("title"),
    field("status"),
]));
const CONFIG_SHAPE: Shape<'static> = Shape::Array(&Shape::Object(&[field("key"), field("value")]));

fn conflicting_identities<'a>(rows: impl IntoIterator<Item = (i64, &'a str, &'a str)>) -> bool {
    let mut identities = HashMap::new();
    rows.into_iter().any(|(id, name, title)| {
        identities
            .insert(id, (name, title))
            .is_some_and(|previous| previous != (name, title))
    })
}

fn build_catalog(
    op: &'static str,
    types: Vec<ProjectType>,
    purchases: Vec<Purchase>,
    settings: &[String],
    evidence: &Evidence,
) -> Result<CatalogDetail, Box<Error>> {
    let [minimum, maximum, projects, checkout] = settings else {
        return Err(error(op, "", "invalid project configuration", evidence));
    };
    let number = |value: &String| {
        value
            .parse::<i64>()
            .ok()
            .filter(|num| *num > 0 && value.bytes().all(|byte| byte.is_ascii_digit()))
    };
    let (Some(min_quota), Some(max_quota), Some(max_projects)) =
        (number(minimum), number(maximum), number(projects))
    else {
        return Err(error(op, "", "invalid project configuration", evidence));
    };
    if min_quota > max_quota {
        return Err(error(op, "", "inconsistent quota limits", evidence));
    }
    let iam_checkout = match checkout.as_str() {
        "true" => true,
        "false" => false,
        _ => {
            return Err(error(
                op,
                "",
                "invalid configuration enable_iam_checkout",
                evidence,
            ));
        }
    };
    let mut checked_types = types.clone();
    if checked_types.iter().any(|row| {
        evidence.text_reflects(&row.name)
            || row
                .billable_resources
                .iter()
                .any(|resource| evidence.text_reflects(&resource.price_key))
    }) || !checked_types.redact(evidence)
    {
        return Err(error(
            op,
            "InvalidResponse",
            "invalid catalog response; body withheld",
            evidence,
        ));
    }
    let selection = StorageCatalog {
        types: types
            .iter()
            .map(|row| StorageType {
                id: row.id,
                name: row.name.clone(),
                title: row.title.clone(),
                status: row.status,
                allow_period: row.allow_period.clone(),
                billable_resources: row
                    .billable_resources
                    .iter()
                    .map(|resource| StorageResource {
                        id: resource.id,
                        name: resource.name.clone(),
                        price_key: resource.price_key.clone(),
                        purchase_type_id: resource.purchase_type_id,
                        project_type_id: resource.project_type_id,
                        period: resource.period,
                    })
                    .collect(),
            })
            .collect(),
        purchases: purchases
            .into_iter()
            .map(|row| StoragePurchase {
                id: row.id,
                name: row.name,
                title: row.title,
                status: row.status,
            })
            .collect(),
        min_quota,
        max_quota,
        max_projects,
        iam_checkout,
    };
    Ok(CatalogDetail { types, selection })
}

pub(super) fn monthly<'a>(
    op: &'static str,
    catalog: &'a StorageCatalog,
) -> Result<Option<&'a StoragePurchase>, Box<Error>> {
    crate::quote::catalog::storage::monthly(&catalog.purchases)
        .map_err(|()| invalid_input(&format!("{op}: ambiguous or invalid monthly purchase")))
}

pub(super) fn resolve(
    op: &'static str,
    catalog: &StorageCatalog,
    name: &str,
    quota: i64,
    evidence: &Evidence,
) -> Result<Spec, Box<Error>> {
    if quota < catalog.min_quota || quota > catalog.max_quota {
        let (bound, amount) = if quota < catalog.min_quota {
            ("at least", catalog.min_quota)
        } else {
            ("at most", catalog.max_quota)
        };
        let detail = format!("{op}: QuotaGB must be {bound} {amount} GB");
        return Err(invalid_input(if evidence.text_reflects(&detail) {
            "QuotaGB is outside the region limits"
        } else {
            &detail
        }));
    }
    let (purchase, project) = catalog.resolve(name, quota).ok_or_else(|| {
        invalid_input(&format!(
            "{op}: unavailable or ambiguous project type, purchase, or quota"
        ))
    })?;
    Ok(Spec {
        quota,
        purchase,
        project,
    })
}

pub(super) fn validate_quote_input(
    op: &'static str,
    input: &CreateProjectInput,
) -> Result<(), Box<Error>> {
    let message = if input.type_name.is_empty() {
        "requires Type"
    } else if input.quota_gb == 0 {
        "requires QuotaGB"
    } else if input.quota_gb < 0 {
        ": QuotaGB must be positive"
    } else {
        return Ok(());
    };
    let separator = if message.starts_with(':') { "" } else { " " };
    Err(invalid_input(&format!("{op}{separator}{message}")))
}

fn decode_quote(
    op: &'static str,
    raw: Option<&RawValue>,
    evidence: &Evidence,
) -> Result<(QuoteCreateProjectOutput, bool), Box<Error>> {
    let invalid = || error(op, "", "quote response had no valid price", evidence);
    let raw = raw.ok_or_else(invalid)?;
    #[derive(Deserialize)]
    struct Amount<'a> {
        #[serde(rename = "optimumPrice")]
        optimum: Option<Field<f64>>,
        #[serde(borrow, rename = "propertiesPrice")]
        properties: Option<&'a RawValue>,
    }
    let fields: Amount<'_> = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    let amount = fields.optimum.ok_or_else(invalid)?.0;
    let mut output: QuoteCreateProjectOutput =
        serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    if amount <= 0.0 {
        return Err(Box::new(Error::new(ErrorClass::Unpriced)));
    }
    output.monthly_price = amount;
    output.total_price = amount;
    output.currency = "VND".into();
    if !output.redact(evidence) {
        return Err(invalid());
    }
    Ok((output, fields.properties.is_some()))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct GoQuote<'a> {
    optimum_price: f64,
    original_price: f64,
    discount_price: f64,
    discount_percent: Option<f64>,
    properties: Option<Vec<GoProperty<'a>>>,
    monthly_price: f64,
    total_price: f64,
    currency: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GoProperty<'a> {
    optimum_price: f64,
    monthly_price: f64,
    discount_percent: Option<f64>,
    name: Option<&'a str>,
    description: Option<&'a str>,
}

impl<'a> GoQuote<'a> {
    fn new(quote: &'a QuoteCreateProjectOutput, has_properties: bool) -> Self {
        Self {
            optimum_price: quote.optimum_price,
            original_price: quote.original_price,
            discount_price: quote.discount_price,
            discount_percent: quote.discount_percent,
            properties: has_properties.then(|| {
                quote
                    .properties
                    .iter()
                    .map(|property| GoProperty {
                        optimum_price: property.optimum_price,
                        monthly_price: property.monthly_price,
                        discount_percent: property.discount_percent,
                        name: property.name.as_deref(),
                        description: property.description.as_deref(),
                    })
                    .collect()
            }),
            monthly_price: quote.monthly_price,
            total_price: quote.total_price,
            currency: &quote.currency,
        }
    }

    fn write(&self, writer: &mut ScanWriter<'_>) -> serde_json::Result<()> {
        self.serialize(&mut serde_json::Serializer::with_formatter(
            writer,
            crate::quote::go_marshal::GoMarshal,
        ))
    }
}

#[derive(Debug, Serialize)]
struct QuoteOperands {
    wire: Box<RawValue>,
    quote: QuoteCreateProjectOutput,
    #[serde(skip)]
    decision: Option<PriceOperands>,
}

#[derive(Debug)]
struct PriceOperands {
    charge: f64,
    cap: f64,
    spellings: [String; 5],
}

impl PriceOperands {
    fn new(charge: f64, cap: f64) -> Self {
        Self {
            charge,
            cap,
            spellings: [
                format!("{charge:.0}"),
                format!("{cap:.0}"),
                crate::output_number::fixed_two(charge),
                crate::output_number::fixed_two(cap),
                format!("{charge:.0} {cap:.0}"),
            ],
        }
    }
}

impl PublicOutput for PriceOperands {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.charge.public_reflects(scan, identifier)
            || self.cap.public_reflects(scan, identifier)
            || self
                .spellings
                .iter()
                .any(|value| value.public_reflects(scan, identifier))
    }
}

impl PublicOutput for QuoteOperands {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.wire.public_reflects(scan, identifier)
            || self.quote.public_reflects(scan, identifier)
            || self.decision.public_reflects(scan, identifier)
    }
}

fn quote_wire(
    op: &'static str,
    quote: &QuoteCreateProjectOutput,
    has_properties: bool,
    evidence: &Evidence,
) -> Result<Box<RawValue>, Box<Error>> {
    let invalid = || {
        error(
            op,
            "InvalidResponse",
            "quote response had no valid price",
            evidence,
        )
    };
    let budget = active_budget().unwrap_or_else(|| ScanBudget::new(0));
    let mut writer = ScanWriter::new(&budget);
    GoQuote::new(quote, has_properties)
        .write(&mut writer)
        .map_err(|_| invalid())?;
    serde_json::from_slice(writer.bytes()).map_err(|_| invalid())
}

#[cfg(test)]
mod quote_spelling_tests {
    use super::*;

    #[test]
    fn go_quote_uses_go_numbers_and_html_escapes() {
        let quote = QuoteCreateProjectOutput {
            optimum_price: 25.0,
            properties: vec![super::super::ProjectPriceProperty {
                name: Some("<>&".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let budget = ScanBudget::new(0);
        let mut output = ScanWriter::new(&budget);
        GoQuote::new(&quote, true).write(&mut output).unwrap();
        let text = std::str::from_utf8(output.bytes()).unwrap();
        assert!(text.starts_with(r#"{"OptimumPrice":25,"OriginalPrice":0,"#));
        assert!(text.contains(r#""name":"\u003c\u003e\u0026""#));
    }
}
