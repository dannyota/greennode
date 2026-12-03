use serde::Serialize;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

use super::Project;
use super::catalog::Spec;
use crate::wire::product::options::PathIds;
use crate::wire::strict_json::{Shape, ShapeField, validate_canonical_shape};

/// A submitted order requires payment reconciliation in the console.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PaymentRequired;
/// The project cannot be deleted while it contains buckets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ProjectNotEmpty;

/// Confirmed project identity and the prices quoted for its order.
#[derive(Clone, PartialEq, Serialize)]
pub struct CreateProjectOutput {
    /// Project details once a read confirms identity.
    #[serde(rename = "Project")]
    pub project: Option<Project>,
    /// Order identifier when known.
    #[serde(rename = "OrderID")]
    pub order_id: String,
    /// Quoted monthly price in VND.
    #[serde(rename = "MonthlyPrice")]
    pub monthly_price: f64,
    /// Quoted total for the term in VND.
    #[serde(rename = "TotalPrice")]
    pub total_price: f64,
}

/// Selects a vStorage project for deletion.
#[derive(Clone)]
pub struct DeleteProjectInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
    /// Whether to return after the server acknowledges the delete.
    pub no_wait: bool,
}

impl DeleteProjectInput {
    /// Selects a project with the configured region and waits for confirmation.
    pub fn new(project_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
            no_wait: false,
        }
    }
}

/// Acknowledgement of project deletion.
#[derive(Clone, Copy, Default, Serialize)]
pub struct DeleteProjectOutput {}

crate::wire::product::output::public_fields!(CreateProjectOutput {
    project,
    order_id,
    monthly_price,
    total_price
});
crate::wire::product::output::public_fields!(DeleteProjectOutput {});

pub(in crate::storage) struct ProjectRecord {
    pub(in crate::storage) project: Project,
    pub(in crate::storage) fields: BTreeMap<String, Box<RawValue>>,
    pub(super) exact_quota: Option<i64>,
}

impl serde::Serialize for ProjectRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.project.serialize(serializer)
    }
}

impl crate::wire::product::output::PublicOutput for ProjectRecord {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.project.public_reflects(scan, identifier)
    }
}

impl std::fmt::Debug for ProjectRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProjectRecord")
    }
}

impl ProjectRecord {
    pub(in crate::storage) fn decode(raw: &RawValue) -> Option<Self> {
        let text = raw.get();
        validate_canonical_shape(text.as_bytes(), &PROJECT_FIELDS, text.len()).ok()?;
        let fields: BTreeMap<String, Box<RawValue>> = serde_json::from_str(text).ok()?;
        let exact_quota = fields
            .get("totalQuota")
            .and_then(|raw| exact_integer(raw.get()));
        Some(Self {
            project: serde_json::from_str(text).ok()?,
            fields,
            exact_quota,
        })
    }

    pub(super) fn matches(&self, region: &str, name: &str, spec: Spec) -> bool {
        let row = &self.project;
        [
            "projectId",
            "projectName",
            "regionId",
            "projectType",
            "purchaseTypeId",
            "totalQuota",
            "status",
        ]
        .into_iter()
        .all(|key| {
            self.fields
                .get(key)
                .is_some_and(|value| value.get() != "null")
        }) && PathIds::Strict.allows(&row.id)
            && row.name == name
            && row.region_id == region
            && row.project_type == spec.project
            && row.purchase_type_id == spec.purchase
            && self.exact_quota == Some(spec.quota)
    }
}

const fn member(name: &'static str) -> ShapeField<'static> {
    ShapeField {
        name,
        shape: Shape::Any,
    }
}
const PROJECT_FIELDS: Shape<'static> = Shape::Object(&[
    member("projectId"),
    member("projectName"),
    member("regionId"),
    member("regionName"),
    member("status"),
    member("totalQuota"),
    member("startTime"),
    member("endTime"),
    member("period"),
    member("projectType"),
    member("projectTypeName"),
    member("purchaseTypeId"),
    member("purchaseTypeName"),
    member("enableAutoRenew"),
    member("autoRenewPeriod"),
    member("redirectUrl"),
]);

fn exact_integer(raw: &str) -> Option<i64> {
    if raw.len() > 128 || !matches!(raw.as_bytes().first(), Some(b'-' | b'0'..=b'9')) {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    if !(-128..=128).contains(&exponent) {
        return None;
    }
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = whole.bytes().chain(fraction.bytes());
    let shift = exponent - i32::try_from(fraction.len()).ok()?;
    let keep = (whole.len() + fraction.len()).saturating_sub(shift.min(0).unsigned_abs() as usize);
    if digits.clone().skip(keep).any(|digit| digit != b'0') {
        return None;
    }
    let zeros = std::iter::repeat_n(b'0', usize::try_from(shift.max(0)).ok()?);
    let number = digits
        .take(keep)
        .chain(zeros)
        .try_fold(0_i64, |sum, digit| {
            let digit = digit.checked_sub(b'0')?;
            sum.checked_mul(10)?.checked_sub(i64::from(digit))
        })?;
    if negative {
        Some(number)
    } else {
        number.checked_neg()
    }
}

crate::error::debug_record!(PaymentRequired unit);
crate::error::debug_record!(ProjectNotEmpty unit);
crate::error::debug_record!(DeleteProjectInput {
    region,
    project_id,
    no_wait
});
