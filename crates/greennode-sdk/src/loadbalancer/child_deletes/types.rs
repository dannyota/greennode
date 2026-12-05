use super::*;

/// Identifies a pool to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeletePoolInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Target pool identifier.
    pub pool_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeletePoolInput {
    load_balancer_id,
    pool_id,
    no_wait
});

/// A pool delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeletePoolOutput {}

crate::wire::product::output::public_fields!(DeletePoolOutput {});

/// Identifies a listener to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeleteListenerInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Target listener identifier.
    pub listener_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteListenerInput {
    load_balancer_id,
    listener_id,
    no_wait
});

/// A listener delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeleteListenerOutput {}

crate::wire::product::output::public_fields!(DeleteListenerOutput {});

/// Identifies a policy to delete and controls confirmation.
#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(Serialize))]
pub struct DeletePolicyInput {
    /// Parent load balancer identifier.
    pub load_balancer_id: String,
    /// Parent listener identifier.
    pub listener_id: String,
    /// Target policy identifier.
    pub policy_id: String,
    /// Returns after the provider accepts the delete.
    pub no_wait: bool,
}

crate::error::debug_record!(DeletePolicyInput {
    load_balancer_id,
    listener_id,
    policy_id,
    no_wait
});

/// A policy delete has no output fields.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeletePolicyOutput {}

crate::wire::product::output::public_fields!(DeletePolicyOutput {});
