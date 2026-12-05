use super::*;

#[tokio::test]
async fn zone_lookup_rechecks_engine_eligibility() {
    assert_eq!(
        recheck_create_catalogue_parent(0, 1).await,
        (1, Some(WriteDispatch::NotSent)),
    );
}

#[tokio::test]
async fn flavor_lookup_rechecks_each_catalogue_parent() {
    let engine = recheck_create_catalogue_parent(0, 2).await;
    let zones = recheck_create_catalogue_parent(1, 2).await;
    assert_eq!([engine, zones], [(2, Some(WriteDispatch::NotSent)); 2]);
}

#[tokio::test]
async fn create_rechecks_each_downstream_catalogue_parent() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for requests in 3..=5 {
        for dirty in 0..requests {
            actual.push((
                dirty,
                requests,
                recheck_create_catalogue_parent(dirty, requests).await,
            ));
            expected.push((dirty, requests, (requests, Some(WriteDispatch::NotSent))));
        }
    }
    assert_eq!(actual, expected);
}

async fn recheck_create_catalogue_parent(
    dirty: usize,
    requests: usize,
) -> (usize, Option<WriteDispatch>) {
    const LATER: &str = "late-database-catalogue-bearer";
    let mut replies = catalogs();
    let Response::Http { body, .. } = &replies[dirty] else {
        unreachable!()
    };
    let mut catalog: serde_json::Value = serde_json::from_slice(body).unwrap();
    catalog["unused"] = serde_json::json!(LATER);
    replies[dirty] = response("200 OK", catalog.to_string().as_bytes());
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(response("200 OK", DETAIL));
    let server = Server::start(replies);
    let client = Client::new(
        &Config::new(with_write_loopback(
            Product::Database,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("project-1".into())
                .with_credentials_provider(Arc::new(Rotating(0.into(), requests, LATER))),
            &server,
        ))
        .unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "database create late catalogue parent",
        &[],
        None,
        client.create_database_instance(&ctx, create_input()),
    )
    .await;
    let dispatch = result.err().map(|failure| {
        assert!(failure.partial().is_none());
        failure.write_dispatch()
    });
    (server.requests(), dispatch)
}

struct PollClock(crate::TestClock);

impl PollClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(crate::TestClock::new(
            time::OffsetDateTime::UNIX_EPOCH,
        )))
    }
}

impl crate::Clock for PollClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }

    fn monotonic_now(&self) -> tokio::time::Instant {
        self.0.monotonic_now()
    }

    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let remaining = deadline.saturating_duration_since(self.0.monotonic_now());
        if !remaining.is_zero() && remaining <= std::time::Duration::from_secs(10) {
            Box::pin(async move { self.0.advance(remaining) })
        } else {
            self.0.sleep_until(deadline)
        }
    }
}

fn polling_client(server: &Server, rotate_after: usize, later: &'static str) -> Client {
    Client::new(
        &Config::new(with_write_loopback(
            Product::Database,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_project_id("project-1".into())
                .with_clock(PollClock::new())
                .with_credentials_provider(Arc::new(Rotating(0.into(), rotate_after, later))),
            server,
        ))
        .unwrap(),
    )
}

fn taint_json(body: &[u8], token: &str) -> Response {
    let mut decoded: serde_json::Value = serde_json::from_slice(body).unwrap();
    decoded["note"] = serde_json::json!(token);
    response("200 OK", decoded.to_string().as_bytes())
}

