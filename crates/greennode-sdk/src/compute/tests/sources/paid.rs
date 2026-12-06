use serde_json::json;

use super::*;

fn create_input(floating: bool, no_wait: bool) -> CreateServerInput {
    CreateServerInput {
        name: "example".into(),
        zone_id: "zone-1".into(),
        flavor_id: "flavor-1".into(),
        image_id: "image-1".into(),
        vpc_id: "vpc-1".into(),
        subnet_id: "subnet-1".into(),
        security_group_ids: vec!["sg-1".into()],
        root_disk_size: 20,
        root_disk_type_id: "disk-1".into(),
        max_price: 50.0,
        ssh_key_id: "key-1".into(),
        attach_floating_ip: floating,
        no_wait,
        ..Default::default()
    }
}

fn inv_page(page: i64, total: i64, uuid: &str, name: &str, extra: &str) -> Response {
    reply(json!({
        "listData": [{"uuid": uuid, "name": name, "ignored": extra}],
        "page": page,
        "pageSize": 1,
        "totalPage": total,
        "totalItem": total,
    }))
}

fn empty_inv(extra: &str) -> Response {
    reply(json!({
        "listData": [],
        "page": 1,
        "pageSize": 10000,
        "totalPage": 0,
        "totalItem": 0,
        "ignored": extra,
    }))
}

fn group_reply(extra: &str) -> Response {
    reply(json!({
        "data": {"id": "sg-1", "name": "firewall", "ignored": extra}
    }))
}

fn rules_reply(extra: &str) -> Response {
    reply(json!({
        "data": [{
            "direction": "ingress",
            "etherType": "IPv4",
            "protocol": "TCP",
            "portRangeMin": 22,
            "portRangeMax": 22,
            "remoteIpPrefix": "192.0.2.8/32",
            "remoteGroupId": "sg-1",
            "ignored": extra,
        }]
    }))
}

fn ack_reply(extra: &str) -> Response {
    http(
        ACCEPTED,
        &json!({"data": {"uuid": "server-1"}, "ignored": extra}).to_string(),
    )
}

