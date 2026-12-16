use super::*;

#[tokio::test]
async fn update_settlement_declares_preflight_source() {
    let server = Server::start(vec![reply(ACTIVE), reply(UPDATED), reply(ACTIVE)]);
    let client = cdn_client(&server);
    let result = flow_check_scope(
        "cdn update settlement preflight",
        None,
        client.update_web_accelerator(
            &RequestContext::new().0,
            UpdateWebAcceleratorInput {
                origin_host_header: Some("new.example.test".into()),
                ..UpdateWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), 3);
    assert!(result.is_ok());
}

#[tokio::test]
async fn analytics_reads_ignore_dropped_fields() {
    let cases = [
        (
            "traffic",
            include_str!("../../../tests/fixtures/cdn/analytics-traffic.json"),
        ),
        (
            "rate",
            include_str!("../../../tests/fixtures/cdn/analytics-traffic.json"),
        ),
        (
            "cache",
            include_str!("../../../tests/fixtures/cdn/analytics-cache-status.json"),
        ),
        (
            "codes",
            include_str!("../../../tests/fixtures/cdn/analytics-http-codes.json"),
        ),
        (
            "report",
            include_str!("../../../tests/fixtures/cdn/analytics-traffic-report.json"),
        ),
    ];
    let mut observed = Vec::new();
    for (kind, fixture) in cases {
        let mut first: Value = serde_json::from_str(fixture).unwrap();
        first["ignored"] = json!("independent-cdn");
        let second = data_field(ACTIVE, "cdnId", json!("independent-cdn"));
        let server = Server::start(vec![reply(&first.to_string()), reply(&second)]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let result = flow_check_scope(
            "cdn analytics projection",
            None,
            RequestContext::with_response_screening(async {
                let mut range = Range::new(vec!["cdn.example.test".into()]);
                range.period = "24h".into();
                match kind {
                    "traffic" => client.get_traffic(&ctx, range).await.map(drop).unwrap(),
                    "rate" => client
                        .get_request_rate(&ctx, range)
                        .await
                        .map(drop)
                        .unwrap(),
                    "cache" => client
                        .get_cache_status(&ctx, range)
                        .await
                        .map(drop)
                        .unwrap(),
                    "codes" => client.get_http_codes(&ctx, range).await.map(drop).unwrap(),
                    "report" => client
                        .get_traffic_report(
                            &ctx,
                            GetTrafficReportInput::new(
                                vec!["cdn.example.test".into()],
                                "2000-01-01",
                                "2000-01-02",
                            ),
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                client
                    .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("independent-cdn"))
                    .await
            }),
        )
        .await;
        observed.push((server.requests(), result.is_ok()));
    }
    assert_eq!(observed, [(2, true); 5]);
}

#[tokio::test]
async fn certificate_and_key_reads_ignore_dropped_fields() {
    let cases = [
        (
            "list-certs",
            include_str!("../../../tests/fixtures/cdn/certificate-list.json"),
            "cert-1",
        ),
        (
            "get-cert",
            include_str!("../../../tests/fixtures/cdn/certificate-detail.json"),
            "cert-1",
        ),
        (
            "keys",
            include_str!("../../../tests/fixtures/cdn/apikey-list.json"),
            "123",
        ),
    ];
    let mut observed = Vec::new();
    for (kind, fixture, known_id) in cases {
        let mut first: Value = serde_json::from_str(fixture).unwrap();
        first["ignored"] = json!("independent-cdn");
        if kind == "get-cert" {
            first["data"]["cdnSslcertificateId"] = json!(known_id);
            first["data"]["commonName"] = json!("derived-cert");
        } else if kind == "list-certs" {
            first["data"][0]["cdnSslcertificateId"] = json!(known_id);
        } else {
            first["data"][0]["apiKeyId"] = json!(123);
        }
        let second = data_field(ACTIVE, "cdnId", json!("independent-cdn"));
        let third = data_field(ACTIVE, "cdnId", json!(known_id));
        let server = Server::start(vec![
            reply(&first.to_string()),
            reply(&second),
            reply(&third),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let (independent, known) = flow_check_scope(
            "cdn metadata projection",
            None,
            RequestContext::with_response_screening(async {
                match kind {
                    "list-certs" => client
                        .list_certificates(&ctx, ListCertificatesInput)
                        .await
                        .map(drop)
                        .unwrap(),
                    "get-cert" => client
                        .get_certificate(&ctx, GetCertificateInput::new(known_id))
                        .await
                        .map(drop)
                        .unwrap(),
                    "keys" => client
                        .list_api_keys(&ctx, ListApiKeysInput)
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                let independent = client
                    .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("independent-cdn"))
                    .await;
                let known = client
                    .get_web_accelerator(
                        &ctx,
                        GetWebAcceleratorInput::new(if kind == "get-cert" {
                            "derived-cert"
                        } else {
                            known_id
                        }),
                    )
                    .await;
                (independent, known)
            }),
        )
        .await;
        let refused = known.err().is_some_and(|failure| {
            failure
                .error()
                .api_error()
                .is_some_and(|api| api.code() == "ResponseSourceCheck")
        });
        observed.push((server.requests(), independent.is_ok(), refused));
    }
    assert_eq!(observed, [(2, true, true); 3]);
}

#[tokio::test]
async fn accelerator_list_ignores_dropped_fields_before_independent_read() {
    let fixture = include_str!("../../../tests/fixtures/cdn/webaccelerator-list.json");
    let mut first: Value = serde_json::from_str(fixture).unwrap();
    first["data"][0]["cdnId"] = json!("cdn-1");
    first["ignored"] = json!("independent-cdn");
    let second = data_field(ACTIVE, "cdnId", json!("independent-cdn"));
    let server = Server::start(vec![
        reply(&first.to_string()),
        reply(&second),
        reply(ACTIVE),
    ]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "cdn accelerator list projection",
        None,
        RequestContext::with_response_screening(async {
            client
                .list_web_accelerators(&ctx, ListWebAcceleratorsInput)
                .await
                .unwrap();
            let independent = client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("independent-cdn"))
                .await;
            let known = client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("cdn-1"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn purge_ack_ignores_dropped_fields_before_independent_read() {
    let acknowledgement = envelope_field(PURGED, "ignored", json!("independent-cdn"));
    let detail = data_field(ACTIVE, "cdnId", json!("independent-cdn"));
    let server = Server::start(vec![reply(&acknowledgement), reply(&detail)]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    let result = flow_check_scope(
        "cdn purge acknowledgement projection",
        None,
        RequestContext::with_response_screening(async {
            client
                .purge_paths(
                    &ctx,
                    PurgePathsInput::new("cdn.example.test", vec!["/a".into()]),
                )
                .await
                .unwrap();
            client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("independent-cdn"))
                .await
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(result.is_ok());
}

#[tokio::test]
async fn detail_read_ignores_dropped_fields_before_independent_read() {
    let first = data_field(
        &data_field(ACTIVE, "domainName", json!("derived-cdn")),
        "ignored",
        json!("independent-cdn"),
    );
    let second = data_field(ACTIVE, "cdnId", json!("independent-cdn"));
    let server = Server::start(vec![reply(&first), reply(&second), reply(ACTIVE)]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    let (independent, known) = flow_check_scope(
        "cdn detail projection",
        None,
        RequestContext::with_response_screening(async {
            client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("cdn-1"))
                .await
                .unwrap();
            let independent = client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("independent-cdn"))
                .await;
            let known = client
                .get_web_accelerator(&ctx, GetWebAcceleratorInput::new("derived-cdn"))
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn update_origin_excludes_host_header_value() {
    let server = Server::start(vec![]);
    let client = cdn_client(&server);
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let secret = "toy-header-secret";
    crate::testing::flow_check_composite_scope("cdn header origin", None, async {
        let mut input = UpdateWebAcceleratorInput::new("public-cdn-id");
        input.origin_host_header = Some(secret.into());
        let _ = client.update_web_accelerator(&ctx, input).await;
        assert!(crate::testing::flow_origin_contains("public-cdn-id"));
        assert!(!crate::testing::flow_origin_contains(secret));
    })
    .await;
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn purge_origin_excludes_paths_with_query_credentials() {
    let server = Server::start(vec![]);
    let client = cdn_client(&server);
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let secret = "/asset?token=toy-token";
    crate::testing::flow_check_composite_scope("cdn purge origin", None, async {
        let input = PurgePathsInput::new("public-cdn-domain", vec![secret.into()]);
        let _ = client.purge_paths(&ctx, input).await;
        assert!(crate::testing::flow_origin_contains("public-cdn-domain"));
        assert!(!crate::testing::flow_origin_contains(secret));
    })
    .await;
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn counts_reserved_key_matches_malformed_inner_json() {
    let mut results = Vec::new();
    for inner in [
        r#"{"ok":1,"$serde_json::private::RawValue":2}"#,
        "{",
        r#"{"ok":1}"#,
    ] {
        let outer = json!({"success": true, "code": 200, "data": inner}).to_string();
        let server = Server::start(vec![reply(&outer)]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let mut range = Range::new(vec!["cdn.example.test".into()]);
        range.period = "24h".into();
        let result = client.get_cache_status(&ctx, range).await;
        results.push(result.err().map(|failure| {
            let error = failure.error();
            error.api_error().map(|api| api.code().to_owned())
        }));
    }
    assert!(results[0].is_some());
    assert_eq!(results[0], results[1]);
    assert!(results[2].is_none());
}
