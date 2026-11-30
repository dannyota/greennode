use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::{
    Error,
    go_text::{go_equal_fold, go_quote, go_simple_fold},
    wire::product::lossy,
};

const KNOWN: &[&str] = &[
    "Version",
    "Statement",
    "Sid",
    "Effect",
    "Principal",
    "NotPrincipal",
    "Action",
    "NotAction",
    "Resource",
    "NotResource",
    "Condition",
    "AWS",
    "Service",
    "Federated",
    "CanonicalUser",
];

struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Members<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("policy object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    members.push(entry);
                }
                Ok(Members(members))
            }
        }
        decoder.deserialize_map(Object)
    }
}

fn strings(raw: Option<&&RawValue>) -> Option<Vec<String>> {
    let raw = raw?.get();
    let values = if let Ok(text) = serde_json::from_str::<String>(raw) {
        vec![text]
    } else {
        serde_json::from_str::<Vec<String>>(raw).ok()?
    };
    (!values.is_empty() && values.iter().all(|text| !text.trim().is_empty())).then_some(values)
}

/// Validates a bucket policy and reports whether a statement can grant anonymous access.
#[expect(
    clippy::result_large_err,
    reason = "The public SDK uses its shared error type"
)]
pub fn policy_has_public_principal(policy: &str) -> Result<bool, Error> {
    check_policy("storage.PolicyHasPublicPrincipal", policy).map_err(|error| *error)
}

pub(super) fn check_policy(op: &str, policy: &str) -> Result<bool, Box<Error>> {
    lossy::with_normalized(policy.trim().as_bytes(), |text| check_policy_text(op, text))
}

fn check_policy_text(op: &str, text: &str) -> Result<bool, Box<Error>> {
    let invalid = |why: &str| {
        super::invalid_input(&format!(
            "{op} requires Policy to be a JSON object with a non-empty Statement array ({why})"
        ))
    };
    if text.is_empty() {
        return Err(invalid("it is empty"));
    }
    serde_json::from_str::<&RawValue>(text).map_err(|_| invalid("it is not valid JSON"))?;
    let top = parse_members(text).map_err(|why| invalid(&format!("it {why}")))?;
    let statements = top
        .get("Statement")
        .and_then(|raw| serde_json::from_str::<Vec<&RawValue>>(raw.get()).ok())
        .ok_or_else(|| invalid("Statement is missing or not an array"))?;
    if statements.is_empty() {
        return Err(invalid("Statement is empty"));
    }
    let mut public = false;
    for (index, raw) in statements.into_iter().enumerate() {
        let incomplete = |field: &str, why: &str| {
            super::invalid_input(&format!(
                "{op} requires every statement to be complete (Statement[{index}]: {field} {why})"
            ))
        };
        let statement = parse_members(raw.get()).map_err(|why| incomplete("statement", &why))?;
        let effect = statement
            .get("Effect")
            .and_then(|member| serde_json::from_str::<String>(member.get()).ok())
            .filter(|effect| !effect.trim().is_empty())
            .ok_or_else(|| incomplete("Effect", "is missing or not a non-empty string"))?;
        let principal = statement
            .get("Principal")
            .ok_or_else(|| incomplete("Principal", "is missing or empty"))?;
        let can_be_public = if let Ok(text) = serde_json::from_str::<String>(principal.get()) {
            if text.trim().is_empty() {
                return Err(incomplete("Principal", "is missing or empty"));
            }
            text.contains('*')
        } else {
            let members = parse_members(principal.get()).map_err(|why| {
                incomplete(
                    "Principal",
                    if why == "is not a JSON object" {
                        "is missing or empty"
                    } else {
                        &why
                    },
                )
            })?;
            if members.is_empty() || members.values().any(|v| strings(Some(v)).is_none()) {
                return Err(incomplete("Principal", "is missing or empty"));
            }
            strings(members.get("AWS"))
                .is_some_and(|aws| aws.iter().any(|value| value.contains('*')))
        };
        for field in ["Action", "Resource"] {
            if strings(statement.get(field)).is_none() {
                return Err(incomplete(field, "is missing or empty"));
            }
        }
        public |= effect != "Deny" && can_be_public;
    }
    Ok(public)
}

fn parse_members(raw: &str) -> Result<HashMap<String, &RawValue>, Cow<'static, str>> {
    let Members(entries) = serde_json::from_str(raw).map_err(|_| "is not a JSON object")?;
    let mut folded = HashSet::new();
    let mut members = HashMap::new();
    for (name, value) in entries {
        if !folded.insert(name.chars().map(go_simple_fold).collect::<String>()) {
            return Err("repeats a member name".into());
        }
        if let Some(spelling) = KNOWN
            .iter()
            .find(|&&known| known != name && go_equal_fold(known, &name))
        {
            return Err(format!(
                "has the member {}, which must be spelled {}",
                go_quote(&name),
                go_quote(spelling)
            )
            .into());
        }
        members.insert(name, value);
    }
    Ok(members)
}
