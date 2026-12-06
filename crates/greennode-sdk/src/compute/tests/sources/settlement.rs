use serde_json::json;

use super::*;

#[tokio::test]
async fn delete_server_rechecks_preflight_inventory_and_settlement_sources() {
    let (ctx, _) = RequestContext::new();
    for (server_extra, inventory_extra, tokens, expected_requests, expect_ok) in [
        (LATE, ORDINARY, vec![EARLY, LATE, LATE], 1, false),
        (LATE, ORDINARY, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, LATE, vec![EARLY, EARLY, LATE], 2, false),
        (ORDINARY, ORDINARY, vec![EARLY, EARLY, EARLY], 3, true),
    ] {
        let server = locked_server(vec![
            server_body("ACTIVE", "flavor-1", server_extra),
            reply(json!([
                {"uuid": "volume-boot"},
                {"uuid": "volume-kept", "ignored": inventory_extra},
            ])),
            http(ACCEPTED, ""),
        ]);
        let mut tokens = [vec![EARLY, EARLY], tokens].concat();
        if expect_ok {
            tokens = vec![EARLY; 7];
        }
        let client = locked_client(&server, tokens);
        let result = flow(
            "delete_server_write_sources",
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    delete_volumes: false,
                    no_wait: true,
                },
            ),
        )
        .await;
        let expected_requests = expected_requests
            + if expect_ok {
                4
            } else if expected_requests <= 2 {
                2
            } else {
                4
            };
        assert_delete_requests(&server, expected_requests, "volume-kept");
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (server_extra, deleted_reply, expected_requests, expect_ok) in [
        (LATE, http("404 Not Found", r#"{"message":"The server server-1 was not found in the requested project inventory"}"#), 4, false),
        (ORDINARY, server_body("DELETED", "flavor-1", LATE), 4, false),
        (
            ORDINARY,
            http("404 Not Found", &json!({"message":format!("The server server-1 was not found in the requested project inventory {LATE}")}).to_string()),
            4,
            false,
        ),
        (ORDINARY, http("404 Not Found", r#"{"message":"The server server-1 was not found in the requested project inventory"}"#), 5, true),
    ] {
        let server = locked_server(vec![
            server_body("ACTIVE", "flavor-1", server_extra),
            reply(json!([
                {"uuid": "volume-boot"},
                {"uuid": "volume-kept"},
            ])),
            http(ACCEPTED, ""),
            deleted_reply,
            reply(json!({"data": {"uuid": "volume-kept", "status": "AVAILABLE"}})),
        ]);
        let client = locked_client(&server, vec![EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE]);
        let result = flow(
            "delete_server_settlement_volume_source",
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    delete_volumes: false,
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_delete_requests(&server, expected_requests + if expect_ok { 6 } else { 4 }, "volume-kept");
        if expect_ok {
            assert_eq!(result.unwrap().kept_volume_ids, ["volume-kept"]);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (absence_extra, expected_requests, expect_ok) in [(LATE, 5, false), (ORDINARY, 6, true)] {
        let server = locked_server(vec![
            server_body("ACTIVE", "flavor-1", ORDINARY),
            reply(json!([
                {"uuid": "volume-boot"},
                {"uuid": "volume-gone"},
                {"uuid": "volume-kept"},
            ])),
            http(ACCEPTED, ""),
            http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ),
            http(
                "404 Not Found",
                &json!({"message":format!("The volume volume-gone was not found in the requested project inventory {absence_extra}")}).to_string(),
            ),
            reply(json!({"data": {"uuid": "volume-kept", "status": "AVAILABLE"}})),
        ]);
        let client = locked_client(
            &server,
            vec![
                EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, EARLY, LATE,
            ],
        );
        let result = flow(
            "delete_server_prior_volume_absence_source",
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    delete_volumes: false,
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_delete_requests(
            &server,
            expected_requests + if expect_ok { 8 } else { 6 },
            "volume-gone",
        );
        if expect_ok {
            assert_eq!(result.unwrap().kept_volume_ids, ["volume-kept"]);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

#[tokio::test]
async fn server_settlement_continuation_rechecks_prior_poll_before_next_poll() {
    let (ctx, _) = RequestContext::new();
    for (extra, expected_requests, expect_ok) in [(LATE, 3, false), (ORDINARY, 4, true)] {
        let server = TestServer::start(vec![
            server_body("STOPPED", "flavor-1", ORDINARY),
            http(ACCEPTED, ""),
            server_body("STARTING", "flavor-1", extra),
            server_body("ACTIVE", "flavor-1", ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, LATE]);
        let result = flow(
            "start_server_poll_continuation",
            client.start_server(
                &ctx,
                StartServerInput {
                    server_id: "server-1".into(),
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }

        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", ORDINARY),
            http(ACCEPTED, ""),
            server_body("STOPPING", "flavor-1", extra),
            server_body("STOPPED", "flavor-1", ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, LATE]);
        let result = flow(
            "stop_server_poll_continuation",
            client.stop_server(
                &ctx,
                StopServerInput {
                    server_id: "server-1".into(),
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }

        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", ORDINARY),
            http(ACCEPTED, ""),
            server_body("REBOOTING", "flavor-1", extra),
            server_body("ACTIVE", "flavor-1", ORDINARY),
            server_body("ACTIVE", "flavor-1", ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, LATE, LATE]);
        let result = flow(
            "reboot_server_poll_continuation",
            client.reboot_server(
                &ctx,
                RebootServerInput {
                    server_id: "server-1".into(),
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), if expect_ok { 5 } else { 3 });
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }

    for (extra, expected_requests, expect_ok) in [(LATE, 4, false), (ORDINARY, 5, true)] {
        let server = TestServer::start(vec![
            server_body("ACTIVE", "flavor-1", ORDINARY),
            quote_body(20.0, ORDINARY),
            http(ACCEPTED, ""),
            server_body("RESIZING", "flavor-1", extra),
            server_body("ACTIVE", "flavor-2", ORDINARY),
        ]);
        let client = sequenced_client(&server, "hcm-3", vec![EARLY, EARLY, EARLY, EARLY, LATE]);
        let result = flow(
            "resize_server_poll_continuation",
            client.resize_server(
                &ctx,
                ResizeServerInput {
                    server_id: "server-1".into(),
                    flavor_id: "flavor-2".into(),
                    max_price: 25.0,
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }

        let server = locked_server(vec![
            server_body("ACTIVE", "flavor-1", ORDINARY),
            reply(json!([{"uuid": "volume-boot"}])),
            http(ACCEPTED, ""),
            server_body("DELETING", "flavor-1", extra),
            http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ),
        ]);
        let client = locked_client(
            &server,
            if expect_ok {
                vec![EARLY; 9]
            } else {
                [vec![EARLY; 8], vec![LATE]].concat()
            },
        );
        let result = flow(
            "delete_server_poll_continuation",
            client.delete_server(
                &ctx,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    delete_volumes: true,
                    no_wait: false,
                },
            ),
        )
        .await;
        assert_delete_polls(&server, expected_requests - 3);
        assert_eq!(result.is_ok(), expect_ok);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!format!("{failure:?}").contains(LATE));
        }
    }
}

fn locked_server(responses: Vec<Response>) -> TestServer {
    TestServer::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        )),
    )
}

fn locked_client(server: &TestServer, tokens: Vec<&'static str>) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let clock = crate::testing::clock_advancing_on_sleep(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(5),
    );
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_clock(Arc::new(clock))
        .with_credentials_provider(Sequence::new(tokens))
        .with_endpoint_overrides(EndpointOverrides {
            vserver: Some(format!("{}/", server.origin)),
            portal: Some(format!("{}/portal/", server.origin)),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Portal, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

fn assert_delete_requests(server: &TestServer, count: usize, first_volume: &str) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ".to_owned(),
        "GET /v1/projects ".into(),
        "GET /v2/project-1/servers/server-1 ".into(),
        "GET /v2/project-1/volumes/servers/server-1 ".into(),
        "GET /accounts-api/v1/auth/userinfo ".into(),
        "GET /v1/projects ".into(),
        "DELETE /v2/project-1/servers/server-1 ".into(),
        "GET /v2/project-1/servers/server-1 ".into(),
        "GET /accounts-api/v1/auth/userinfo ".into(),
        "GET /v1/projects ".into(),
        format!("GET /v2/project-1/volumes/{first_volume} "),
    ];
    if count > 12 {
        expected.push("GET /accounts-api/v1/auth/userinfo ".into());
        expected.push("GET /v1/projects ".into());
    }
    expected.push("GET /v2/project-1/volumes/volume-kept ".into());
    let heads = server.heads();
    assert_eq!(server.requests(), count);
    assert_eq!(heads.len(), count);
    for (head, expected) in heads.iter().zip(&expected[..count]) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

fn assert_delete_polls(server: &TestServer, polls: usize) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/servers/server-1 ",
        "GET /v2/project-1/volumes/servers/server-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /v2/project-1/servers/server-1 ",
    ];
    expected.extend(std::iter::repeat_n(
        "GET /v2/project-1/servers/server-1 ",
        polls,
    ));
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, path) in heads.iter().zip(expected) {
        assert!(head.starts_with(path.as_bytes()));
    }
}
