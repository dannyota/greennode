use super::*;

#[tokio::test]
async fn registry_fallback_rechecks_server_error_before_inventory() {
    for delete in [false, true] {
        let server = Server::start(vec![
            response(
                "500 Internal Server Error",
                r#"{"message":"synthetic-bearer-1"}"#,
            ),
            response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        ]);
        let client = client_with(
            &server,
            ConfigOptions::default()
                .with_credentials_provider(Arc::new(SequenceProvider::default())),
        );
        let ctx = RequestContext::new().0;
        let (error, dispatch) = if delete {
            let (error, _, dispatch) = client
                .delete_user(&ctx, DeleteUserInput::new("user-1"))
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        } else {
            let (error, _, dispatch) = client
                .get_repository(&ctx, GetRepositoryInput::new("repo-1"))
                .await
                .unwrap_err()
                .into_parts();
            (error, dispatch)
        };
        assert_eq!(server.requests(), 1, "delete user: {delete}");
        assert!(!error.has_identity(ErrorClass::NotFound));
        assert_eq!(error.api_error().and_then(|api| api.status()), Some(500));
        assert!(!format!("{error:?}").contains("synthetic-bearer-1"));
        assert_eq!(
            dispatch,
            if delete {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            },
        );
    }
}

#[tokio::test]
async fn registry_declared_server_error_with_provider_invalid_response_code_reaches_inventory() {
    for delete in [false, true] {
        let server = Server::start(vec![
            response("500 Internal Server Error", r#"{"code":"InvalidResponse"}"#),
            response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        ]);
        let client = client(&server);
        let ctx = RequestContext::new().0;
        let error = if delete {
            client
                .delete_user(&ctx, DeleteUserInput::new("user-1"))
                .await
                .unwrap_err()
                .into_parts()
                .0
        } else {
            client
                .get_repository(&ctx, GetRepositoryInput::new("repo-1"))
                .await
                .unwrap_err()
                .into_parts()
                .0
        };
        assert_eq!(server.requests(), 2, "delete user: {delete}");
        assert!(
            error.has_identity(ErrorClass::NotFound),
            "delete user: {delete}"
        );
    }
}

#[tokio::test]
async fn registry_receipt_refusal_never_becomes_status_only_failure() {
    let server = Server::start(vec![response("500 Internal Server Error", "{}")]);
    let client = client(&server);
    crate::wire::product::exit::scope(async {
        let evidence = Evidence::new();
        let _held: Vec<_> = (0..512)
            .map(|_| evidence.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
        let failure = client
            .get_repository(&RequestContext::new().0, GetRepositoryInput::new("repo-1"))
            .await
            .unwrap_err();
        assert!(failure.error().receipt_refused());
        assert_eq!(server.requests(), 1);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
        assert_eq!(failure.error().class(), ErrorClass::Api);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
    })
    .await;
}

#[tokio::test]
async fn delete_user_receipt_refusal_stops_before_inventory() {
    let server = Server::start(vec![response("500 Internal Server Error", "{}")]);
    let client = client(&server);
    crate::wire::product::exit::scope(async {
        let evidence = Evidence::new();
        let _held: Vec<_> = (0..512)
            .map(|_| evidence.retain_test_receipt("test.occupy", b"{}").unwrap())
            .collect();
        let failure = client
            .delete_user(&RequestContext::new().0, DeleteUserInput::new("user-1"))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().receipt_refused());
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
    })
    .await;
}

#[tokio::test]
async fn create_user_rechecks_earlier_name_page_before_continuing() {
    let server = Server::start(vec![
        response("200 OK", r#"[{"uuid":"policy-1","action":"pull"}]"#),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"user-1","name":"other-user","description":"synthetic-bearer-2"}],"page":1,"totalPage":2,"totalItem":2}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"user-2","name":"another-user"}],"page":2,"totalPage":2,"totalItem":2}"#,
        ),
    ]);
    let client = client_with(
        &server,
        ConfigOptions::default().with_credentials_provider(Arc::new(SequenceProvider::default())),
    );
    let failure = client
        .create_user(
            &RequestContext::new().0,
            CreateUserInput::new(
                "app-ci",
                vec![UserPermission::new("repo-1", vec!["pull".into()])],
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);
}

const PERMISSIONS: &str = r#"[{"uuid":"policy-1","action":"pull"}]"#;
const EMPTY_USERS: &str = r#"{"data":[],"totalPage":0,"totalItem":0}"#;
const ISSUED: &str = "synthetic-issued-secret";

fn with_rotating_bearer(server: &Server) -> Client {
    client_with(
        server,
        ConfigOptions::default()
            .with_clock(crate::testing::retry_clock())
            .with_credentials_provider(Arc::new(SequenceProvider::default())),
    )
}

fn new_user() -> CreateUserInput {
    CreateUserInput::new(
        "app-ci",
        vec![UserPermission::new("repo-1", vec!["pull".into()])],
    )
}

#[tokio::test]
async fn create_user_rechecks_permissions_before_first_name_lookup() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"[{"uuid":"policy-1","action":"pull","metadata":"synthetic-bearer-1"}]"#,
        ),
        response("200 OK", EMPTY_USERS),
        response("200 OK", "{}"),
    ]);
    let failure = with_rotating_bearer(&server)
        .create_user(&RequestContext::new().0, new_user())
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(!format!("{failure:?}").contains("synthetic-bearer-1"));
}