#[tokio::test]
async fn create_server_inventory_page_and_quote_recheck_prior_sources_before_peer() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expect_ok) in [(LATE, 1, false), (ORDINARY, 4, true)] {
        let server = TestServer::start(vec![
            inv_page(1, 2, "other-1", "first", extra),
            inv_page(2, 2, "other-2", "second", ORDINARY),
            quote_body(20.0, ORDINARY),
            ack_reply(ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE, LATE, LATE]);
        let result = flow(
            "create_server_inventory_page_chain",
            client.create_server(&ctx, create_input(false, true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (extra, expected_requests, expect_ok) in [(LATE, 1, false), (ORDINARY, 3, true)] {
        let server = TestServer::start(vec![
            empty_inv(extra),
            quote_body(20.0, ORDINARY),
            ack_reply(ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, LATE, LATE]);
        let result = flow(
            "create_server_quote_rechecks_inventory",
            client.create_server(&ctx, create_input(false, true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn create_server_write_rechecks_inventory_and_price_independently() {
    let (ctx, _) = RequestContext::new();
    for (inv_extra, quote_extra, tokens, expected_requests, expect_ok) in [
        (LATE, ORDINARY, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, LATE, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, "20.00"], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, EARLY], 3, true),
    ] {
        let server = TestServer::start(vec![
            empty_inv(inv_extra),
            quote_body(20.0, quote_extra),
            ack_reply(ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", tokens);
        let result = flow(
            "create_server_write_sources",
            client.create_server(&ctx, create_input(false, true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn create_server_floating_rechecks_each_gated_read_and_write_source() {
    let (ctx, _) = RequestContext::new();
    let cases = [
        (0, 1, 1, false),
        (1, 3, 3, false),
        (2, 3, 3, false),
        (3, 4, 4, false),
        (3, 5, 5, false),
        (4, 5, 5, false),
        (0, 7, 7, false),
        (1, 7, 7, false),
        (2, 7, 7, false),
        (3, 7, 7, false),
        (4, 7, 7, false),
        (5, 7, 7, false),
        (6, 7, 7, false),
        (99, 8, 8, true),
    ];
    for (dirty_index, rotate_at, expected_requests, expect_ok) in cases {
        let mark = |index: usize| {
            if index == dirty_index { LATE } else { ORDINARY }
        };
        let mut tokens = vec![EARLY; 8];
        for token in tokens.iter_mut().skip(rotate_at) {
            *token = LATE;
        }
        let server = TestServer::start(vec![
            empty_inv(mark(0)),
            group_reply(mark(1)),
            rules_reply(mark(2)),
            quote_body(20.0, mark(3)),
            quote_body(20.0, mark(4)),
            group_reply(mark(5)),
            rules_reply(mark(6)),
            ack_reply(ORDINARY),
        ]);
        let client = sequenced_client(&server, "han-2", tokens);
        let result = flow(
            "create_server_floating_sources",
            client.create_server(&ctx, create_input(true, true)),
        )
        .await;
        assert_eq!(
            server.requests(),
            expected_requests,
            "dirty={dirty_index} rotate={rotate_at}"
        );
        if expect_ok {
            let output = result.unwrap();
            assert_eq!(output.monthly_price, 40.0);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn quote_create_server_floating_rechecks_server_quote_before_ip_quote() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expect_ok) in [(LATE, 1, false), (ORDINARY, 2, true)] {
        let server = TestServer::start(vec![quote_body(20.0, extra), quote_body(20.0, ORDINARY)]);
        let client = sequenced_client(&server, "han-2", vec![EARLY, LATE]);
        let result = flow(
            "quote_create_server_floating_source",
            client.quote_create_server(&ctx, create_input(true, true)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            assert_eq!(result.unwrap().optimum_price, 40.0);
        } else {
            let failure = result.unwrap_err();
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn create_server_settlement_rechecks_absence_and_floating_continuation() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expect_ok) in [(LATE, 4, false), (ORDINARY, 5, true)] {
        let server = TestServer::start(vec![
            empty_inv(ORDINARY),
            quote_body(20.0, ORDINARY),
            ack_reply(ORDINARY),
            http("404 Not Found", &json!({"ignored": extra}).to_string()),
            server_body("ACTIVE", "flavor-1", ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, EARLY, LATE]);
        let result = flow(
            "create_server_404_continuation",
            client.create_server(&ctx, create_input(false, false)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (ack_extra, active_extra, expected_requests, expect_ok) in [
        (ORDINARY, LATE, 8, false),
        (LATE, ORDINARY, 8, false),
        (ORDINARY, ORDINARY, 9, true),
    ] {
        let server = TestServer::start(vec![
            empty_inv(ORDINARY),
            group_reply(ORDINARY),
            rules_reply(ORDINARY),
            quote_body(20.0, ORDINARY),
            group_reply(ORDINARY),
            rules_reply(ORDINARY),
            ack_reply(ack_extra),
            server_body("ACTIVE", "flavor-1", active_extra),
            reply(json!({
                "data": {
                    "uuid": "server-1",
                    "status": "ACTIVE",
                    "internalInterfaces": [{"floatingIp": "192.0.2.11", "floatingIpId": "ip-1"}],
                }
            })),
        ]);
        let client = sequenced_client(
            &server,
            "hcm-3",
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE],
        );
        let result = flow(
            "create_server_floating_address_continuation",
            client.create_server(&ctx, create_input(true, false)),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            if ack_extra == LATE {
                assert!(failure.partial().is_none());
            }
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

fn floating_quote_retry_client(server: &TestServer, token: &str) -> Client {
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_clock(crate::testing::retry_clock())
            .with_static_token(Secret::new(token))
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some(format!("{}/", server.origin)),
                portal: Some(format!("{}/portal/", server.origin)),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

#[tokio::test]
async fn floating_quote_preserves_error_redaction_and_retry_contract() {
    let (ctx, _) = RequestContext::new();
    let input = create_input(true, true);

    let clean_400 = TestServer::start(vec![http(
        "400 Bad Request",
        r#"{"code":"QuoteRefused","message":"flavor is not orderable"}"#,
    )]);
    let failure = floating_quote_retry_client(&clean_400, EARLY)
        .quote_create_server(&ctx, input.clone())
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(400));
    assert_eq!(api.code(), "QuoteRefused");
    assert_eq!(api.message(), "flavor is not orderable");
    assert_eq!(clean_400.requests(), 1);

    let reflected_400 = TestServer::start(vec![http(
        "400 Bad Request",
        &format!(r#"{{"code":"QuoteRefused","message":"bad {EARLY}"}}"#),
    )]);
    let failure = floating_quote_retry_client(&reflected_400, EARLY)
        .quote_create_server(&ctx, input.clone())
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(400));
    assert_eq!(api.code(), "QuoteRefused");
    assert_eq!(api.message(), "Bad Request");
    assert!(!format!("{failure:?}").contains(EARLY));
    assert_eq!(reflected_400.requests(), 1);

    let reflected_403 = TestServer::start(vec![http(
        "403 Forbidden",
        &format!(r#"{{"code":"Forbidden","message":"denied {EARLY}"}}"#),
    )]);
    let failure = floating_quote_retry_client(&reflected_403, EARLY)
        .quote_create_server(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::PermissionDenied);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(403));
    assert_eq!(api.message(), "Forbidden");
    assert!(!format!("{failure:?}").contains(EARLY));
    assert_eq!(reflected_403.requests(), 1);

    let retried_429 = TestServer::start(vec![
        http(
            "429 Too Many Requests",
            &format!(r#"{{"message":"slow down {EARLY}"}}"#),
        ),
        quote_body(20.0, ORDINARY),
    ]);
    let quote = floating_quote_retry_client(&retried_429, EARLY)
        .quote_create_server(&ctx, input.clone())
        .await
        .unwrap();
    assert_eq!(quote.optimum_price, 20.0);
    assert_eq!(retried_429.requests(), 2);

    let exhausted_502 = TestServer::start(vec![
        http("502 Bad Gateway", "Bad Gateway"),
        http("502 Bad Gateway", "Bad Gateway"),
        http("502 Bad Gateway", "Bad Gateway"),
        http("502 Bad Gateway", "Bad Gateway"),
    ]);
    let failure = floating_quote_retry_client(&exhausted_502, EARLY)
        .quote_create_server(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(502));
    assert_eq!(api.code(), "ServerError");
    assert_eq!(api.message(), "Bad Gateway");
    assert!(api.retryable());
    assert_eq!(exhausted_502.requests(), 4);
}

#[tokio::test]
async fn truncated_server_create_confirmation_stays_unsettled() {
    let server = TestServer::start(vec![
        empty_inv(ORDINARY),
        quote_body(20.0, ORDINARY),
        ack_reply(ORDINARY),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, EARLY]);
    let failure = flow(
        "truncated_server_create_confirmation",
        client.create_server(&RequestContext::new().0, create_input(false, false)),
    )
    .await
    .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}
