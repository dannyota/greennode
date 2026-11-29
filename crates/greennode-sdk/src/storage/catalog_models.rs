use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::List;
use crate::model::wire::{WireField, model};
use crate::wire::product::{
    evidence::Evidence,
    output::{FieldScan, PublicOutput},
};

/// Selects the region for regional vStorage package types.
#[derive(Clone, Default)]
pub struct ListProjectTypesInput {
    /// The name or ID found in the account's vStorage region catalog.
    pub region: String,
}

/// Regional package types and their offers.
pub type ListProjectTypesOutput = List<ProjectType>;

/// Selects a one-month vStorage package.
#[derive(Clone)]
pub struct CreateProjectInput {
    /// The name or ID from the account's vStorage region catalog.
    pub region: String,
    /// Project name for an order.
    pub name: String,
    /// Exact catalog package type name.
    pub type_name: String,
    /// A quota in integral GB within regional bounds.
    pub quota_gb: i64,
    /// Maximum VND price for an order.
    pub max_price: f64,
    /// Whether to return before waiting for an order to settle.
    pub no_wait: bool,
}

impl CreateProjectInput {
    /// Selects the package type and quota in the configured region.
    pub fn new(type_name: impl Into<String>, quota_gb: i64) -> Self {
        Self {
            region: String::new(),
            name: String::new(),
            type_name: type_name.into(),
            quota_gb,
            max_price: 0.0,
            no_wait: false,
        }
    }
}

/// Unmodeled JSON metadata supplied with a project type.
#[derive(Clone, Default)]
pub struct CatalogMetadata(Option<Box<RawValue>>);

impl CatalogMetadata {
    /// Returns the provider's raw JSON, when supplied.
    pub fn raw_json(&self) -> Option<&str> {
        self.0.as_deref().map(RawValue::get)
    }
}

impl PartialEq for CatalogMetadata {
    fn eq(&self, other: &Self) -> bool {
        self.raw_json() == other.raw_json()
    }
}

impl Serialize for CatalogMetadata {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(raw) => raw.serialize(serializer),
            None => <[(); 0]>::default().serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for CatalogMetadata {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Box::<RawValue>::deserialize(deserializer).map(|raw| Self(Some(raw)))
    }
}

impl WireField for CatalogMetadata {
    fn read<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::deserialize(deserializer)
    }

    fn redact(&mut self, evidence: &Evidence) -> bool {
        !self.public_reflects(&FieldScan::new(evidence), false)
    }
}

impl PublicOutput for CatalogMetadata {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        self.0.public_reflects(scan, identifier)
    }
}

model! {
    @ true;
    /// Catalog metadata and regional package prices.
    pub struct ProjectType {
        /// Project type identifier.
        id: i64 => "id", "ID";
        /// Project type name.
        name: String => "name", "Name";
        /// Display title.
        title: String => "title", "Title";
        /// Catalog group.
        group: String => "group", "Group";
        /// Provider status.
        status: i64 => "status", "Status";
        /// Storage policy from the storage class.
        storage_policy: String => "storagePolicy", "StoragePolicy";
        /// Raw storage class configuration.
        storage_class: CatalogMetadata => "storageClass", "StorageClass";
        /// Supported terms in months.
        allow_period: Vec<i64> => "allowPeriod", "AllowPeriod";
        /// Associated SKUs.
        sku: Vec<String> => "sku", "SKU";
        /// Raw SKU mappings.
        sku_mappings: CatalogMetadata => "skuMappings", "SKUMappings";
        /// Raw billing metadata.
        billing_unit_price: CatalogMetadata => "billingUnitPrice", "BillingUnitPrice";
        /// English description.
        description_en: Option<String> => "descriptionEn", "DescriptionEn";
        /// Vietnamese description.
        description_vi: Option<String> => "descriptionVi", "DescriptionVi";
        /// Billing choices.
        billable_resources: Vec<ProjectBillableResource> => "billableResources", "BillableResources";
        /// Catalog order value.
        order: Option<i64> => "order", "Order";
        /// Whether this is a default type.
        is_default: Option<bool> => "isDefault", "IsDefault";
        /// Regional package offers.
        offers: Vec<ProjectOffer> => "offers", "Offers";
    }
}

