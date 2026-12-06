use super::*;

#[tokio::test]
async fn create_confirms_with_unrelated_endpoint_override() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(response("200 OK", DETAIL));
    let server = delete_absence::locked_server(replies);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_static_token(Secret::new(BEARER))
        .with_endpoint_overrides(crate::EndpointOverrides {
            dns: Some("https://override.invalid/".into()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Database, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    assert!(config.session().is_write_fixture(Product::Database));
    assert!(config.session().is_write_fixture(Product::Dashboard));
    assert!(
        config
            .session()
            .decision_endpoints_allowed("database", false)
    );
    let client = Client::new(&config);
    let output = client
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap();
    assert_eq!(output.instance.id, "db-1");
    assert_eq!(server.requests(), 8);
}

#[tokio::test]
async fn create_refuses_untrusted_caller_endpoint_before_any_send() {
    let server = Server::start(vec![]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_static_token(Secret::new(BEARER))
        .with_endpoint_overrides(crate::EndpointOverrides {
            dashboard: Some("https://override.invalid/".into()),
            ..Default::default()
        });
    let options = with_write_loopback(Product::Database, options, &server);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn ordinary_database_detail_does_not_probe_caller() {
    let server = Server::start(vec![response("200 OK", DETAIL)]);
    let output = fixture(&server)
        .get_database_instance(
            &RequestContext::new().0,
            GetDatabaseInstanceInput { id: "db-1".into() },
        )
        .await
        .unwrap();
    assert_eq!(output.instance.id, "db-1");
    let heads = server.heads();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].starts_with(b"GET /vdb-relational/v1/database-instances/id/db-1 "));
}

#[tokio::test]
async fn create_polls_reuse_caller_probe_for_same_bearer() {
    for first_missing in [false, true] {
        let mut replies = catalogs();
        replies.push(response(
            "200 OK",
            br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
        ));
        replies.push(response(
            "200 OK",
            br#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ));
        let building = std::str::from_utf8(DETAIL)
            .unwrap()
            .replace("ACTIVE", "BUILD");
        replies.push(if first_missing {
            database_absent()
        } else {
            response("200 OK", building.as_bytes())
        });
        replies.push(response("200 OK", DETAIL));
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_clock(sources::PollClock::new())
            .with_static_token(Secret::new(BEARER));
        let options = with_write_loopback(Product::Database, options, &server);
        let options = with_write_loopback(Product::Dashboard, options, &server);
        let client = Client::new(&Config::new(options).unwrap());
        let output = client
            .create_database_instance(&RequestContext::new().0, create_input())
            .await
            .unwrap();
        assert_eq!(output.instance.id, "db-1");
        let heads = server.heads();
        assert_eq!(
            heads
                .iter()
                .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
                .count(),
            1
        );
        assert_eq!(
            heads
                .iter()
                .filter(
                    |head| head.starts_with(b"GET /vdb-relational/v1/database-instances/id/db-1 ")
                )
                .count(),
            2
        );
    }
}

async fn rechecks_source_before_next_poll(taint_caller: bool) {
    {
        let mut replies = catalogs();
        let acknowledgement = if taint_caller {
            br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#.as_slice()
        } else {
            br#"{"code":200,"data":[{"resourceId":"db-1"}],"note":"second-bearer"}"#.as_slice()
        };
        let caller = if taint_caller {
            br#"{"userId":"user-1","accountId":1,"userType":"iam-user","note":"second-bearer"}"#
                .as_slice()
        } else {
            br#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#.as_slice()
        };
        let building = std::str::from_utf8(DETAIL)
            .unwrap()
            .replace("ACTIVE", "BUILD");
        replies.extend([
            response("200 OK", acknowledgement),
            response("200 OK", caller),
            response("200 OK", building.as_bytes()),
            response(
                "200 OK",
                br#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            ),
            response("200 OK", DETAIL),
        ]);
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_clock(sources::PollClock::new())
            .with_credentials_provider(Arc::new(Rotating(0.into(), 7, "second-bearer")));
        let options = with_write_loopback(Product::Database, options, &server);
        let options = with_write_loopback(Product::Dashboard, options, &server);
        let client = Client::new(&Config::new(options).unwrap());
        let failure = client
            .create_database_instance(&RequestContext::new().0, create_input())
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        let heads = server.heads();
        assert_eq!(
            heads
                .iter()
                .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
                .count(),
            1,
            "taint_caller={taint_caller}"
        );
        assert_eq!(
            heads
                .iter()
                .filter(
                    |head| head.starts_with(b"GET /vdb-relational/v1/database-instances/id/db-1 ")
                )
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn create_rechecks_acknowledgement_before_next_poll() {
    rechecks_source_before_next_poll(false).await;
}

#[tokio::test]
async fn create_rechecks_caller_before_next_poll() {
    rechecks_source_before_next_poll(true).await;
}

#[tokio::test]
async fn create_changed_caller_cannot_release_active_instance() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    let building = std::str::from_utf8(DETAIL)
        .unwrap()
        .replace("ACTIVE", "BUILD");
    replies.extend([
        response(
            "200 OK",
            br#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", building.as_bytes()),
        response(
            "200 OK",
            br#"{"userId":"user-2","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", DETAIL),
    ]);
    let server = Server::start(replies);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_clock(sources::PollClock::new())
        .with_credentials_provider(Arc::new(Rotating(0.into(), 7, "second-bearer")));
    let options = with_write_loopback(Product::Database, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.partial().is_none());
    let heads = server.heads();
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
            .count(),
        2
    );
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /vdb-relational/v1/database-instances/id/db-1 "))
            .count(),
        1
    );
}

#[tokio::test]
async fn create_refresh_reprobes_caller_and_does_not_repeat_recovery() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    let caller = br#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    replies.extend([
        response("200 OK", caller),
        response("401 Unauthorized", b"{}"),
        response("200 OK", caller),
        response("401 Unauthorized", b"{}"),
        response("200 OK", caller),
        response("200 OK", DETAIL),
    ]);
    let server = Server::start(replies);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("project-1".into())
        .with_clock(sources::PollClock::new())
        .with_credentials_provider(Arc::new(Rotating(0.into(), 7, "second-bearer")));
    let options = with_write_loopback(Product::Database, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let client = Client::new(&Config::new(options).unwrap());
    let failure = client
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    let heads = server.heads();
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
            .count(),
        2
    );
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /vdb-relational/v1/database-instances/id/db-1 "))
            .count(),
        2
    );
}

#[tokio::test]
async fn create_caller_refusal_stops_before_instance_poll() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(response("403 Forbidden", b"{}"));
    let server = Server::start(replies);
    let failure = delete_absence::fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.partial().unwrap().instance.id, "db-1");
    let heads = server.heads();
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"POST "))
            .count(),
        1
    );
    assert!(
        heads
            .last()
            .unwrap()
            .starts_with(b"GET /accounts-api/v1/auth/userinfo ")
    );
    assert!(
        !heads
            .iter()
            .any(|head| head.starts_with(b"GET /vdb-relational/v1/database-instances/id/"))
    );
}
