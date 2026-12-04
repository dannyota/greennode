use std::collections::BTreeMap;

use serde_json::value::RawValue;

use super::super::{
    Client, ResponseField,
    wire::{Family, failure},
};
use super::quotes::usage;
use super::status::{Quota, decode_quota};
use super::wire::{Object, Reader};
use super::{Screen, output};
use crate::wire::product::evidence::Evidence;
use crate::{Error, Failure, RequestContext};

macro_rules! kind_input {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone)]
        pub struct $name {
            /// Notification quota kind, matched case insensitively.
            pub kind: String,
        }

        crate::error::debug_record!($name { kind });
        impl $name {
            /// Selects the notification quota kind.
            pub fn new(kind: impl Into<String>) -> Self {
                Self { kind: kind.into() }
            }
        }
    };
}

kind_input!(
    /// Selects the Email or SMS quota to read.
    GetNotificationQuotaInput
);
kind_input!(
    /// Selects the Email quota usage to read.
    GetNotificationQuotaUsageInput
);

output! {
    /// The selected notification quota.
    struct GetNotificationQuotaOutput {
        /// Quota returned by the provider.
        quota: Quota => "Quota",
    }
}

output! {
    /// The selected notification quota usage.
    struct GetNotificationQuotaUsageOutput {
        /// Number of messages used and provider descriptions.
        usage: QuotaUsageDetail => "Usage",
    }
}

output! {
    /// Detailed usage for a Monitor quota.
    struct QuotaUsageDetail {
        /// Synthetic counters when reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        counts: Option<super::usage::UsageCounts> => "Counts",
        /// Amount of quota used.
        amount: ResponseField<i64> => "Amount",
        /// Provider descriptions keyed by field.
        descriptions: BTreeMap<String, UsageDescription> => "Descriptions",
    }
}

output! {
    /// Describes a usage field returned by the provider.
    struct UsageDescription {
        /// Display name.
        name: String => "Name",
        /// Description of what the field measures.
        specs: String => "Specs",
        /// Unit of measurement.
        unit: String => "Unit",
    }
}

impl Client {
    /// Reads the account's Email or SMS quota.
    pub async fn get_notification_quota(
        &self,
        ctx: &RequestContext,
        input: GetNotificationQuotaInput,
    ) -> Result<GetNotificationQuotaOutput, Failure<GetNotificationQuotaOutput>> {
        crate::wire::product::exit::finish!("monitor.GetNotificationQuota", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; kind);
            const OP: &str = "monitor.GetNotificationQuota";
            let kind = notification_kind(OP, &input.kind).map_err(failure)?;
            let mut reader = notification_reader(self, ctx, OP);
            let route = kind.quota_route();
            let quota = reader
                .get_projected(route, &[], decode_quota)
                .await
                .map_err(failure)?
                .into_model();
            if [&quota.id, &quota.package_id]
                .into_iter()
                .any(|id| reader.evidence.id_reflects(id))
            {
                return Err(failure(reader.invalid()));
            }
            let mut output = GetNotificationQuotaOutput { quota };
            if !output.screen(&reader.evidence) {
                return Err(failure(reader.invalid()));
            }
            Ok(output)
        }; monitor)
    }

    /// Reads the number of messages charged against the Email notification quota.
    pub async fn get_notification_quota_usage(
        &self,
        ctx: &RequestContext,
        input: GetNotificationQuotaUsageInput,
    ) -> Result<GetNotificationQuotaUsageOutput, Failure<GetNotificationQuotaUsageOutput>> {
        crate::wire::product::exit::finish!("monitor.GetNotificationQuotaUsage", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; kind);
            const OP: &str = "monitor.GetNotificationQuotaUsage";
            if notification_kind(OP, &input.kind).map_err(failure)? == NotificationKind::Sms {
                return Err(failure(usage(OP, "SMS usage read is unsupported")));
            }
            let mut reader = notification_reader(self, ctx, OP);
            let usage = reader.get_projected("billing-api/v1/email/quota/usages", &[], notification_usage).await.map_err(failure)?;
            let mut output = GetNotificationQuotaUsageOutput { usage };
            if !output.screen(&reader.evidence) {
                return Err(failure(reader.invalid()));
            }
            Ok(output)
        }; monitor)
    }
}

