use super::*;

#[tokio::test]
async fn authenticate_screens_the_assembled_context_display() {
    let config = Config::new(options().with_iam_user(IamUserAuth::new(
        "toy-root@example.test".into(),
        "toy-user".into(),
        Secret::new("greennode: Cancelled"),
    )))
    .unwrap();
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let error = config.authenticate(&ctx).await.unwrap_err();
    assert!(error.has_identity(ErrorClass::Cancelled));
    assert!(error.to_string() == "request failed");
}

#[tokio::test]
async fn authenticate_withholds_reflected_service_login_reason_and_status() {
    use crate::wire::test_server::Server;
    for (credential, expected_status, expected_reason) in [
        ("401", None, "token endpoint rejected request"),
        ("rejected", Some(401), ""),
    ] {
        let login = Server::start(vec![response("401 Unauthorized", None, "{}")]);
        let mut config = Config::new(options().with_service_account(ServiceAccountAuth::new(
            "client-canary".into(),
            Secret::new(credential),
        )))
        .unwrap();
        let session = Arc::get_mut(&mut config.session).unwrap();
        let Auth::ServiceAccount(source) = &mut session.auth else {
            panic!("wrong auth kind");
        };
        source.set_test_endpoint(login.origin.clone(), login.root_der.clone());
        let result = config
            .authenticate(&RequestContext::new().0)
            .await
            .unwrap_err();
        let login_error = result.service_account_login_error().unwrap();
        assert!(login_error.reason() == expected_reason);
        assert_eq!(login_error.status(), expected_status);
        assert_eq!(login.requests(), 1);
    }
}

#[tokio::test]
async fn authenticate_withholds_status_or_reason_reflected_by_sent_cookie_or_csrf() {
    use crate::wire::test_server::{Response, Server};
    for (cookie, csrf, status, reason) in [
        ("200", "toy-csrf", None, "signin rejection"),
        ("toy-session", "rejection", Some(200), ""),
    ] {
        let page = format!(r#"<input name="_csrf" value="{csrf}">"#);
        let signin = Server::start(vec![
            Response::Http {
                status: "200 OK".into(),
                headers: vec![
                    ("Content-Length".into(), page.len().to_string()),
                    (
                        "Set-Cookie".into(),
                        format!("session={cookie}; Path=/; Secure"),
                    ),
                ],
                body: page.into_bytes(),
            },
            response("200 OK", None, "rejected"),
        ]);
        let mut config = Config::new(options().with_iam_user(iam()).with_endpoint_overrides(
            EndpointOverrides {
                signin: Some(signin.origin.clone()),
                dashboard: Some("https://dashboard.test/return".into()),
                ..Default::default()
            },
        ))
        .unwrap();
        let session = Arc::get_mut(&mut config.session).unwrap();
        let Auth::IamUser(source) = &mut session.auth else {
            panic!("wrong auth kind");
        };
        source.set_test_roots(vec![signin.root_der.clone()]);
        let error = config
            .authenticate(&RequestContext::new().0)
            .await
            .unwrap_err();
        let login = error.login_error().unwrap();
        assert_eq!(signin.requests(), 2);
        assert_eq!(login.status(), status);
        assert!(login.reason() == reason);
    }
}

#[tokio::test]
async fn token_exchange_failure_retains_cookie_evidence_from_signin() {
    use crate::wire::test_server::{Response, Server};
    let page = r#"<input name="_csrf" value="toy-csrf">"#;
    let signin = Server::start(vec![
        Response::Http {
            status: "200 OK".into(),
            headers: vec![
                ("Content-Length".into(), page.len().to_string()),
                (
                    "Set-Cookie".into(),
                    "session=exchange; Path=/; Secure".into(),
                ),
            ],
            body: page.as_bytes().to_vec(),
        },
        response(
            "302 Found",
            Some("https://dashboard.test/return/?code=toy-code"),
            "",
        ),
    ]);
    let token = Server::start(vec![response("401 Unauthorized", None, "{}")]);
    let mut config = Config::new(options().with_iam_user(iam()).with_endpoint_overrides(
        EndpointOverrides {
            signin: Some(signin.origin.clone()),
            dashboard: Some("https://dashboard.test/return".into()),
            token: Some(format!("{}/token", token.origin)),
            ..Default::default()
        },
    ))
    .unwrap();
    let session = Arc::get_mut(&mut config.session).unwrap();
    let Auth::IamUser(source) = &mut session.auth else {
        panic!("wrong auth kind");
    };
    source.set_test_roots(vec![signin.root_der.clone(), token.root_der.clone()]);
    let error = config
        .authenticate(&RequestContext::new().0)
        .await
        .unwrap_err();
    let login = error.login_error().unwrap();
    assert!(login.reason().is_empty());
    assert_eq!(login.status(), Some(401));
    assert_eq!(signin.requests(), 2);
    assert_eq!(token.requests(), 1);
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Go encoding/json and RFC 9110 fixtures here use ASCII"
)]
async fn service_account_records_basic_and_client_id_before_a_dropped_exchange() {
    use crate::wire::test_server::{Response, Server};
    let (sent, received) = tokio::sync::oneshot::channel();
    let login = Server::start(vec![Response::StallBeforeHead(sent)]);
    let mut config = Config::new(options().with_service_account(service())).unwrap();
    let session = Arc::get_mut(&mut config.session).unwrap();
    let Auth::ServiceAccount(source) = &mut session.auth else {
        panic!("wrong auth kind");
    };
    source.set_test_endpoint(login.origin.clone(), login.root_der.clone());
    let ctx = RequestContext::new().0;
    RequestContext::with_response_screening(async {
        tokio::select! {
            signal = received => signal.unwrap(),
            _ = config.authenticate(&ctx) => panic!("exchange should still be pending"),
        }
        let payload = data_encoding::BASE64.encode(b"client-canary:secret-canary");
        let basic = format!("Basic {payload}");
        let heads = login.heads();
        let head = String::from_utf8_lossy(&heads[0]);
        assert!(
            head.lines().any(
                |line| line
                    .split_once(": ")
                    .is_some_and(|(name, value)| name.eq_ignore_ascii_case("authorization")
                        && value == basic)
            )
        );
        for credential in ["client-canary", "secret-canary", &payload, &basic] {
            assert!(crate::wire::product::exit::recorded_exactly(credential));
        }
    })
    .await;
    assert_eq!(login.requests(), 1);
}