#[tokio::test]
async fn create_user_rechecks_acknowledgement_before_candidate_lookup() {
    let server = Server::start(vec![
        response("200 OK", PERMISSIONS),
        response("200 OK", EMPTY_USERS),
        response(
            "200 OK",
            &format!(r#"{{"secretKey":"{ISSUED}","metadata":"synthetic-bearer-3"}}"#),
        ),
        response("200 OK", EMPTY_USERS),
    ]);
    let failure = with_rotating_bearer(&server)
        .create_user(&RequestContext::new().0, new_user())
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().detail::<ErrorDetail>(),
        Some(&ErrorDetail::UserNotFound)
    );
    assert!(issued_user_secret(&failure).is_some_and(|key| key.expose_secret() == ISSUED));
    assert!(!format!("{failure:?}").contains("synthetic-bearer-3"));
}

#[tokio::test]
async fn create_user_post_rechecks_permissions_and_name_page_independently() {
    for reflect_permission in [false, true] {
        let (permissions, names) = if reflect_permission {
            (
                r#"[{"uuid":"policy-1","action":"pull","metadata":"synthetic-bearer-2"}]"#,
                EMPTY_USERS,
            )
        } else {
            (
                PERMISSIONS,
                r#"{"data":[{"uuid":"user-1","name":"someone-else","description":"synthetic-bearer-2"}],"totalPage":1,"totalItem":1}"#,
            )
        };
        let server = Server::start(vec![
            response("200 OK", permissions),
            response("200 OK", names),
            response("200 OK", "{}"),
        ]);
        let provider = Arc::new(SequenceProvider::default());
        let client = client_with(
            &server,
            ConfigOptions::default().with_credentials_provider(provider.clone()),
        );
        let failure = client
            .create_user(&RequestContext::new().0, new_user())
            .await
            .unwrap_err();
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        assert_eq!(
            server.requests(),
            2,
            "permission source: {reflect_permission}"
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(!format!("{failure:?}").contains("synthetic-bearer-2"));
    }
}

#[tokio::test]
async fn repository_detail_stops_at_first_redirect() {
    let server = Server::start(vec![
        Response::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /v1/repository/other-1\r\nContent-Length: 0\r\n\r\n".to_vec()),
        response("500 Internal Server Error", "{}"),
    ]);
    let failure = client(&server)
        .get_repository(&RequestContext::new().0, GetRepositoryInput::new("repo-1"))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(operation::TerminalGuardRedirect::is_in(failure.error()));
}

#[tokio::test]
async fn repository_settlement_stops_on_terminal_poll_refusal() {
    let server = Server::start(vec![
        response("202 Accepted", r#"{"uuid":"repo-1","name":"images"}"#),
        Response::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /v1/repository/other-1\r\nContent-Length: 0\r\n\r\n".to_vec()),
    ]);
    let failure = client(&server)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("images", 4),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn repository_settlement_keeps_original_error_when_trigger_later_reflects() {
    let server = Server::start(vec![
        response("202 Accepted", r#"{"uuid":"repo-1","name":"images"}"#),
        response(
            "500 Internal Server Error",
            r#"{"code":"FixtureServerError","message":"synthetic-bearer-3"}"#,
        ),
        response("200 OK", r#"{"data":[],"totalPage":0,"totalItem":0}"#),
        response("200 OK", r#"{"uuid":"repo-1","name":"images"}"#),
    ]);
    let failure = with_rotating_bearer(&server)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("images", 4),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().chain().any(|layer| {
        layer
            .api_error()
            .is_some_and(|api| api.observed_status() == Some(500))
    }));
    assert!(!format!("{failure:?}").contains("synthetic-bearer-3"));
}

#[tokio::test]
async fn repository_settlement_keeps_original_error_when_fallback_inventory_later_reflects() {
    let server = Server::start(vec![
        response("202 Accepted", r#"{"uuid":"repo-1","name":"images"}"#),
        response(
            "500 Internal Server Error",
            r#"{"code":"FixtureServerError","message":"temporary failure"}"#,
        ),
        response(
            "200 OK",
            r#"{"data":[{"uuid":"other-repo","name":"other","backendName":"synthetic-bearer-3"}],"totalPage":1,"totalItem":1}"#,
        ),
        response("200 OK", r#"{"uuid":"repo-1","name":"images"}"#),
    ]);
    let failure = with_rotating_bearer(&server)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("images", 4),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().chain().any(|layer| {
        layer
            .api_error()
            .is_some_and(|api| api.observed_status() == Some(500))
    }));
    assert!(!format!("{failure:?}").contains("synthetic-bearer-3"));
}

#[tokio::test]
async fn registry_source_decoder_shares_the_response_budget() {
    #[derive(Debug, Default, Deserialize, Serialize)]
    struct BudgetProbe {}

    impl PublicOutput for BudgetProbe {
        fn public_reflects(&self, _: &FieldScan<'_>, _: bool) -> bool {
            false
        }
    }

    impl Output for BudgetProbe {
        const SCHEMA: Shape<'static> = Shape::Any;

        fn decode_response(
            op: &Operation,
            response: &super::super::Response,
        ) -> Result<Self, Box<Error>> {
            let result = operation::decode_response(op, response)?;
            use crate::wire::product::response::ScanBudget;
            for _ in 0..2 {
                if !ScanBudget::for_decision(0).charge(48 << 10) {
                    return Err(Box::new(Error::new(ErrorClass::Api)));
                }
            }
            Ok(result)
        }
    }

    let server = Server::start(vec![response("200 OK", "{}")]);
    crate::wire::product::exit::scope(async {
        let result = client(&server)
            .read_source::<BudgetProbe, ()>(
                &RequestContext::new().0,
                &read_operation("test.registrySourceBudget", "v1/user"),
                (&[], &[]),
                &mut Evidence::new(),
                source_options(&SourceSet::default()),
            )
            .await;
        assert!(result.is_err());
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn empty_declaration_registry_write_is_not_blocked_by_unrelated_dirty_receipt() {
    let server = Server::start(vec![
        response(
            "200 OK",
            r#"{"uuid":"other-1","backendName":"synthetic-bearer-1"}"#,
        ),
        response("202 Accepted", r#"{"uuid":"repo-1","name":"images"}"#),
    ]);
    let client = with_rotating_bearer(&server);
    let ctx = RequestContext::new().0;
    let mut evidence = Evidence::for_write();
    let unrelated = operation::GuardOperation::new(read_operation(
        "test.unrelatedRegistryRead",
        "v1/repository/{}",
    ));
    let _: Repository = client
        .request_with_options::<Repository, ()>(
            &ctx,
            &unrelated,
            &["other-1"],
            &[],
            (
                bytes::Bytes::new(),
                Options::with_sources(&SourceSet::default()),
            ),
            &mut evidence,
        )
        .await
        .unwrap();
    let create = Operation {
        allow_empty: true,
        reflection: operation::Reflection::Redact,
        ..write_operation(
            "containerregistry.CreateRepository",
            Method::POST,
            "v1/repository",
            &[StatusCode::ACCEPTED],
        )
    };
    let body =
        bytes::Bytes::from_static(br#"{"isPublic":false,"quotaLimit":4,"repoName":"images"}"#);
    let _: Repository = client
        .request::<Repository, ()>(&ctx, &create, &[], &[], body, &mut evidence)
        .await
        .unwrap();
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn delete_repository_rechecks_preflight_before_delete_and_continuation_before_next_poll() {
    let preflight = Server::start(vec![
        response(
            "200 OK",
            r#"{"uuid":"repo-1","name":"images","backendName":"synthetic-bearer-1","imageCount":0}"#,
        ),
        response("202 Accepted", ""),
        response("404 Not Found", "{}"),
    ]);
    let failure = with_rotating_bearer(&preflight)
        .delete_repository(
            &RequestContext::new().0,
            DeleteRepositoryInput::new("repo-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(preflight.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(!format!("{failure:?}").contains("synthetic-bearer-1"));

    let independent = Server::start(vec![
        response(
            "200 OK",
            r#"{"uuid":"repo-1","name":"images","backendName":"synthetic-bearer-2","imageCount":0}"#,
        ),
        response("202 Accepted", ""),
        response("404 Not Found", "{}"),
    ]);
    with_rotating_bearer(&independent)
        .delete_repository(
            &RequestContext::new().0,
            DeleteRepositoryInput::new("repo-1"),
        )
        .await
        .unwrap();
    assert_eq!(independent.requests(), 3);

    let continuation = Server::start(vec![
        response(
            "200 OK",
            r#"{"uuid":"repo-1","name":"images","imageCount":0}"#,
        ),
        response("202 Accepted", ""),
        response(
            "200 OK",
            r#"{"uuid":"repo-1","name":"images","backendName":"synthetic-bearer-3","imageCount":0}"#,
        ),
        response("404 Not Found", "{}"),
    ]);
    let failure = with_rotating_bearer(&continuation)
        .delete_repository(
            &RequestContext::new().0,
            DeleteRepositoryInput::new("repo-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(continuation.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(!format!("{failure:?}").contains("synthetic-bearer-3"));
}

#[tokio::test]
async fn create_repository_settlement_rechecks_acknowledgement_and_absence_independently() {
    let first_poll = Server::start(vec![
        response(
            "202 Accepted",
            r#"{"uuid":"repo-1","name":"images","backendName":"synthetic-bearer-1"}"#,
        ),
        response("200 OK", r#"{"uuid":"repo-1","name":"images"}"#),
    ]);
    let failure = with_rotating_bearer(&first_poll)
        .create_repository(
            &RequestContext::new().0,
            CreateRepositoryInput::new("images", 4),
        )
        .await
        .unwrap_err();
    assert_eq!(first_poll.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert!(!format!("{failure:?}").contains("synthetic-bearer-1"));

    for dirty_ack in [true, false] {
        let accepted = if dirty_ack {
            r#"{"uuid":"repo-1","name":"images","backendName":"synthetic-bearer-2"}"#
        } else {
            r#"{"uuid":"repo-1","name":"images"}"#
        };
        let not_found = if dirty_ack {
            "{}"
        } else {
            r#"{"message":"synthetic-bearer-2"}"#
        };
        let server = Server::start(vec![
            response("202 Accepted", accepted),
            response("404 Not Found", not_found),
            response("200 OK", r#"{"uuid":"repo-1","name":"images"}"#),
        ]);
        let failure = with_rotating_bearer(&server)
            .create_repository(
                &RequestContext::new().0,
                CreateRepositoryInput::new("images", 4),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "dirty_ack={dirty_ack}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        if dirty_ack {
            assert!(failure.partial().is_none());
        }
        assert!(!format!("{failure:?}").contains("synthetic-bearer-2"));
    }
}
