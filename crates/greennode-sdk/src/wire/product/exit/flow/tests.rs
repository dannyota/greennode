use super::*;

#[test]
fn redaction_markers_are_not_operands() {
    let mut fields = BTreeSet::new();
    let role = request_roles::FlowRole::identifier("id");
    insert(&mut fields, Scalar::Text("[redacted]"), role);
    insert(&mut fields, Scalar::Text("<redacted>"), role);
    assert!(fields.is_empty());
    insert(&mut fields, Scalar::Text("zone-493"), role);
    assert!(!fields.is_empty());
}

#[test]
fn go_output_names_keep_identifier_and_declared_roles() {
    let root = request_roles::FlowRole::ordinary("value");
    for name in ["ACLID", "LBID", "PreviousNetworkACLID", "VPCID"] {
        assert!(root.field("test.operation", name, None).unwrap().identifier);
    }
    for name in ["Type", "Version"] {
        assert!(
            root.field("test.ListDatabaseEngineVersions", name, None)
                .unwrap()
                .declared
        );
    }
}

#[tokio::test]
async fn origin_inputs_seal_on_the_first_request() {
    LEDGER
        .scope(
            RefCell::new(Ledger::new(Arc::new(Fixture {
                name: "origin test",
                exemption: None,
            }))),
            async {
                origin_text("caller-value");
                origin_json(br#"{"number":42}"#);
                assert!(LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Text("caller-value").exact())
                }));
                assert!(LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Text("42").decimal(true).unwrap())
                }));
                request("test.first", true).unwrap();
                origin_text("later-value");
                assert!(!LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Text("later-value").exact())
                }));
            },
        )
        .await;
}

#[tokio::test]
async fn defaulted_input_fields_do_not_become_origins() {
    #[derive(Default, serde::Serialize)]
    struct Page {
        page: i64,
        size: i64,
    }
    LEDGER
        .scope(
            RefCell::new(Ledger::new(Arc::new(Fixture {
                name: "default inputs",
                exemption: None,
            }))),
            async {
                origin::input(&Page::default(), Some(&Page::default()));
                assert!(LEDGER.with(|ledger| ledger.borrow().origins.is_empty()));
                origin::input(&Page { page: 4, size: 0 }, Some(&Page::default()));
                assert!(LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Number("4").exact())
                }));
                assert!(!LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Number("0").exact())
                }));
            },
        )
        .await;
}