#[tokio::test]
async fn password_post_records_cookie_and_csrf_before_a_dropped_signin() {
    use crate::wire::test_server::{Response, Server};
    let (sent, received) = tokio::sync::oneshot::channel();
    let page = r#"<input name="_csrf" value="synthetic-csrf">"#;
    let signin = Server::start(vec![
        Response::Http {
            status: "200 OK".into(),
            headers: vec![
                ("Content-Length".into(), page.len().to_string()),
                (
                    "Set-Cookie".into(),
                    "session=synthetic-cookie; Path=/; Secure".into(),
                ),
            ],
            body: page.as_bytes().to_vec(),
        },
        Response::StallBeforeHead(sent),
    ]);
    let mut config = Config::new(options().with_iam_user(iam()).with_endpoint_overrides(
        EndpointOverrides {
            signin: Some(signin.origin.clone()),
            dashboard: Some("https://dashboard.test/return".into()),
            ..Default::default()
        },
    ))
    .unwrap();
    let session = Arc::get_mut(&mut config.session).unwrap();
    let Auth::IamUser(source) = &mut session.auth else {
        panic!("wrong auth kind");
    };
    source.set_test_roots(vec![signin.root_der.clone()]);
    let ctx = RequestContext::new().0;
    RequestContext::with_response_screening(async {
        tokio::select! {
            signal = received => signal.unwrap(),
            _ = config.authenticate(&ctx) => panic!("sign-in should still be pending"),
        }
        for credential in [b"synthetic-cookie".as_slice(), b"synthetic-csrf"] {
            assert!(RequestContext::response_bytes_reflect(credential));
        }
    })
    .await;
    assert_eq!(signin.requests(), 2);
}

