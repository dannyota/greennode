use serde::Serialize;
use serde_json::Value;

use super::{evidence::Evidence, response::BodyMatcher};

pub(crate) type IdentifierPath = &'static [&'static str];

pub(crate) trait RequestModel: Serialize {
    const IDENTIFIER_PATHS: &'static [IdentifierPath];
}

pub(super) fn query_key(name: &str) -> bool {
    super::evidence::identifier_key(name)
}

pub(super) fn header_name(name: &str) -> bool {
    matches!(name, "portal-user-id" | "region" | "region_id")
}

pub(in crate::wire::product) fn body_key(name: &str) -> bool {
    super::evidence::identifier_key(name)
        || matches!(
            name,
            "policyIdList"
                | "serverIdList"
                | "associatedNetworks"
                | "subnetAssociationList"
                | "iamUsers"
                | "iamGroups"
                | "serviceAccounts"
                | "encryptionType"
                | "region"
        )
}

pub(crate) fn reflects_path(value: &Value, path: IdentifierPath, evidence: &Evidence) -> bool {
    let Some((field, rest)) = path.split_first() else {
        return evidence.identifier_output_reflects(value);
    };
    if let Value::Array(items) = value {
        return items.iter().any(|item| reflects_path(item, path, evidence));
    }
    value
        .get(field)
        .is_none_or(|member| reflects_path(member, rest, evidence))
}

pub(super) fn body_paths_reflect(
    bytes: &[u8],
    paths: &[IdentifierPath],
    matcher: &BodyMatcher<'_>,
) -> bool {
    if paths.is_empty() {
        return false;
    }
    if !matcher.budget().charge(bytes.len()) {
        return true;
    }
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return true;
    };
    paths.iter().any(|path| selected(&value, path, matcher))
}

fn selected(value: &Value, path: &[&str], matcher: &BodyMatcher<'_>) -> bool {
    if !matcher.budget().charge(1) {
        return true;
    }
    if let Value::Array(items) = value {
        return items.iter().any(|item| selected(item, path, matcher));
    }
    if let Some((head, tail)) = path.split_first() {
        return value
            .get(head)
            .is_none_or(|member| selected(member, tail, matcher));
    }
    match value {
        Value::String(text) => matcher.reflects(text.as_bytes(), true),
        Value::Number(number) => matcher.reflects(number.as_str().as_bytes(), true),
        Value::Object(fields) => fields.iter().any(|(name, member)| {
            matcher.reflects(name.as_bytes(), true) || selected(member, path, matcher)
        }),
        Value::Bool(value) => matcher.reflects(if *value { b"true" } else { b"false" }, true),
        Value::Null => matcher.reflects(b"null", true),
        Value::Array(_) => false,
    }
}