#[tokio::test]
async fn optional_false_differs_from_an_omitted_default() {
    #[derive(Default, serde::Serialize)]
    struct Flags {
        #[serde(skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    }
    LEDGER
        .scope(
            RefCell::new(Ledger::new(Arc::new(Fixture {
                name: "optional origin",
                exemption: None,
            }))),
            async {
                origin::input(
                    &Flags {
                        enabled: Some(false),
                    },
                    Some(&Flags::default()),
                );
                assert!(LEDGER.with(|ledger| {
                    ledger
                        .borrow()
                        .origins
                        .contains(&Scalar::Boolean("false").exact())
                }));
            },
        )
        .await;
}

#[tokio::test]
async fn database_credentials_are_not_origin_values() {
    let user_fingerprint = Scalar::Text("toy-user-credential").exact();
    let password_fingerprint = Scalar::Text("toy-password-credential").exact();
    let input = crate::database::CreateDatabaseInstanceInput::new(
        "instance-name",
        "zone-id",
        12,
        "storage-kind",
        20,
        "vpc-id",
        "subnet-id",
        "database-name",
        "toy-user-credential",
        crate::Secret::new("toy-password-credential"),
    );
    LEDGER
        .scope(
            RefCell::new(Ledger::new(Arc::new(Fixture {
                name: "database credentials",
                exemption: None,
            }))),
            async {
                origin::input(&input, None);
                LEDGER.with(|ledger| {
                    let ledger = ledger.borrow();
                    assert!(
                        ledger
                            .origins
                            .contains(&Scalar::Text("instance-name").exact())
                    );
                    assert!(!ledger.origins.contains(&user_fingerprint));
                    assert!(!ledger.origins.contains(&password_fingerprint));
                });
            },
        )
        .await;
}

#[tokio::test]
async fn only_offline_selected_project_becomes_an_origin() {
    let password_fingerprint = Scalar::Text("unselected-env-password").exact();
    struct Source;
    impl crate::ConfigSource for Source {
        fn var_os(&self, name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
            match name.to_str()? {
                "GREENNODE_PROJECT_ID" => Some("unselected-env-project".into()),
                "G_PASSWORD" => Some("unselected-env-password".into()),
                _ => None,
            }
        }
    }
    let ctx = crate::RequestContext::new().0;
    let options = crate::ConfigOptions::default()
        .with_region("test-region".into())
        .with_project_id("selected-project".into())
        .with_static_token(crate::Secret::new("toy-token"));
    let config = crate::Config::load(&ctx, options, &Source).await.unwrap();
    LEDGER
        .scope(
            RefCell::new(Ledger::new(Arc::new(Fixture {
                name: "selected configuration",
                exemption: None,
            }))),
            async {
                config.session().record_origin_input(&(), None);
                LEDGER.with(|ledger| {
                    let ledger = ledger.borrow();
                    assert!(
                        ledger
                            .origins
                            .contains(&Scalar::Text("selected-project").exact())
                    );
                    assert!(
                        !ledger
                            .origins
                            .contains(&Scalar::Text("unselected-env-project").exact())
                    );
                    assert!(!ledger.origins.contains(&password_fingerprint));
                });
            },
        )
        .await;
}

#[test]
fn monitor_check_request_credentials_are_not_response_operands() {
    let producer = Producer::new("monitor.GetCheck");
    let raw: &RawValue = serde_json::from_str(r#"{"Config":{"Request":{"URL":"toy-secret-url","Headers":{"X":"toy-secret-header"},"Query":{"q":"toy-secret-query"},"Body":"toy-secret-body","Method":"visible-method"}}}"#).unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    for secret in [
        "toy-secret-url",
        "toy-secret-header",
        "toy-secret-query",
        "toy-secret-body",
    ] {
        assert!(
            !fields
                .iter()
                .any(|(value, _)| *value == Scalar::Text(secret).exact())
        );
    }
    assert!(
        fields
            .iter()
            .any(|(value, _)| *value == Scalar::Text("visible-method").exact())
    );
}

#[test]
fn monitor_channel_address_operands_respect_channel_type() {
    let producer = Producer::new("monitor.GetChannel");
    for (kind, address, expected) in [
        ("Webhook", "toy-webhook-secret", false),
        ("Email", "visible-email-address", true),
    ] {
        let raw = RawValue::from_string(format!(
            r#"{{"Type":"{kind}","Address":"{address}","MetricMappingID":"mapping"}}"#
        ))
        .unwrap();
        let mut fields = BTreeSet::new();
        producer.collect(
            &raw,
            &Shape::Any,
            request_roles::FlowRole::ordinary("value"),
            &mut fields,
            0,
        );
        assert_eq!(
            fields
                .iter()
                .any(|(value, _)| *value == Scalar::Text(address).exact()),
            expected
        );
    }
}

#[test]
fn billing_account_secret_is_not_a_response_operand() {
    let producer = Producer::new("billingresources.GetAccount");
    let raw: &RawValue = serde_json::from_str(r#"{"accountId":"toy-account-secret"}"#).unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    assert!(fields.is_empty());
}

#[test]
fn monitor_log_alarm_queries_and_filters_are_not_response_operands() {
    let producer = Producer::new("monitor.GetAlarm");
    let raw: &RawValue = serde_json::from_str(r#"{"Log":{"LogProjectID":"log-project-1","QueryString":"toy-secret-query","Filter":{"value":"toy-secret-filter"}}}"#).unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    for secret in ["toy-secret-query", "toy-secret-filter"] {
        assert!(
            !fields
                .iter()
                .any(|(value, _)| *value == Scalar::Text(secret).exact())
        );
    }
    assert!(
        fields
            .iter()
            .any(|(value, _)| *value == Scalar::Text("log-project-1").exact())
    );
}

#[test]
fn listener_header_values_are_not_response_operands() {
    let secret_fingerprint = Scalar::Text("toy-header-secret").exact();
    let producer = Producer::new("loadbalancer.GetListener");
    let raw: &RawValue = serde_json::from_str(
        r#"{"InsertHeaders":[{"HeaderName":"X-Example","HeaderValue":"toy-header-secret"}]}"#,
    )
    .unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    assert!(
        fields
            .iter()
            .any(|(value, _)| *value == Scalar::Text("X-Example").exact())
    );
    assert!(!fields.iter().any(|(value, _)| *value == secret_fingerprint));
}

#[test]
fn cdn_rule_values_do_not_register_secret_operands() {
    let secret_fingerprint = Scalar::Text("toy-rule-secret").exact();
    let producer = Producer::new("cdn.GetWebAccelerator");
    let raw: &RawValue = serde_json::from_str(
        r#"{"DefaultRuleActions":[{"ID":"rule-1","Name":"header","Value":"toy-rule-secret"}]}"#,
    )
    .unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    assert!(
        fields
            .iter()
            .any(|(value, _)| *value == Scalar::Text("rule-1").exact())
    );
    assert!(!fields.iter().any(|(value, _)| *value == secret_fingerprint));
}

#[test]
fn monitor_assertion_targets_are_not_response_operands() {
    let secret_fingerprint = Scalar::Text("toy-assertion-secret").exact();
    let producer = Producer::new("monitor.GetCheck");
    let raw: &RawValue = serde_json::from_str(r#"{"Config":{"Assertions":[{"Type":"status_code","Operator":"matches","Target":"toy-assertion-secret"}]}}"#).unwrap();
    let mut fields = BTreeSet::new();
    producer.collect(
        raw,
        &Shape::Any,
        request_roles::FlowRole::ordinary("value"),
        &mut fields,
        0,
    );
    assert!(
        fields
            .iter()
            .any(|(value, _)| *value == Scalar::Text("status_code").exact())
    );
    assert!(!fields.iter().any(|(value, _)| *value == secret_fingerprint));
}

#[tokio::test]
async fn redacted_public_cdn_range_is_not_a_response_operand() {
    use crate::testing::{Product, Response, Server, with_product_loopback};
    let secret_fingerprint = Scalar::Text("14.225.2.32/28").exact();
    let body = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cdn/faq-vcdn.html"
    ));
    let server = Server::start(vec![Response::Http {
        status: "200 OK".into(),
        headers: vec![
            ("Content-Length".into(), body.len().to_string()),
            ("Content-Type".into(), "text/html".into()),
        ],
        body: body.as_bytes().to_vec(),
    }]);
    let options = crate::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(crate::Secret::new("14.225.2.32/28"))
        .with_endpoint_overrides(crate::EndpointOverrides {
            cdn_docs: Some(format!("{}/", server.origin)),
            ..Default::default()
        });
    let config = crate::Config::new(with_product_loopback(Product::Cdn, options, &server)).unwrap();
    crate::RequestContext::with_response_screening(async {
        let client = crate::cdn::Client::new(&config);
        assert!(
            client
                .list_ip_ranges(
                    &crate::RequestContext::new().0,
                    crate::cdn::ListIpRangesInput
                )
                .await
                .is_ok()
        );
        LEDGER.with(|ledger| {
            let candidates = ledger.borrow().matches(None, None).unwrap();
            assert!(!candidates.contains_key(&secret_fingerprint));
        });
    })
    .await;
    assert_eq!(server.requests(), 1);
}