#[tokio::test]
async fn delete_preflight_rechecks_each_earlier_response_before_next_read() {
    const LATER: &str = "late-delete-preflight-bearer";
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for requests in 1..=4 {
        for dirty in 0..requests {
            let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
            let Response::Http { body, .. } = &replies[dirty] else {
                unreachable!()
            };
            replies[dirty] = taint_json(body, LATER);
            replies.push(response("204 No Content", b""));
            replies.push(database_absent());
            let server = delete_absence::locked_server(replies);
            let client = locked_polling_client(&server, requests + 1, LATER);
            let (ctx, _) = RequestContext::new();
            let result = crate::testing::flow_check_scope(
                "database delete preflight read dependency",
                &[],
                None,
                client.delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1")),
            )
            .await;
            let dispatch = result.err().map(|failure| {
                assert!(failure.partial().is_none());
                failure.write_dispatch()
            });
            delete_absence::assert_preflight_requests(&server, requests);
            actual.push((dirty, requests, server.requests(), dispatch));
            expected.push((dirty, requests, requests + 1, Some(WriteDispatch::NotSent)));
        }
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn create_polling_rechecks_acknowledgement_absence_and_continuation() {
    const LATER: &str = "late-create-poll-bearer";
    let clean_ack = br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#.as_slice();
    let dirty_ack = format!(r#"{{"code":200,"data":[{{"resourceId":"db-1"}}],"note":"{LATER}"}}"#);
    let building = String::from_utf8(DETAIL.to_vec())
        .unwrap()
        .replace(r#""status":"ACTIVE""#, r#""status":"BUILDING""#);
    let dirty_building = {
        let mut value: serde_json::Value = serde_json::from_str(&building).unwrap();
        value["note"] = serde_json::json!(LATER);
        value.to_string()
    };
    let dirty_404 = format!(r#"{{"message":"{LATER}"}}"#);

    struct Case {
        tail: Vec<Response>,
        rotate_after: usize,
        expected_requests: usize,
        expect_ok: bool,
        expect_partial: Option<&'static str>,
    }
    let cases = [
        Case {
            tail: vec![
                response("200 OK", dirty_ack.as_bytes()),
                response("200 OK", DETAIL),
            ],
            rotate_after: 6,
            expected_requests: 6,
            expect_ok: false,
            expect_partial: None,
        },
        Case {
            tail: vec![
                response("200 OK", clean_ack),
                response("404 Not Found", dirty_404.as_bytes()),
                response("200 OK", DETAIL),
            ],
            rotate_after: 7,
            expected_requests: 7,
            expect_ok: false,
            expect_partial: Some("db-1"),
        },
        Case {
            tail: vec![
                response("200 OK", clean_ack),
                response("200 OK", dirty_building.as_bytes()),
                response("200 OK", DETAIL),
            ],
            rotate_after: 7,
            expected_requests: 7,
            expect_ok: false,
            expect_partial: Some("db-1"),
        },
        Case {
            tail: vec![
                response("200 OK", clean_ack),
                response("404 Not Found", dirty_404.as_bytes()),
                response("200 OK", building.as_bytes()),
                response("200 OK", DETAIL),
            ],
            rotate_after: 8,
            expected_requests: 9,
            expect_ok: true,
            expect_partial: None,
        },
        Case {
            tail: vec![
                response("200 OK", clean_ack),
                response("200 OK", building.as_bytes()),
                response("200 OK", DETAIL),
            ],
            rotate_after: 99,
            expected_requests: 8,
            expect_ok: true,
            expect_partial: None,
        },
    ];

    for Case {
        tail,
        rotate_after,
        expected_requests,
        expect_ok,
        expect_partial,
    } in cases
    {
        let mut replies = catalogs();
        replies.extend(tail);
        let server = Server::start(replies);
        let client = polling_client(&server, rotate_after, LATER);
        let (ctx, _) = RequestContext::new();
        let result = crate::testing::flow_check_scope(
            "database create confirmation polling",
            &[],
            None,
            client.create_database_instance(&ctx, create_input()),
        )
        .await;
        assert_eq!(server.requests(), expected_requests);
        if expect_ok {
            assert_eq!(result.unwrap().instance.id, "db-1");
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(
                failure.partial().map(|out| out.instance.id.as_str()),
                expect_partial
            );
        }
    }
}

#[tokio::test]
async fn delete_polling_rechecks_preflight_reply_and_continuation() {
    const LATER: &str = "late-delete-poll-bearer";
    let deleting = String::from_utf8(DETAIL.to_vec())
        .unwrap()
        .replace(r#""status":"ACTIVE""#, r#""status":"DELETING""#);
    let dirty_deleting = {
        let mut value: serde_json::Value = serde_json::from_str(&deleting).unwrap();
        value["note"] = serde_json::json!(LATER);
        value.to_string()
    };
    let dirty_reply = format!(r#"{{"data":[{{"success":true}}],"note":"{LATER}"}}"#);

    for dirty in 0..=4 {
        let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
        let Response::Http { body, .. } = &replies[dirty] else {
            unreachable!()
        };
        replies[dirty] = taint_json(body, LATER);
        replies.extend([response("204 No Content", b""), database_absent()]);
        let server = delete_absence::locked_server(replies);
        let client = locked_polling_client(&server, 8, LATER);
        let (ctx, _) = RequestContext::new();
        let failure = crate::testing::flow_check_scope(
            "database delete poll1 preflight",
            &[],
            None,
            client.delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1")),
        )
        .await
        .unwrap_err();
        delete_absence::assert_database_polls(&server, true, 0);
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    }

    struct Case {
        dirty_preflight: Option<usize>,
        tail: Vec<Response>,
        rotate_after: usize,
        expected_requests: usize,
        expect_ok: bool,
    }
    let cases = [
        Case {
            dirty_preflight: None,
            tail: vec![
                response("200 OK", dirty_reply.as_bytes()),
                database_absent(),
            ],
            rotate_after: 8,
            expected_requests: 8,
            expect_ok: false,
        },
        Case {
            dirty_preflight: None,
            tail: vec![
                response("204 No Content", b""),
                response("200 OK", dirty_deleting.as_bytes()),
                database_absent(),
            ],
            rotate_after: 9,
            expected_requests: 9,
            expect_ok: false,
        },
        Case {
            dirty_preflight: Some(0),
            tail: vec![
                response("204 No Content", b""),
                response("200 OK", deleting.as_bytes()),
                database_absent(),
            ],
            rotate_after: 9,
            expected_requests: 9,
            expect_ok: false,
        },
        Case {
            dirty_preflight: None,
            tail: vec![
                response("204 No Content", b""),
                response("200 OK", deleting.as_bytes()),
                database_absent(),
            ],
            rotate_after: 99,
            expected_requests: 10,
            expect_ok: true,
        },
    ];

    for Case {
        dirty_preflight,
        tail,
        rotate_after,
        expected_requests,
        expect_ok,
    } in cases
    {
        let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
        if let Some(dirty) = dirty_preflight {
            let Response::Http { body, .. } = &replies[dirty] else {
                unreachable!()
            };
            replies[dirty] = taint_json(body, LATER);
        }
        replies.extend(tail);
        let server = delete_absence::locked_server(replies);
        let client = locked_polling_client(&server, rotate_after, LATER);
        let (ctx, _) = RequestContext::new();
        let result = crate::testing::flow_check_scope(
            "database delete confirmation polling",
            &[],
            None,
            client.delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1")),
        )
        .await;
        delete_absence::assert_database_polls(&server, true, expected_requests - 8);
        if expect_ok {
            assert!(result.unwrap().deleted);
        } else {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        }
    }
}

#[tokio::test]
async fn delete_carries_discovered_project_proof_and_keeps_configured_unchanged() {
    const LATER: &str = "late-delete-discovered-project-bearer";
    let projects = |extra: &str| {
        response(
            "200 OK",
            format!(r#"{{"projects":[{{"projectId":"project-1","region":"hcm-3","ignored":"{extra}"}}]}}"#)
                .as_bytes(),
        )
    };
    let build_client = |server: &Server, configured: bool, rotate_after: usize| {
        let mut options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(PollClock::new())
            .with_credentials_provider(Arc::new(Rotating(0.into(), rotate_after, LATER)));
        if configured {
            options = options.with_project_id("project-1".into());
        }
        let options = with_write_loopback(Product::Database, options, server);
        let options = with_write_loopback(Product::Vserver, options, server);
        let options = with_write_loopback(Product::Dashboard, options, server);
        Client::new(&Config::new(options).unwrap())
    };
    let unconfigured_replies = |extra: &str| {
        let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
        replies.insert(1, projects(extra));
        replies.extend([response("204 No Content", b""), database_absent()]);
        replies
    };

    for rotate_after in 2..=6 {
        let server = delete_absence::locked_server(unconfigured_replies(LATER));
        let client = build_client(&server, false, rotate_after + 1);
        let (ctx, _) = RequestContext::new();
        let failure = client
            .delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1"))
            .await
            .unwrap_err();
        assert_discovered_requests(&server, rotate_after + 1);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.partial().is_none());
        assert!(
            server
                .heads()
                .iter()
                .all(|head| !head.starts_with(b"POST "))
        );
    }

    let server = delete_absence::locked_server(unconfigured_replies("clean-discovery"));
    let client = build_client(&server, false, 99);
    let (ctx, _) = RequestContext::new();
    let output = client
        .delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1"))
        .await
        .unwrap();
    assert!(output.deleted);
    assert_discovered_requests(&server, 10);
    assert!(server.heads()[2].starts_with(b"GET /v1/projects "));

    let mut configured_replies = delete_reads(br#"{"code":200,"data":[]}"#);
    configured_replies.extend([response("204 No Content", b""), database_absent()]);
    let server = delete_absence::locked_server(configured_replies);
    let client = build_client(&server, true, 99);
    let output = client
        .delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1"))
        .await
        .unwrap();
    assert!(output.deleted);
    delete_absence::assert_database_requests(&server, true, true);
    assert!(
        server
            .heads()
            .iter()
            .all(|head| !head.starts_with(b"GET /v1/projects "))
    );

    let mut cached_replies = unconfigured_replies(LATER);
    cached_replies.extend(delete_reads(br#"{"code":200,"data":[]}"#));
    cached_replies.extend([response("204 No Content", b""), database_absent()]);
    let server = delete_absence::locked_server(cached_replies);
    let client = build_client(&server, false, 16);
    assert!(
        client
            .delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1"))
            .await
            .unwrap()
            .deleted
    );
    assert_discovered_requests(&server, 10);
    let failure = client
        .delete_database_instance(&ctx, DeleteDatabaseInstanceInput::new("db-1"))
        .await
        .unwrap_err();
    assert_discovered_requests(&server, 16);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.partial().is_none());
}

fn locked_polling_client(server: &Server, rotate_after: usize, later: &'static str) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_clock(PollClock::new())
        .with_credentials_provider(Arc::new(Rotating(0.into(), rotate_after, later)));
    let options = with_write_loopback(Product::Database, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

fn assert_discovered_requests(server: &Server, count: usize) {
    let expected = [
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
        ("GET", "/v1/projects"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances/zones"),
        ("GET", "/vdb-relational/v1/backups/insId/db-1"),
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("POST", "/vdb-relational/v1/database-instances/db-1/delete"),
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
        ("GET", "/accounts-api/v1/auth/userinfo"),
        ("GET", "/vdb-relational/v1/database-instances/id/db-1"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances"),
        ("GET", "/vdb-relational/v1/database-instances/zones"),
        ("GET", "/vdb-relational/v1/backups/insId/db-1"),
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), count);
    assert_eq!(heads.len(), count);
    for (head, (method, path)) in heads.iter().zip(&expected[..count]) {
        let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
        let mut parts = line.split_whitespace();
        assert_eq!(parts.next(), Some(*method));
        assert_eq!(parts.next().unwrap().split('?').next(), Some(*path));
    }
}
