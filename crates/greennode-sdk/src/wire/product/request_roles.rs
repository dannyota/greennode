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

pub(super) fn encode_query(input: &str, output: &mut String) {
    fn digit(value: u8) -> char {
        char::from(if value < 10 {
            b'0' + value
        } else {
            b'A' + value - 10
        })
    }
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else if byte == b' ' {
            output.push('+');
        } else {
            output.push('%');
            output.push(digit(byte >> 4));
            output.push(digit(byte & 15));
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy)]
pub(super) struct FlowRole {
    pub(super) label: &'static str,
    pub(super) declared: bool,
    pub(super) identifier: bool,
    sensitive_request: bool,
    sensitive_log: bool,
    sensitive_rules: bool,
}

#[cfg(any(test, feature = "test-support"))]
impl FlowRole {
    pub(super) fn ordinary(label: &'static str) -> Self {
        Self {
            label,
            declared: false,
            identifier: false,
            sensitive_request: false,
            sensitive_log: false,
            sensitive_rules: false,
        }
    }

    pub(super) fn identifier(label: &'static str) -> Self {
        Self {
            label,
            declared: true,
            identifier: true,
            sensitive_request: false,
            sensitive_log: false,
            sensitive_rules: false,
        }
    }

    pub(super) fn field(
        self,
        operation: &str,
        name: &str,
        label: Option<&'static str>,
    ) -> Option<Self> {
        if operation.starts_with("loadbalancer.")
            && ["headerValue", "ruleValue", "redirectUrl"]
                .iter()
                .any(|field| crate::wire::strict_json::field_matches(field, name))
        {
            return None;
        }
        if operation == "billingresources.GetAccount"
            && crate::wire::strict_json::field_matches("accountId", name)
        {
            return None;
        }
        if self.sensitive_request
            && ["url", "headers", "query", "body"]
                .iter()
                .any(|field| crate::wire::strict_json::field_matches(field, name))
        {
            return None;
        }
        if self.sensitive_log
            && ["queryString", "filter"]
                .iter()
                .any(|field| crate::wire::strict_json::field_matches(field, name))
        {
            return None;
        }
        if self.sensitive_rules
            && [
                "value",
                "target",
                "headerValue",
                "headers",
                "query",
                "body",
                "url",
            ]
            .iter()
            .any(|field| crate::wire::strict_json::field_matches(field, name))
        {
            return None;
        }
        let sensitive_rules = self.sensitive_rules
            || (operation.starts_with("monitor.")
                && crate::wire::strict_json::field_matches("assertions", name))
            || (operation.starts_with("cdn.")
                && ["defaultRuleActions", "pageRules", "advancedRule"]
                    .iter()
                    .any(|field| crate::wire::strict_json::field_matches(field, name)));
        let sensitive_log = self.sensitive_log
            || (operation.starts_with("monitor.")
                && crate::wire::strict_json::field_matches("log", name));
        let sensitive_request = self.sensitive_request
            || (operation.starts_with("monitor.")
                && crate::wire::strict_json::field_matches("request", name));
        if [
            "authorization",
            "password",
            "privateKey",
            "secret",
            "secretKey",
            "accessToken",
            "refreshToken",
            "token",
            "status",
            "statusCode",
            "errorCode",
            "code",
            "success",
            "message",
            "contentType",
        ]
        .iter()
        .any(|protocol| crate::wire::strict_json::field_matches(protocol, name))
        {
            return None;
        }
        if self.identifier
            || super::identifier::declared_wire(name)
            || matches!(
                name,
                "CDNID" | "DNSID" | "NATID" | "VPCID" | "ACLID" | "LBID"
            )
            || name.ends_with("ACLID")
            || name.ends_with("LBID")
            || (operation == "volume.ListEncryptionTypes" && name == "key")
            || (operation.starts_with("iam.") && matches!(name, "root" | "policies" | "iamUsers"))
        {
            let mut role = Self::identifier(label.unwrap_or("identifier"));
            role.sensitive_request = sensitive_request;
            role.sensitive_log = sensitive_log;
            role.sensitive_rules = sensitive_rules;
            return Some(role);
        }
        if operation.ends_with("ListDatabaseEngineVersions") {
            let label = match name {
                "type" | "Type" => Some("type"),
                "version" | "Version" => Some("version"),
                _ => None,
            };
            if let Some(label) = label {
                return Some(Self {
                    label,
                    declared: true,
                    identifier: false,
                    sensitive_request,
                    sensitive_log,
                    sensitive_rules,
                });
            }
        }
        let mut role = Self::ordinary(label.unwrap_or("value"));
        role.sensitive_request = sensitive_request;
        role.sensitive_log = sensitive_log;
        role.sensitive_rules = sensitive_rules;
        Some(role)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn flow_ignored_header(name: &http::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "accept"
            | "content-type"
            | "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-auth-token"
    )
}
