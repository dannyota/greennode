use super::*;

fn caller() -> crate::testing::Response {
    response(
        "200 OK",
        None,
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
    )
}

fn project() -> crate::testing::Response {
    response(
        "200 OK",
        None,
        r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
    )
}

struct ChangingProvider(AtomicUsize, usize);
impl CredentialsProvider for ChangingProvider {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Token::new(
                Secret::new(if call < self.1 {
                    "toy-first"
                } else {
                    "toy-second"
                }),
                None,
            ))
        })
    }
    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn decision_endpoint_scope_only_requires_project_endpoint_when_probed() {
    let config = Config::new(
        options()
            .with_static_token(Secret::new("toy-token"))
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some("https://override.invalid/".into()),
                ..Default::default()
            }),
    )
    .unwrap();
    assert!(
        config
            .session()
            .decision_endpoints_allowed("database", false)
    );
    assert!(
        !config
            .session()
            .decision_endpoints_allowed("database", true)
    );
    assert!(
        !config
            .session()
            .decision_endpoints_allowed("unknown", false)
    );
}

#[test]
fn decision_endpoint_scope_checks_explicit_default_signin_by_build_mode() {
    let default = Config::new(options().with_iam_user(iam())).unwrap();
    let signin = default
        .session()
        .default_endpoints()
        .signin
        .as_ref()
        .unwrap()
        .configured_url()
        .to_owned();
    let config = Config::new(options().with_iam_user(iam().with_signin_base_url(signin))).unwrap();
    assert_eq!(
        config
            .session()
            .decision_endpoints_allowed("database", false),
        !cfg!(debug_assertions)
    );
}

#[test]
fn custom_provider_can_use_registered_vks_write_fixture() {
    let server = crate::testing::Server::start(vec![]);
    let config = Config::new(crate::testing::with_write_loopback(
        crate::testing::Product::Vks,
        options().with_credentials_provider(Arc::new(Provider(AtomicUsize::new(0)))),
        &server,
    ))
    .unwrap();
    assert!(
        config
            .session
            .is_write_fixture(crate::testing::Product::Vks)
    );
    assert_eq!(server.requests(), 0);
}

