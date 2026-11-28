use serde::Serialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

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
                | "rootDiskEncryptionType"
                | "dataDiskEncryptionType"
                | "securityGroup"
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
    let Ok(value) = serde_json::from_slice::<&RawValue>(bytes) else {
        return true;
    };
    paths.iter().any(|path| selected(value, path, matcher))
}

fn selected(value: &RawValue, path: &[&str], matcher: &BodyMatcher<'_>) -> bool {
    let Some((head, tail)) = path.split_first() else {
        return super::evidence::request_reflects(matcher, value.get().as_bytes(), true);
    };
    let raw = value.get();
    if !matcher.budget().charge(raw.len()) {
        return true;
    }
    if raw.starts_with('[') {
        return serde_json::from_str::<Vec<&RawValue>>(raw).map_or(true, |items| {
            items.into_iter().any(|item| selected(item, path, matcher))
        });
    }
    serde_json::from_str::<BTreeMap<String, &RawValue>>(raw).map_or(true, |fields| {
        fields
            .get(*head)
            .is_none_or(|member| selected(member, tail, matcher))
    })
}
