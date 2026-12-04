use super::InputField;
use clap::ArgMatches;
use serde_json::value::RawValue;
use std::cell::RefCell;
use zeroize::Zeroizing;

pub(crate) enum Captured {
    Text(Zeroizing<String>),
    Json(Zeroizing<Vec<u8>>),
}

thread_local! {
    static CAPTURED: RefCell<Option<Vec<Captured>>> = const { RefCell::new(None) };
}

struct CaptureGuard;

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURED.with(|captured| {
            captured.borrow_mut().take();
        });
    }
}

pub(crate) fn capture<T>(operation: impl FnOnce() -> T) -> (T, Vec<Captured>) {
    CAPTURED.with(|captured| {
        assert!(captured.borrow_mut().replace(Vec::new()).is_none());
    });
    let guard = CaptureGuard;
    let result = operation();
    let captured = CAPTURED.with(|captured| captured.borrow_mut().take().unwrap());
    drop(guard);
    (result, captured)
}

pub(crate) fn replay(captured: Vec<Captured>) {
    for value in captured {
        match value {
            Captured::Text(value) => greennode_sdk::testing::flow_origin_text(&value),
            Captured::Json(value) => greennode_sdk::testing::flow_origin_json(&value),
        }
    }
}

fn text(value: &str) {
    let captured = CAPTURED.with(|values| {
        let mut values = values.borrow_mut();
        if let Some(values) = values.as_mut() {
            values.push(Captured::Text(Zeroizing::new(value.to_owned())));
            true
        } else {
            false
        }
    });
    if !captured {
        greennode_sdk::testing::flow_origin_text(value);
    }
}

fn json_value(value: &[u8]) {
    let captured = CAPTURED.with(|values| {
        let mut values = values.borrow_mut();
        if let Some(values) = values.as_mut() {
            values.push(Captured::Json(Zeroizing::new(value.to_vec())));
            true
        } else {
            false
        }
    });
    if !captured {
        greennode_sdk::testing::flow_origin_json(value);
    }
}

pub(crate) fn global_flags(matches: &ArgMatches) {
    use clap::parser::ValueSource;
    for name in ["profile", "output", "yes", "read-only", "debug"] {
        if matches.try_contains_id(name).is_ok()
            && matches.value_source(name) == Some(ValueSource::CommandLine)
            && let Ok(Some(values)) = matches.try_get_raw(name)
        {
            for value in values {
                if let Some(value) = value.to_str() {
                    if matches!(name, "yes" | "read-only" | "debug")
                        && matches!(value, "true" | "false")
                    {
                        json_value(value.as_bytes());
                    } else {
                        text(value);
                    }
                }
            }
        }
    }
}

fn scalar_values(raw: &RawValue) {
    match raw.get().as_bytes().first() {
        Some(b'"' | b'-' | b'0'..=b'9' | b't' | b'f') => json_value(raw.get().as_bytes()),
        Some(b'[') => {
            if let Ok(values) = serde_json::from_str::<Vec<&RawValue>>(raw.get()) {
                for value in values {
                    if matches!(
                        value.get().as_bytes().first(),
                        Some(b'"' | b'-' | b'0'..=b'9' | b't' | b'f')
                    ) {
                        json_value(value.get().as_bytes());
                    }
                }
            }
        }
        _ => {}
    }
}

fn structured(input_type: &str, name: &str, raw: &RawValue) -> bool {
    let quote =
        name == "ResourceInfo" && input_type.ends_with("::pricing::get_quote::GetQuoteInput");
    let allowed: Option<&[&str]> = match name {
        "SetRuleActions" if input_type.ends_with("::cdn::writes::Input") => Some(&["Name"]),
        "Upstreams" if input_type.ends_with("::cdn::writes::Input") => {
            Some(&["ID", "Priority", "IPAddress", "UpstreamType", "UseSSL"])
        }
        "Assertions" if input_type.ends_with("::monitor::check_writes::Input") => {
            Some(&["Type", "Operator"])
        }
        "InsertHeaders" if input_type.contains("::loadbalancer::") => Some(&["HeaderName"]),
        "Rules" if input_type.contains("::loadbalancer::policy_writes::") => {
            Some(&["Type", "CompareType"])
        }
        "Statements" if input_type.contains("::iam::policy_writes::PolicyInput<") => {
            Some(&["Effect", "Actions", "Resources"])
        }
        _ => None,
    };
    if quote {
        if let Ok(members) = super::raw_members(raw) {
            for (name, value) in members {
                if greennode_sdk::testing::flow_safe_quote_resource_field(&name) {
                    scalar_values(value);
                }
            }
        }
        return true;
    }
    let Some(allowed) = allowed else {
        return false;
    };
    if let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(raw.get()) {
        for item in items {
            if let Ok(members) = super::raw_members(item) {
                for (name, value) in members {
                    if allowed
                        .iter()
                        .any(|allowed| greennode_sdk::go_case::go_equal_fold(allowed, &name))
                    {
                        scalar_values(value);
                    }
                }
            }
        }
    }
    true
}