#[test]
fn registered_builtin_signin_and_product_fixtures_are_allowed() {
    let server = crate::testing::Server::start(vec![]);
    let options = crate::testing::with_service_account_loopback(
        options().with_service_account(service()),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Vserver, options, &server);
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    assert!(config.session.locked_delete_endpoints_allowed());
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn write_fixture_refuses_unregistered_builtin_signin() {
    let server = crate::testing::Server::start(vec![]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_service_account(service()),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let failure = crate::volume::Client::new(&config)
        .delete_volume(
            &ctx,
            crate::volume::DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn volume_delete_401_after_ambiguous_send_is_not_settled() {
    let provider = Arc::new(ChangingProvider(AtomicUsize::new(0), 6));
    let server = crate::testing::Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"data":{"uuid":"volume-1","name":"toy-volume","size":1,"status":"AVAILABLE","volumeTypeId":"type-1","serverId":null,"serverIdList":[]}}"#,
        ),
        caller(),
        project(),
        response("502 Bad Gateway", None, ""),
        response("401 Unauthorized", None, ""),
    ]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_credentials_provider(provider)
            .with_clock(crate::testing::retry_clock()),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let failure = crate::volume::Client::new(&config)
        .delete_volume(
            &RequestContext::new().0,
            crate::volume::DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn volume_delete_only_401_is_unauthorized_after_refresh_refusal() {
    let provider = Arc::new(ChangingProvider(AtomicUsize::new(0), 6));
    let server = crate::testing::Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"data":{"uuid":"volume-1","name":"toy-volume","size":1,"status":"AVAILABLE","volumeTypeId":"type-1","serverId":null,"serverIdList":[]}}"#,
        ),
        caller(),
        project(),
        response("401 Unauthorized", None, ""),
    ]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_credentials_provider(provider),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let failure = crate::volume::Client::new(&config)
        .delete_volume(
            &RequestContext::new().0,
            crate::volume::DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn database_delete_locks_post_and_confirmation() {
    let absent = r#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"typeError":null,"action":null,"request":null}]}"#;
    let server = crate::testing::Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"code":200,"data":{"id":"db-1","name":"demo-db","status":"ACTIVE","datastoreType":"MySQL","zoneId":"zone-1","projectId":"project-1"}}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"code":200,"data":{"projectId":"project-1","data":[{"id":"other","name":"other","status":"ACTIVE"}],"pageObject":{"number":1,"size":1,"totalElements":2,"totalPages":2}}}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"code":200,"data":{"projectId":"project-1","data":[{"id":"db-1","name":"demo-db","status":"ACTIVE"}],"pageObject":{"number":2,"size":1,"totalElements":2,"totalPages":2}}}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"code":200,"data":[{"uuid":"zone-1","status":"ACTIVE"}]}"#,
        ),
        response("200 OK", None, r#"{"code":200,"data":[]}"#),
        caller(),
        response("204 No Content", None, ""),
        crate::testing::Response::Http {
            status: "404 Not Found".into(),
            headers: vec![
                ("Content-Length".into(), absent.len().to_string()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: absent.as_bytes().to_vec(),
        },
    ]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Database,
        options()
            .with_project_id("project-1".into())
            .with_static_token(Secret::new("toy-token")),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let output = crate::database::Client::new(&config)
        .delete_database_instance(
            &RequestContext::new().0,
            crate::database::DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap();
    assert!(output.deleted);
    assert_eq!(server.requests(), 9);
    assert!(
        server.heads()[7].starts_with(b"POST /vdb-relational/v1/database-instances/db-1/delete ")
    );
}

#[tokio::test]
async fn database_delete_rejects_unverified_caller_before_target_read() {
    let server = crate::testing::Server::start(vec![response(
        "200 OK",
        None,
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Database,
        options()
            .with_project_id("project-1".into())
            .with_static_token(Secret::new("toy-token")),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let failure = crate::database::Client::new(&config)
        .delete_database_instance(
            &RequestContext::new().0,
            crate::database::DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn vpc_and_route_table_deletes_keep_guard_order_under_lock() {
    for route_table in [false, true] {
        let mut replies = vec![
            caller(),
            project(),
            response(
                "200 OK",
                None,
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
            ),
            response(
                "200 OK",
                None,
                r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
            ),
        ];
        if route_table {
            replies.push(response(
                "200 OK",
                None,
                r#"{"data":{"uuid":"table-1","status":"ACTIVE","networkId":"vpc-1","routes":[]}}"#,
            ));
        }
        replies.push(response(
            "200 OK",
            None,
            r#"{"id":"vpc-1","status":"ACTIVE","serverCount":0,"volumeCount":0}"#,
        ));
        replies.push(response("200 OK", None, "[]"));
        replies.push(caller());
        replies.push(project());
        replies.push(response(
            if route_table {
                "202 Accepted"
            } else {
                "200 OK"
            },
            None,
            "",
        ));
        let server = crate::testing::Server::start(replies);
        let options = crate::testing::with_write_loopback(
            crate::testing::Product::Vserver,
            options()
                .with_project_id("project-1".into())
                .with_static_token(Secret::new("toy-token")),
            &server,
        );
        let options = crate::testing::with_write_loopback(
            crate::testing::Product::Dashboard,
            options,
            &server,
        );
        let config = Config::new(options).unwrap();
        let client = crate::network::Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let result = if route_table {
            let mut input = crate::network::DeleteRouteTableInput::new("table-1");
            input.no_wait = true;
            client
                .delete_route_table(&ctx, input)
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        } else {
            let mut input = crate::network::DeleteVpcInput::new("vpc-1");
            input.no_wait = true;
            client
                .delete_vpc(&ctx, input)
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        };
        assert!(result.is_ok());
        assert_eq!(server.requests(), if route_table { 10 } else { 9 });
    }
}

#[tokio::test]
async fn vpc_and_route_table_deletes_probe_caller_first() {
    for route_table in [false, true] {
        let server = crate::testing::Server::start(vec![response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
        )]);
        let options = crate::testing::with_write_loopback(
            crate::testing::Product::Vserver,
            options()
                .with_project_id("project-1".into())
                .with_static_token(Secret::new("toy-token")),
            &server,
        );
        let options = crate::testing::with_write_loopback(
            crate::testing::Product::Dashboard,
            options,
            &server,
        );
        let config = Config::new(options).unwrap();
        let client = crate::network::Client::new(&config);
        let (ctx, _) = RequestContext::new();
        let dispatch = if route_table {
            client
                .delete_route_table(&ctx, crate::network::DeleteRouteTableInput::new("table-1"))
                .await
                .unwrap_err()
                .write_dispatch()
        } else {
            client
                .delete_vpc(&ctx, crate::network::DeleteVpcInput::new("vpc-1"))
                .await
                .unwrap_err()
                .write_dispatch()
        };
        assert_eq!(dispatch, crate::WriteDispatch::NotSent);
        assert_eq!(server.requests(), 1);
        assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    }
}

#[tokio::test]
async fn server_delete_locks_target_after_guarded_inventory() {
    let server = crate::testing::Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        ),
        response(
            "200 OK",
            None,
            r#"{"data":{"uuid":"server-1","status":"ACTIVE"}}"#,
        ),
        response("200 OK", None, "[]"),
        caller(),
        project(),
        response("202 Accepted", None, ""),
    ]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_static_token(Secret::new("toy-token")),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let result = crate::compute::Client::new(&config)
        .delete_server(
            &RequestContext::new().0,
            crate::compute::DeleteServerInput {
                server_id: "server-1".into(),
                delete_volumes: false,
                no_wait: true,
            },
        )
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 7);
    assert!(server.heads()[6].starts_with(b"DELETE /v2/project-1/servers/server-1 "));
}

#[tokio::test]
async fn server_delete_rejects_unverified_caller_before_target_read() {
    let server = crate::testing::Server::start(vec![response(
        "200 OK",
        None,
        r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#,
    )]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_static_token(Secret::new("toy-token")),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let failure = crate::compute::Client::new(&config)
        .delete_server(
            &RequestContext::new().0,
            crate::compute::DeleteServerInput {
                server_id: "server-1".into(),
                delete_volumes: false,
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
}

#[tokio::test]
async fn volume_delete_requires_configured_project_membership() {
    let provider = Arc::new(Provider(AtomicUsize::new(0)));
    let server = crate::testing::Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        ),
        response("200 OK", None, r#"{"projects":[]}"#),
    ]);
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_credentials_provider(provider),
        &server,
    );
    let options =
        crate::testing::with_write_loopback(crate::testing::Product::Dashboard, options, &server);
    let config = Config::new(options).unwrap();
    let failure = crate::volume::Client::new(&config)
        .delete_volume(
            &RequestContext::new().0,
            crate::volume::DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);
    assert!(server.heads()[0].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(server.heads()[1].starts_with(b"GET /v1/projects "));
}

#[tokio::test]
async fn unrelated_override_refuses_server_and_network_deletes_before_token() {
    let provider = Arc::new(Provider(AtomicUsize::new(0)));
    let server = crate::testing::Server::start(vec![]);
    let config = Config::new(crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_credentials_provider(provider.clone())
            .with_endpoint_overrides(EndpointOverrides {
                portal: Some("https://override.invalid/".into()),
                ..Default::default()
            }),
        &server,
    ))
    .unwrap();
    let context = RequestContext::new().0;
    let server_failure = crate::compute::Client::new(&config)
        .delete_server(
            &context,
            crate::compute::DeleteServerInput {
                server_id: "server-1".into(),
                delete_volumes: false,
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server_failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(
        server_failure.write_dispatch(),
        crate::WriteDispatch::NotSent
    );
    let network = crate::network::Client::new(&config);
    let vpc_failure = network
        .delete_vpc(&context, crate::network::DeleteVpcInput::new("vpc-1"))
        .await
        .unwrap_err();
    assert_eq!(vpc_failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(vpc_failure.write_dispatch(), crate::WriteDispatch::NotSent);
    let table_failure = network
        .delete_route_table(
            &context,
            crate::network::DeleteRouteTableInput::new("table-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(table_failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(
        table_failure.write_dispatch(),
        crate::WriteDispatch::NotSent
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn unrelated_override_refuses_volume_delete_before_token() {
    let provider = Arc::new(Provider(AtomicUsize::new(0)));
    let server = crate::testing::Server::start(vec![]);
    let config = Config::new(crate::testing::with_write_loopback(
        crate::testing::Product::Vserver,
        options()
            .with_project_id("project-1".into())
            .with_credentials_provider(provider.clone())
            .with_endpoint_overrides(EndpointOverrides {
                portal: Some("https://override.invalid/".into()),
                ..Default::default()
            }),
        &server,
    ))
    .unwrap();
    let failure = crate::volume::Client::new(&config)
        .delete_volume(
            &RequestContext::new().0,
            crate::volume::DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn custom_provider_real_vks_override_refuses_before_token() {
    let provider = Arc::new(Provider(AtomicUsize::new(0)));
    let config = Config::new(
        options()
            .with_credentials_provider(provider.clone())
            .with_endpoint_overrides(EndpointOverrides {
                vks: Some("https://override.invalid/".into()),
                ..Default::default()
            }),
    )
    .unwrap();
    let failure = crate::vks::Client::new(&config)
        .delete_cluster(
            &RequestContext::new().0,
            crate::vks::DeleteClusterInput::new("cluster-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidConfig);
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}
