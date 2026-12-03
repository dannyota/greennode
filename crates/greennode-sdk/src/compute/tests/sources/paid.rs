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

    for (extra, expected_requests, expect_ok) in [(LATE, 8, false), (ORDINARY, 9, true)] {
        let server = TestServer::start(vec![
            empty_inv(ORDINARY),
            group_reply(ORDINARY),
            rules_reply(ORDINARY),
            quote_body(20.0, ORDINARY),
            group_reply(ORDINARY),
            rules_reply(ORDINARY),
            ack_reply(ORDINARY),
            server_body("ACTIVE", "flavor-1", extra),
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
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}
