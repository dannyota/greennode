use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::{
    Error,
    go_text::{go_equal_fold, go_simple_fold},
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

struct Members<'a>(HashMap<String, &'a RawValue>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Members<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("policy object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                use serde::de::Error as _;
                let mut members = HashMap::new();
                let mut folded = HashSet::new();
                while let Some((name, value)) = map.next_entry::<String, &RawValue>()? {
                    if !folded.insert(name.chars().map(go_simple_fold).collect::<String>()) {
                        return Err(M::Error::custom("repeats a member name"));
                    }
                    if KNOWN
                        .iter()
                        .any(|&known| known != name && go_equal_fold(known, &name))
                    {
                        return Err(M::Error::custom("has a misspelled member name"));
                    }
                    members.insert(name, value);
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
    let invalid = |why: &str| {
        super::invalid_input(&format!(
            "{op} requires Policy to be a JSON object with a non-empty Statement array ({why})"
        ))
    };
    let text = policy.trim();
    if text.is_empty() {
        return Err(invalid("it is empty"));
    }
    serde_json::from_str::<&RawValue>(text).map_err(|_| invalid("it is not valid JSON"))?;
    let Members(top) = parse_members(text).map_err(|why| invalid(&format!("it {why}")))?;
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
        let Members(statement) =
            parse_members(raw.get()).map_err(|why| incomplete("statement", why))?;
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
            let Members(members) = parse_members(principal.get()).map_err(|why| {
                incomplete(
                    "Principal",
                    if why == "is not a JSON object" {
                        "is missing or empty"
                    } else {
                        why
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

fn parse_members(raw: &str) -> Result<Members<'_>, &'static str> {
    serde_json::from_str(raw).map_err(|error| {
        let message = error.to_string();
        ["repeats a member name", "has a misspelled member name"]
            .into_iter()
            .find(|reason| message.starts_with(reason))
            .unwrap_or("is not a JSON object")
    })
}
