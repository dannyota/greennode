//! Account-level monitoring reads.

#![allow(
    clippy::result_large_err,
    reason = "SDK methods return Failure with the typed output"
)]

mod alarms;
mod channel_writes;
mod channels;
mod check_alarm;
mod check_writes;
mod checks;
mod dashboards;
mod history;
mod inventory;
mod log_alarm_body;
mod log_alarm_writes;
mod log_project_writes;
mod log_projects;
mod mutation;
mod privacy;
mod quota;
mod raw_json;
mod response_times;
mod settlement;
mod timestamp;
mod wire;
pub(crate) use wire::response_read_failure;

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Config;
use crate::config::Session;
use crate::model::wire::{Field, WireField};
use crate::wire::product::evidence::Evidence;

pub use alarms::*;
pub use channel_writes::*;
pub use channels::*;
pub use check_alarm::*;
pub use check_writes::*;
pub use checks::*;
pub use dashboards::*;
pub use history::*;
pub use log_alarm_writes::*;
pub use log_project_writes::*;
pub use log_projects::*;
pub use mutation::WriteError;
pub use quota::*;
pub use response_times::*;

/// Monitor client with authentication shared by the configuration.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    check_gates: Arc<check_writes::CheckGates>,
    quota_ledger: Arc<quota::QuotaLedger>,
    quota_read_only: Option<String>,
}

impl Client {
    /// Creates a Monitor client without sending a request.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
            check_gates: Arc::default(),
            quota_ledger: Arc::default(),
            quota_read_only: config.profile_setting("read_only").map(str::to_owned),
        }
    }
}

/// A typed response field whose value may be a reflected credential.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResponseField<T> {
    /// The response value was safe to retain.
    Value(T),
    /// The response value matched credential material.
    Redacted,
}

crate::error::debug_record!(ResponseField<T>; Value, Redacted);

impl<T: crate::wire::product::output::PublicOutput> crate::wire::product::output::PublicOutput
    for ResponseField<T>
{
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        match self {
            Self::Value(value) => value.public_reflects(scan, identifier),
            Self::Redacted => false,
        }
    }
}

impl<T: Default> Default for ResponseField<T> {
    fn default() -> Self {
        Self::Value(T::default())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ResponseField<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        T::deserialize(input).map(Self::Value)
    }
}

impl<T: Serialize> Serialize for ResponseField<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Value(value) => value.serialize(serializer),
            Self::Redacted => serializer.serialize_str("<redacted>"),
        }
    }
}

impl<T: WireField> WireField for ResponseField<T> {
    fn read<'de, D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Field::<T>::deserialize(input).map(|field| Self::Value(field.0))
    }

    fn redact(&mut self, evidence: &Evidence) -> bool {
        if let Self::Value(value) = self
            && !value.redact(evidence)
        {
            *self = Self::Redacted;
        }
        !matches!(self, Self::Redacted) || !evidence.text_reflects("<redacted>")
    }
}

fn credit_inputs(inputs: &[&str]) {
    if let Some(budget) = crate::wire::product::response::active_budget() {
        budget.credit(
            inputs
                .iter()
                .fold(0usize, |total, input| total.saturating_add(input.len())),
        );
    }
}

fn clean_key(evidence: &Evidence, key: &str) -> Option<bool> {
    match evidence.text_screen(key) {
        crate::wire::product::response::Screen::Indeterminate => None,
        screen => Some(screen.is_clean()),
    }
}

fn retain_safe_keys<T>(
    map: &mut std::collections::BTreeMap<String, T>,
    evidence: &Evidence,
) -> bool {
    let mut complete = true;
    map.retain(|key, _| {
        if !complete {
            return true;
        }
        let keep = clean_key(evidence, key);
        complete = keep.is_some();
        keep.unwrap_or(true)
    });
    complete
}

const GO_REDACTED: &str = "[redacted]";

pub(crate) fn withholds_credential_key(text: &str) -> bool {
    if crate::wire::product::response::active_budget()
        .is_some_and(|budget| !budget.charge(text.len()))
    {
        return true;
    }
    const KEY: &[u8] = b"clientsecret";
    const PREFIX: [usize; KEY.len()] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
    let mut matched = 0;
    for byte in text.chars().filter_map(crate::go_text::credential_key_byte) {
        while matched > 0 && byte != KEY[matched] {
            matched = PREFIX[matched - 1];
        }
        if byte == KEY[matched] {
            matched += 1;
            if matched == KEY.len() {
                return true;
            }
        }
    }
    false
}

pub(crate) fn redact_credential_key(text: &mut String) {
    if withholds_credential_key(text) {
        *text = GO_REDACTED.into();
    }
}

fn redact_provider_text(text: &mut String, evidence: &Evidence) -> bool {
    redact_credential_key(text);
    text.redact(evidence)
}

#[cfg(test)]
mod tests {
    use super::ResponseField;
    use crate::Secret;
    use crate::model::wire::WireField;
    use crate::wire::product::evidence::Evidence;

    #[test]
    fn numeric_response_redacts_encoded_credential() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&Secret::new("abc"));
        let mut field = ResponseField::Value(616263_i64);
        assert!(field.redact(&evidence));
        assert_eq!(field, ResponseField::Redacted);
    }
}
