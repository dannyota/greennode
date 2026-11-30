use serde::{Serialize, Serializer};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Selects a project and an optional price preview period.
#[derive(Clone)]
pub struct GetProjectAutoRenewInput {
    /// vStorage project identifier.
    pub project_id: String,
    /// vStorage region name. An empty name uses the configured region.
    pub region: String,
    /// Optional preview period of 1, 3, 6, or 12 months.
    pub period_months: Option<i64>,
}

impl GetProjectAutoRenewInput {
    /// Selects a project with the configured region and automatic preview period.
    pub fn new(project_id: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
            region: String::new(),
            period_months: None,
        }
    }
}

/// Selects a project, a target renewal setting, and a quote cap.
#[derive(Clone)]
pub struct PutProjectAutoRenewInput {
    /// vStorage project identifier.
    pub project_id: String,
    /// vStorage region name. An empty name uses the configured region.
    pub region: String,
    /// Explicitly enables or disables renewal.
    pub enabled: Option<bool>,
    /// Optional target period of 1, 3, 6, or 12 months, used only when enabling.
    pub period_months: Option<i64>,
    /// Maximum estimated charge in VND for an enable or period change.
    pub max_price: f64,
}

impl PutProjectAutoRenewInput {
    /// Sets a target with the configured region, automatic period, and zero cap.
    pub fn new(project_id: impl Into<String>, enabled: bool) -> Self {
        Self {
            project_id: project_id.into(),
            region: String::new(),
            enabled: Some(enabled),
            period_months: None,
            max_price: 0.0,
        }
    }
}

/// Joined storage and billing renewal state, with a price preview when available.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GetProjectAutoRenewOutput {
    /// Last joined observation.
    pub state: Option<ProjectAutoRenew>,
}

/// The observed renewal state after attempting to set it.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PutProjectAutoRenewOutput {
    /// Last joined observation, if one was obtained.
    pub state: Option<ProjectAutoRenew>,
    /// Whether a sent setting was confirmed by both inventories.
    pub changed: bool,
}

/// Joins regional project identity with central billing state and a price estimate.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ProjectAutoRenew {
    /// vStorage project identifier.
    #[serde(rename = "ProjectID")]
    pub project_id: String,
    /// Regional catalog name.
    pub region: String,
    /// Project display name.
    pub project_name: String,
    /// End of the billed term in epoch milliseconds.
    pub end_billing_time: i64,
    /// End of the billed term in UTC.
    #[serde(serialize_with = "timestamp")]
    pub end_time: OffsetDateTime,
    /// Renewal mode reported by billing.
    pub renew_type: String,
    /// Whether renewal is enabled, when the mode is known.
    pub enabled: Option<bool>,
    /// Configured renewal term when enabled.
    pub period_months: Option<i64>,
    /// Term used for the price preview.
    pub quote_period_months: i64,
    /// Current monthly project quote in VND, including VAT.
    pub monthly_price: Option<f64>,
    /// Estimated renewal charge for the preview period.
    pub quoted_renewal_charge: Option<f64>,
    /// Estimated charge for the configured period when renewal is enabled.
    pub next_charge: Option<f64>,
    /// Quote currency when pricing is available.
    pub currency: String,
    /// Whether the price was quoted or unavailable.
    pub price_status: String,
    /// Stable category for unavailable pricing, or an empty string on success.
    pub price_error_code: String,
}

fn timestamp<S: Serializer>(value: &OffsetDateTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.format(&Rfc3339).map_err(serde::ser::Error::custom)?)
}

crate::error::debug_record!(GetProjectAutoRenewInput {
    project_id,
    region,
    period_months
});
crate::error::debug_record!(PutProjectAutoRenewInput {
    project_id,
    region,
    enabled,
    period_months,
    max_price
});
crate::wire::product::output::public_fields!(GetProjectAutoRenewOutput { state });
crate::wire::product::output::public_fields!(PutProjectAutoRenewOutput { state, changed });
crate::wire::product::output::public_fields!(ProjectAutoRenew {
    project_id,
    region,
    project_name,
    end_billing_time,
    end_time,
    renew_type,
    enabled,
    period_months,
    quote_period_months,
    monthly_price,
    quoted_renewal_charge,
    next_charge,
    currency,
    price_status,
    price_error_code
});
