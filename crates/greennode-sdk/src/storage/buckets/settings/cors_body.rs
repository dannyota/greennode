use serde::Serialize;

use super::{CORSRule, Error, invalid_input};

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct RuleBody<'a> {
    allowed_origins: &'a [String],
    allowed_methods: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    allowed_headers: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    expose_headers: &'a [String],
    #[serde(skip_serializing_if = "is_zero")]
    max_age_seconds: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

pub(super) fn cors_body(rules: &[CORSRule]) -> Result<Vec<RuleBody<'_>>, Box<Error>> {
    let invalid = |reason: &str| invalid_input(&format!("storage.PutBucketCORS requires {reason}"));
    if rules.is_empty() {
        return Err(invalid(
            "Rules to hold at least one rule; call DeleteBucketCORS to remove every rule",
        ));
    }
    let mut body = Vec::with_capacity(rules.len());
    for (index, rule) in rules.iter().enumerate() {
        let origins = rule.allowed_origins.as_deref().unwrap_or_default();
        let methods = rule.allowed_methods.as_deref().unwrap_or_default();
        let headers = rule.allowed_headers.as_deref().unwrap_or_default();
        if origins.is_empty() {
            return Err(invalid(&format!(
                "Rules[{index}].AllowedOrigins to hold at least one origin"
            )));
        }
        for (item, origin) in origins.iter().enumerate() {
            if origin.is_empty() {
                return Err(invalid(&format!(
                    "Rules[{index}].AllowedOrigins[{item}] to be non-empty"
                )));
            }
            if origin.matches('*').count() > 1 {
                return Err(invalid(&format!(
                    "Rules[{index}].AllowedOrigins[{item}] to hold at most one *"
                )));
            }
        }
        if methods.is_empty() {
            return Err(invalid(&format!(
                "Rules[{index}].AllowedMethods to hold at least one method"
            )));
        }
        for (item, method) in methods.iter().enumerate() {
            if !matches!(method.as_str(), "GET" | "PUT" | "POST" | "DELETE" | "HEAD") {
                return Err(invalid(&format!(
                    "Rules[{index}].AllowedMethods[{item}] to be one of GET, PUT, POST, DELETE, HEAD"
                )));
            }
        }
        if rule.expose_allowed_headers && headers.is_empty() {
            return Err(invalid(&format!(
                "Rules[{index}].ExposeAllowedHeaders to be false when AllowedHeaders is empty"
            )));
        }
        if rule.max_age_seconds < 0 {
            return Err(invalid(&format!(
                "Rules[{index}].MaxAgeSeconds to be at least 0"
            )));
        }
        body.push(RuleBody {
            allowed_origins: origins,
            allowed_methods: methods,
            allowed_headers: headers,
            expose_headers: if rule.expose_allowed_headers {
                headers
            } else {
                &[]
            },
            max_age_seconds: rule.max_age_seconds,
        });
    }
    Ok(body)
}
