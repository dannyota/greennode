use crate::monitor::Quota;

use super::super::super::output;

/// Disables an Email or SMS quota's auto-renew setting.
#[derive(Clone)]
pub struct SetNotificationQuotaAutoRenewInput {
    /// Email or SMS.
    pub kind: String,
    /// Explicit desired setting. Only false is supported.
    pub enabled: bool,
    /// Maximum quoted price.
    pub max_price: f64,
    /// Optional guard for the current quota ID.
    pub expected_quota_id: String,
}

crate::error::debug_record!(SetNotificationQuotaAutoRenewInput {
    kind,
    enabled,
    max_price,
    expected_quota_id
});
impl SetNotificationQuotaAutoRenewInput {
    /// Selects a notification quota and its desired setting.
    pub fn new(kind: impl Into<String>, enabled: bool) -> Self {
        Self {
            kind: kind.into(),
            enabled,
            max_price: 0.0,
            expected_quota_id: String::new(),
        }
    }
}

/// Enables auto-renew on an eligible free synthetic quota.
#[derive(Clone)]
pub struct SetSyntheticQuotaAutoRenewInput {
    /// Explicit desired setting. Only true is supported.
    pub enabled: bool,
    /// Maximum quoted price.
    pub max_price: f64,
    /// Optional guard for the current quota ID.
    pub expected_quota_id: String,
}

crate::error::debug_record!(SetSyntheticQuotaAutoRenewInput {
    enabled,
    max_price,
    expected_quota_id
});
impl SetSyntheticQuotaAutoRenewInput {
    /// Supplies the explicit desired setting.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            max_price: 0.0,
            expected_quota_id: String::new(),
        }
    }
}

/// Deletes an active notification quota with auto-renew and POC off.
#[derive(Clone)]
pub struct DeleteNotificationQuotaInput {
    /// Email or SMS.
    pub kind: String,
    /// Requests purge, which is unsupported.
    pub purge: bool,
    /// Optional guard for the current quota ID.
    pub expected_quota_id: String,
}

crate::error::debug_record!(DeleteNotificationQuotaInput {
    kind,
    purge,
    expected_quota_id
});
impl DeleteNotificationQuotaInput {
    /// Selects the notification quota kind to delete.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            purge: false,
            expected_quota_id: String::new(),
        }
    }
}

/// Deletes a synthetic quota and its associated checks.
#[derive(Clone)]
pub struct DeleteSyntheticQuotaInput {
    /// Required guard for the current quota ID.
    pub expected_quota_id: String,
    /// Requests purge, which is unsupported.
    pub purge: bool,
}

crate::error::debug_record!(DeleteSyntheticQuotaInput {
    expected_quota_id,
    purge
});
impl DeleteSyntheticQuotaInput {
    /// Supplies the required quota identity guard.
    pub fn new(expected_quota_id: impl Into<String>) -> Self {
        Self {
            expected_quota_id: expected_quota_id.into(),
            purge: false,
        }
    }
}

output! {
    /// Frozen quota and outcome of changing auto-renew.
    struct SetQuotaAutoRenewOutput {
        /// Intended quota snapshot.
        quota:Option<Quota> =>"Quota",
        /// Latest stage reached by the attempt.
        stage:String=>"Stage",
        /// Whether a read confirmed the requested setting.
        changed:bool=>"Changed",
    }
}
output! {
    /// Frozen quota and outcome of deleting it.
    struct DeleteQuotaOutput {
        /// Intended quota snapshot.
        quota:Option<Quota> =>"Quota",
        /// Latest stage reached by the attempt.
        stage:String=>"Stage",
        /// Whether the quota was purged.
        purged:bool=>"Purged",
    }
}
/// Outcome of setting notification auto-renew.
pub type SetNotificationQuotaAutoRenewOutput = SetQuotaAutoRenewOutput;
/// Outcome of setting synthetic auto-renew.
pub type SetSyntheticQuotaAutoRenewOutput = SetQuotaAutoRenewOutput;
/// Outcome of deleting a notification quota.
pub type DeleteNotificationQuotaOutput = DeleteQuotaOutput;
/// Outcome of deleting a synthetic quota.
pub type DeleteSyntheticQuotaOutput = DeleteQuotaOutput;