pub(super) fn json<T>(field: &InputField<T>, raw: &RawValue) {
    if !field.secret && structured(std::any::type_name::<T>(), field.json_name, raw) {
        return;
    }
    if origin_safe(field) {
        json_value(raw.get().as_bytes());
    }
}

pub(super) fn flag<T>(field: &InputField<T>, matches: &ArgMatches, name: &str) {
    if origin_safe(field)
        && let Ok(Some(values)) = matches.try_get_raw(name)
    {
        for value in values {
            if let Some(value) = value.to_str() {
                if field
                    .flag
                    .is_some_and(|flag| matches!(flag.go_type, "bool" | "*bool"))
                    && matches!(value, "true" | "false")
                {
                    json_value(value.as_bytes());
                } else {
                    text(value);
                }
            }
        }
    }
}

fn origin_safe<T>(field: &InputField<T>) -> bool {
    if field.secret {
        return false;
    }
    let input_type = std::any::type_name::<T>();
    let unsafe_name = |name: &str| {
        let name = greennode_sdk::go_case::go_lower(name).replace(['-', '_'], "");
        if name.ends_with("uri")
            || name.ends_with("uris")
            || name == "paths" && input_type.ends_with("::cdn::writes::Input")
        {
            return true;
        }
        let safe_address = name == "address"
            && [
                "AddPoolMemberInput",
                "UpdatePoolMemberInput",
                "RemovePoolMemberInput",
            ]
            .iter()
            .any(|suffix| input_type.ends_with(suffix));
        let safe_search = name == "query"
            && (input_type.ends_with("::billing::cost::CostInput")
                || input_type.ends_with("::monitor::Input"));
        let safe_cors = name == "rules" && input_type.ends_with("PutBucketCORSInput");
        let safe_scalar = matches!(
            name.as_str(),
            "passwordlength"
                | "policyid"
                | "routingpolicy"
                | "accesstokenlifespan"
                | "keepquerystring"
                | "virtualipaddressid"
                | "ipaddress"
                | "removeruleactions"
        );
        if safe_address || safe_search || safe_cors || safe_scalar {
            return false;
        }
        if greennode_sdk::testing::flow_sensitive_origin_field(&name) {
            return true;
        }
        [
            "password",
            "username",
            "secret",
            "token",
            "private",
            "credential",
            "passphrase",
            "otp",
            "address",
            "header",
            "authorization",
            "cookie",
            "webhook",
            "url",
            "healthcheckpath",
            "healthcheckdomainname",
            "userdata",
            "body",
            "query",
            "filter",
            "policy",
            "rules",
            "statements",
            "resourceinfo",
            "ruleactions",
            "upstreams",
            "assertions",
        ]
        .iter()
        .any(|part| name.contains(part))
    };
    !unsafe_name(field.json_name) && field.flag.is_none_or(|flag| !unsafe_name(flag.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, ArgAction, Command};

    #[test]
    fn structured_secret_fields_are_not_collected_whole() {
        fn field(name: &'static str) -> InputField<()> {
            InputField {
                json_name: name,
                flag: None,
                secret: false,
                nullable: false,
                set_json: super::super::JsonSetter::Value(|_, _| Ok(())),
                set_flag: None,
                requirement: super::super::Requirement::Optional,
            }
        }
        for name in [
            "SetRuleActions",
            "Upstreams",
            "Assertions",
            "Password",
            "URL",
            "RedirectURL",
            "RedirectURI",
            "Webhook",
            "Authorization",
            "Cookie",
            "OriginHostHeader",
            "HealthCheckPath",
            "HealthCheckDomainName",
        ] {
            assert!(!origin_safe(&field(name)));
        }
        let mut marked_secret = field("PasswordLength");
        marked_secret.secret = true;
        assert!(!origin_safe(&marked_secret));
        for name in [
            "Name",
            "PasswordLength",
            "PolicyID",
            "RoutingPolicy",
            "AccessTokenLifeSpan",
            "KeepQueryString",
            "VirtualIPAddressID",
            "SecurityGroupID",
            "IPAddress",
            "RemoveRuleActions",
        ] {
            assert!(origin_safe(&field(name)));
        }
    }

    #[tokio::test]
    async fn quote_resource_info_records_safe_explicit_defaults_not_secrets() {
        let field = InputField::<greennode_sdk::pricing::GetQuoteInput> {
            json_name: "ResourceInfo",
            flag: None,
            secret: false,
            nullable: false,
            set_json: super::super::JsonSetter::Value(|_, _| Ok(())),
            set_flag: None,
            requirement: super::super::Requirement::Optional,
        };
        let secret = "toy-resource-secret";
        let text = format!(r#"{{"size":0,"password":"{secret}"}}"#);
        let raw: &RawValue = serde_json::from_str(&text).unwrap();
        greennode_sdk::testing::flow_check_composite_scope(
            "quote resource origins",
            &[],
            None,
            async {
                json(&field, raw);
                assert!(greennode_sdk::testing::flow_origin_contains("0"));
                assert!(!greennode_sdk::testing::flow_origin_contains(secret));
            },
        )
        .await;
    }

    #[tokio::test]
    async fn structured_fields_capture_public_leaves_without_secret_values() {
        let secret = "toy-structured-secret";
        let input = format!(
            r#"[{{"ID":"origin-id","Priority":0,"UseSSL":false,"OriginValue":"{secret}"}}]"#
        );
        let raw: &RawValue = serde_json::from_str(&input).unwrap();
        greennode_sdk::testing::flow_check_composite_scope(
            "structured origins",
            &[],
            None,
            async {
                let (handled, captured) = capture(|| {
                    structured("greennode::services::cdn::writes::Input", "Upstreams", raw)
                });
                assert!(handled);
                assert!(captured.iter().any(
                    |value| matches!(value, Captured::Json(bytes) if bytes.as_slice() == b"false")
                ));
                replay(captured);
                assert!(greennode_sdk::testing::flow_origin_contains("origin-id"));
                assert!(greennode_sdk::testing::flow_origin_contains("0"));
                assert!(!greennode_sdk::testing::flow_origin_contains(secret));
            },
        )
        .await;
    }

    #[test]
    fn explicit_boolean_flags_capture_boolean_values() {
        let matches = Command::new("test")
            .arg(Arg::new("yes").long("yes").action(ArgAction::SetTrue))
            .try_get_matches_from(["test", "--yes"])
            .unwrap();
        let field = InputField::<()> {
            json_name: "Enabled",
            flag: Some(super::super::Field {
                name: "yes",
                go_type: "bool",
                required: false,
            }),
            secret: false,
            nullable: false,
            set_json: super::super::JsonSetter::Value(|_, _| Ok(())),
            set_flag: None,
            requirement: super::super::Requirement::Optional,
        };
        for (_, captured) in [
            capture(|| global_flags(&matches)),
            capture(|| flag(&field, &matches, "yes")),
        ] {
            assert!(captured.iter().any(
                |value| matches!(value, Captured::Json(bytes) if bytes.as_slice() == b"true")
            ));
        }
    }

    #[tokio::test]
    async fn global_flags_capture_values_but_not_flag_names_or_defaults() {
        let matches = Command::new("test")
            .arg(Arg::new("output").long("output"))
            .arg(Arg::new("yes").long("yes").action(ArgAction::SetTrue))
            .arg(Arg::new("debug").long("debug").action(ArgAction::SetTrue))
            .try_get_matches_from(["test", "--output", "table", "--yes"])
            .unwrap();
        greennode_sdk::testing::flow_check_composite_scope(
            "global flag origins",
            &[],
            None,
            async {
                global_flags(&matches);
                assert!(greennode_sdk::testing::flow_origin_contains("table"));
                assert!(greennode_sdk::testing::flow_origin_contains_boolean(true));
                assert!(!greennode_sdk::testing::flow_origin_contains("output"));
                assert!(!greennode_sdk::testing::flow_origin_contains_boolean(false));
            },
        )
        .await;
    }
}

#[cfg(test)]
mod url_origin_tests {
    use super::super::{InputDescriptor, InputField, JsonSetter, Requirement};
    use crate::cli::op::Field;
    use clap::{Arg, ArgMatches, Command};
    use serde_json::Value;

    struct TemporaryFile(std::path::PathBuf);

    impl Drop for TemporaryFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[derive(Default)]
    struct Input {
        url: String,
        redirect: String,
        name: String,
    }
    const fn field(
        name: &'static str,
        flag: &'static str,
        json: fn(&mut Input, Value) -> Result<(), ()>,
        set: fn(&mut Input, &ArgMatches) -> Result<(), ()>,
    ) -> InputField<Input> {
        InputField {
            json_name: name,
            flag: Some(Field {
                name: flag,
                go_type: "string",
                required: false,
            }),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(json),
            set_flag: Some(set),
            requirement: Requirement::Optional,
        }
    }
    static DESCRIPTOR: InputDescriptor<Input> = InputDescriptor {
        defaults: Input::default,
        fields: &[
            field(
                "URL",
                "url",
                |input, value| {
                    input.url = value.as_str().ok_or(())?.into();
                    Ok(())
                },
                |input, matches| {
                    input.url = matches.get_one::<String>("url").ok_or(())?.clone();
                    Ok(())
                },
            ),
            field(
                "RedirectURL",
                "redirect-url",
                |input, value| {
                    input.redirect = value.as_str().ok_or(())?.into();
                    Ok(())
                },
                |input, matches| {
                    input.redirect = matches.get_one::<String>("redirect-url").ok_or(())?.clone();
                    Ok(())
                },
            ),
            field(
                "Name",
                "name",
                |input, value| {
                    input.name = value.as_str().ok_or(())?.into();
                    Ok(())
                },
                |input, matches| {
                    input.name = matches.get_one::<String>("name").ok_or(())?.clone();
                    Ok(())
                },
            ),
        ],
        allow_json: true,
        allow_query: true,
        project_binding: None,
        pre_guard: None,
        guard: None,
    };
    fn command() -> Command {
        Command::new("test")
            .arg(Arg::new("url").long("url"))
            .arg(Arg::new("redirect-url").long("redirect-url"))
            .arg(Arg::new("name").long("name"))
    }
    #[tokio::test]
    async fn url_flag_with_userinfo_is_not_an_origin() {
        let secret = "https://toy-user:toy-password@example.test/";
        let matches = command()
            .try_get_matches_from(["test", "--url", secret, "--name", "public-name"])
            .unwrap();
        greennode_sdk::testing::flow_check_composite_scope("url flag", &[], None, async {
            assert!(super::super::parse(&DESCRIPTOR, &matches, None, None).is_ok());
            assert!(!greennode_sdk::testing::flow_origin_contains(secret));
            assert!(greennode_sdk::testing::flow_origin_contains("public-name"));
        })
        .await;
    }
    #[tokio::test]
    async fn url_value_in_other_flag_is_not_an_origin() {
        let secret = "https://example.test/path?token=toy-token";
        let matches = command()
            .try_get_matches_from(["test", "--name", secret])
            .unwrap();
        greennode_sdk::testing::flow_check_composite_scope("url value flag", &[], None, async {
            assert!(super::super::parse(&DESCRIPTOR, &matches, None, None).is_ok());
            assert!(!greennode_sdk::testing::flow_origin_contains(secret));
        })
        .await;
    }
    #[tokio::test]
    async fn redirect_url_in_json_file_is_not_an_origin() {
        let secret = "https://example.test/path?token=toy-token#toy-fragment";
        let path = TemporaryFile(std::env::temp_dir().join(format!(
            "greennode-url-origin-{}-{}",
            std::process::id(),
            getrandom::u64().unwrap()
        )));
        let document = serde_json::json!({"RedirectURL": secret, "Name": "public-name"});
        std::fs::write(&path.0, serde_json::to_vec(&document).unwrap()).unwrap();
        let source = format!("file://{}", path.0.display());
        let matches = command().try_get_matches_from(["test"]).unwrap();
        greennode_sdk::testing::flow_check_composite_scope("url file", &[], None, async {
            assert!(
                super::super::file::merge_file(&DESCRIPTOR, matches, source, None, None)
                    .await
                    .is_ok()
            );
            assert!(!greennode_sdk::testing::flow_origin_contains(secret));
            assert!(greennode_sdk::testing::flow_origin_contains("public-name"));
        })
        .await;
    }
}