model! {
    @ true;
    /// A catalog billing option for a project type.
    pub struct ProjectBillableResource {
        /// Billable resource identifier.
        id: i64 => "id", "ID";
        /// Billing option name.
        name: String => "name", "Name";
        /// Provider price key.
        price_key: String => "priceKey", "PriceKey";
        /// Purchase type identifier.
        purchase_type_id: i64 => "purchaseTypeId", "PurchaseTypeID";
        /// Project type identifier.
        project_type_id: i64 => "projectTypeId", "ProjectTypeID";
        /// Term in months, when present.
        period: Option<i64> => "period", "Period";
    }
}

model! {
    @ true;
    /// An offer priced at the minimum package quota.
    pub struct ProjectOffer {
        /// Purchase type identifier.
        purchase_type_id: i64 => "PurchaseTypeID", "PurchaseTypeID";
        /// Catalog purchase title.
        purchase_type_name: String => "PurchaseTypeName", "PurchaseTypeName";
        /// Provider price key.
        price_key: String => "PriceKey", "PriceKey";
        /// Term in months, when present.
        period: Option<i64> => "Period", "Period";
        /// Minimum quota in GB.
        min_quota_gb: i64 => "MinQuotaGB", "MinQuotaGB";
        /// Maximum quota in GB.
        max_quota_gb: i64 => "MaxQuotaGB", "MaxQuotaGB";
        /// Quota increment, when known.
        step_quota_gb: Option<i64> => "StepQuotaGB", "StepQuotaGB";
        /// Size of the quoted package.
        quoted_quota_gb: i64 => "QuotedQuotaGB", "QuotedQuotaGB";
        /// Monthly quoted price.
        monthly_price: f64 => "MonthlyPrice", "MonthlyPrice";
        /// Quoted currency.
        currency: String => "Currency", "Currency";
    }
}

model! {
    @ true;
    /// One property from the project price response.
    pub struct ProjectPriceProperty {
        /// Best property price.
        optimum_price: f64 => "optimumPrice", "OptimumPrice";
        /// Property price per month.
        monthly_price: f64 => "monthlyPrice", "MonthlyPrice";
        /// Reported discount percentage.
        discount_percent: Option<f64> => "discountPercent", "DiscountPercent";
        /// Property name.
        name: Option<String> => "name", "Name";
        /// Property description.
        description: Option<String> => "description", "Description";
    }
}

model! {
    @ true;
    /// The quote for a one-month vStorage package.
    pub struct QuoteCreateProjectOutput {
        /// Best available price.
        optimum_price: f64 => "optimumPrice", "OptimumPrice";
        /// Original price.
        original_price: f64 => "originalPrice", "OriginalPrice";
        /// Reported discount amount.
        discount_price: f64 => "discountPrice", "DiscountPrice";
        /// Reported discount percentage.
        discount_percent: Option<f64> => "discountPercent", "DiscountPercent";
        /// Price properties.
        properties: Vec<ProjectPriceProperty> => "propertiesPrice", "Properties";
        /// Monthly price.
        monthly_price: f64 => "monthlyPrice", "MonthlyPrice";
        /// Price for the one-month term.
        total_price: f64 => "totalPrice", "TotalPrice";
        /// Quote currency.
        currency: String => "currency", "Currency";
    }
}

crate::error::debug_record!(ListProjectTypesInput { region });
crate::error::debug_record!(CreateProjectInput {
    region,
    name,
    type_name,
    quota_gb,
    max_price,
    no_wait
});
crate::error::debug_record!(CatalogMetadata => |self, f| { f.debug_tuple("CatalogMetadata").field(&self.0).finish() });