#[tokio::test]
async fn authenticate_waiter_refuses_a_manifest_its_scope_cannot_admit() {
    use crate::wire::{
        product::{evidence::SentCredentials, exit},
        test_server::{Response, Server},
    };
    use std::{future::Future, task::Poll};
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (proceed, release) = tokio::sync::oneshot::channel();
    let body = r#"{"access_token":"synthetic-token","expires_in":120}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let peer = Server::start(vec![Response::Gated {
        ready: started,
        proceed: release,
        response: response.into_bytes(),
    }]);
    let mut config = Config::new(
        options()
            .with_clock(Arc::new(crate::TestClock::new(
                time::OffsetDateTime::UNIX_EPOCH,
            )))
            .with_service_account(service()),
    )
    .unwrap();
    let Auth::ServiceAccount(source) = &mut Arc::get_mut(&mut config.session).unwrap().auth else {
        panic!("wrong auth kind")
    };
    source.set_test_endpoint(peer.origin.clone(), peer.root_der.clone());
    let (ctx, _) = RequestContext::new();
    let (first, second) = tokio::join!(config.authenticate(&ctx), async {
        waiting.await.unwrap();
        exit::scope(async {
            let full = (0..256)
                .map(|i| Secret::new(format!("synthetic-value-{i}")))
                .collect();
            let index = exit::current_index().unwrap();
            assert!(
                index
                    .admit(&SentCredentials::for_test(full), false)
                    .is_some()
            );
            let mut waiter = std::pin::pin!(config.authenticate(&ctx));
            std::future::poll_fn(|cx| {
                assert!(waiter.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            proceed.send(()).unwrap();
            waiter.await
        })
        .await
    });
    assert!(first.is_ok());
    assert!(second.is_err_and(|error| error.class() == ErrorClass::InvalidInput));
    assert_eq!(peer.requests(), 1);
}

#[tokio::test]
async fn ssh_cleanup_reimports_builtin_auth_evidence_after_create_exits() {
    use crate::{
        compute::{Client, CreateSshKeyInput},
        wire::{product::exit, test_server::Server},
    };
    let login = Server::start(vec![response(
        "200 OK",
        None,
        r#"{"access_token":"synthetic-login-token","expires_in":120}"#,
    )]);
    let product = Server::start(vec![
        response(
            "201 Created",
            None,
            r#"{"data":{"id":"key-1","privateKey":"synthetic-issued-key"}}"#,
        ),
        response("204 No Content", None, ""),
    ]);
    let mut config = Config::new(
        options()
            .with_clock(Arc::new(crate::TestClock::new(
                time::OffsetDateTime::UNIX_EPOCH,
            )))
            .with_service_account(service())
            .with_project_id("project-1".into())
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some(product.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    let session = Arc::get_mut(&mut config.session).unwrap();
    let Auth::ServiceAccount(source) = &mut session.auth else {
        panic!("wrong auth kind")
    };
    source.set_test_endpoint(login.origin.clone(), login.root_der.clone());
    session.set_test_product_root(product.root_der.clone());
    let mut issued = Client::new(&config)
        .create_ssh_key(
            &RequestContext::new().0,
            CreateSshKeyInput {
                name: "synthetic-key-name".into(),
            },
        )
        .await
        .unwrap();
    assert!(exit::current_index().is_none());
    assert_eq!(product.requests(), 1);
    assert!(issued.discard_after_delivery_failure().await);
    let heads = product.heads();
    assert_eq!(heads.len(), 2);
    assert!(heads[1].starts_with(b"DELETE /v2/project-1/sshKeys/key-1 "));
    assert_eq!(login.requests(), 1);
}

#[tokio::test]
async fn received_credential_refusal_in_cleanup_revokes_the_outer_approval() {
    use crate::{
        compute::{Client, CreateSshKeyInput},
        wire::{
            product::{evidence::SentCredentials, exit},
            test_server::Server,
        },
    };
    use std::time::Duration;
    let second =
        serde_json::json!({"access_token": "a".repeat(4096), "expires_in": 120}).to_string();
    let login = Server::start(vec![
        response(
            "200 OK",
            None,
            r#"{"access_token":"synthetic-login-token","expires_in":120}"#,
        ),
        response("200 OK", None, &second),
    ]);
    let product = Server::start(vec![
        response(
            "201 Created",
            None,
            r#"{"data":{"id":"key-1","privateKey":"synthetic-issued-key"}}"#,
        ),
        response("204 No Content", None, ""),
    ]);
    let clock = Arc::new(crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
    let mut config = Config::new(
        options()
            .with_clock(clock.clone())
            .with_service_account(service())
            .with_project_id("project-1".into())
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some(product.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    let session = Arc::get_mut(&mut config.session).unwrap();
    let Auth::ServiceAccount(source) = &mut session.auth else {
        panic!("wrong auth kind")
    };
    source.set_test_endpoint(login.origin.clone(), login.root_der.clone());
    session.set_test_product_root(product.root_der.clone());
    RequestContext::with_response_screening(async {
        let mut issued = Client::new(&config)
            .create_ssh_key(
                &RequestContext::new().0,
                CreateSshKeyInput {
                    name: "synthetic-key-name".into(),
                },
            )
            .await
            .unwrap();
        let index = exit::current_index().unwrap();
        let near_limit = SentCredentials::for_test(vec![Secret::new("Z".repeat(259_000))]);
        assert!(index.admit(&near_limit, false).is_some());
        let diagnostic = b"previously approved diagnostic";
        assert!(!RequestContext::response_bytes_reflect(diagnostic));
        clock.advance(Duration::from_secs(100));
        let deleted = issued.discard_after_delivery_failure().await;
        assert_eq!(login.requests(), 2);
        assert!(RequestContext::response_bytes_reflect(diagnostic));
        assert!(!crate::ResponseOutputBudget::new().close_admission());
        assert!(!deleted);
        assert_eq!(product.requests(), 1);
    })
    .await;
}