pub(super) fn notification_reader<'a>(
    client: &'a Client,
    ctx: &'a RequestContext,
    operation: &'static str,
) -> Reader<'a> {
    let mut reader = Reader::new(client, ctx, operation);
    reader.read.family = Family::Quota { no_redirect: false };
    reader
}

#[derive(PartialEq, Eq)]
pub(super) enum NotificationKind {
    Email,
    Sms,
}

impl NotificationKind {
    pub(super) fn quota_route(&self) -> &'static str {
        match self {
            Self::Email => "billing-api/v1/email/quota",
            Self::Sms => "billing-api/v1/sms/quota",
        }
    }
}

pub(super) fn notification_kind(op: &'static str, kind: &str) -> Result<NotificationKind, Error> {
    if kind.is_empty() {
        return Err(super::super::wire::input_error(format!(
            "vngcloud: invalid input: {op} requires Kind"
        )));
    }
    if crate::go_text::go_equal_fold(kind, "email") {
        return Ok(NotificationKind::Email);
    }
    if crate::go_text::go_equal_fold(kind, "sms") {
        return Ok(NotificationKind::Sms);
    }
    Err(usage(op, "Kind must be Email or SMS"))
}

fn notification_usage(raw: &RawValue) -> Option<QuotaUsageDetail> {
    let object = Object::of(raw)?;
    let usage = Object::of(object.required("usage")?)?;
    Some(QuotaUsageDetail {
        counts: None,
        amount: ResponseField::Value(usage.integer("amount")?),
        descriptions: usage_descriptions(&object)?,
    })
}

pub(super) fn usage_descriptions(
    object: &Object<'_>,
) -> Option<BTreeMap<String, UsageDescription>> {
    Object::of(object.required("description")?)?
        .entries()
        .map(|(key, raw)| {
            let item = Object::of(raw)?;
            Some((
                key,
                UsageDescription {
                    name: item.text("name")?,
                    specs: item.text("specs")?,
                    unit: item.text("unit")?,
                },
            ))
        })
        .collect()
}

impl Screen for BTreeMap<String, UsageDescription> {
    fn screen(&mut self, evidence: &Evidence) -> bool {
        for (mut key, mut description) in std::mem::take(self) {
            match crate::monitor::clean_key(evidence, &key) {
                Some(true) => (),
                Some(false) => continue,
                None => return false,
            }
            if crate::monitor::withholds_credential_key(&key) {
                key = crate::monitor::GO_REDACTED.into();
                match crate::monitor::clean_key(evidence, &key) {
                    Some(true) => (),
                    Some(false) => continue,
                    None => return false,
                }
            }
            if !description.screen(evidence) {
                return false;
            }
            self.entry(key).or_insert(description);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Screen, UsageDescription};
    use crate::wire::product::{
        evidence::Evidence,
        response::{ScanBudget, with_budget},
    };
    use std::collections::BTreeMap;

    #[test]
    fn notification_kind_accepts_go_simple_fold() {
        assert!(super::notification_kind("test", "ſmſ").is_ok());
        assert!(super::notification_kind("test", "unknown").is_err());
    }

    #[test]
    fn indeterminate_description_key_refuses_the_map() {
        let mut evidence = Evidence::new();
        evidence.add_secret(&crate::Secret::new("test-credential"));
        let entries = || {
            BTreeMap::from([(
                "description-key".into(),
                UsageDescription {
                    name: "name".into(),
                    specs: "specs".into(),
                    unit: "unit".into(),
                },
            )])
        };
        assert!(entries().screen(&evidence));
        let budget = ScanBudget::new(0);
        assert!(budget.charge(64 << 10));
        assert!(!with_budget(&budget, || entries().screen(&evidence)));
    }
}
