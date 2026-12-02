use super::*;

#[test]
fn identifier_query_uses_strict_credential_matching() {
    let credentials = SentCredentials::for_test(vec![Secret::new("abc")]);
    let inputs = RouteInputs {
        query: &[("alarm", "prefixYWJjsuffix")],
        identifier_query_keys: &["alarm"],
        subordinate_write: false,
        dispatch_observer: None,
        ..Default::default()
    };
    assert!(inputs.reflects(&credentials));
    let ordinary = RouteInputs {
        query: &[("text", "prefixYWJjsuffix")],
        ..Default::default()
    };
    assert!(!ordinary.reflects(&credentials));
}

#[tokio::test]
async fn prior_bearer_remains_available_for_response_reflection() {
    let server = Server::start(vec![
        response("401 Unauthorized", &[]),
        Response::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\ntoy-first".to_vec()),
    ]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let reply = run!(
        &clients,
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await
    .unwrap();
    assert_eq!(reply.status, 200);
    assert!(reply.credentials.reflects(&reply.body));
    let values = reply.credentials.values();
    assert_eq!(values.len(), 4);
    for expected in [
        "toy-first",
        "Bearer toy-first",
        "toy-next",
        "Bearer toy-next",
    ] {
        assert!(values.iter().any(|value| value.expose_secret() == expected));
    }
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "RFC 9110 section 5.1 defines ASCII HTTP header names"
)]
async fn typed_key_header_is_attached_and_recorded() {
    let server = Server::start(vec![
        response("429 Too Many Requests", &[]),
        Response::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\ntoy-key".to_vec()),
    ]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let mut req = request(&server.origin);
    req.credentials.push(CredentialHeader {
        name: http::header::AUTHORIZATION,
        value: Secret::new("toy-key"),
        bearer: true,
    });
    let reply = run!(
        &clients,
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Key,
        &req,
        &sleeper,
        &mut || 0
    )
    .await
    .unwrap();
    assert!(reply.credentials.reflects(&reply.body));
    let values = reply.credentials.values();
    assert_eq!(values.len(), 2);
    for expected in ["toy-key", "Bearer toy-key"] {
        assert!(values.iter().any(|value| value.expose_secret() == expected));
    }
    let heads = server.heads();
    assert_eq!(heads.len(), 2);
    assert!(heads.iter().all(|head| {
        head.windows(b"authorization: Bearer toy-key".len())
            .any(|v| v.eq_ignore_ascii_case(b"authorization: Bearer toy-key"))
    }));
}

#[tokio::test]
async fn write_route_and_body_cannot_reflect_the_full_credential_header() {
    let encoded_header = format!(
        "pre{}post",
        data_encoding::BASE64URL_NOPAD.encode(b"Bearer jkl")
    );
    for in_route in [true, false] {
        let server = Server::start(vec![response("200 OK", &[])]);
        let clients = client(&server);
        let (ctx, clock, deadline) = ctx();
        let sleeper = Immediate::default();
        let mut req = request(&server.origin);
        req.credentials.push(CredentialHeader {
            name: http::header::AUTHORIZATION,
            value: Secret::new("jkl"),
            bearer: true,
        });
        let route = [encoded_header.as_str()];
        let mut inputs = RouteInputs::default();
        if in_route {
            req.url = req.url.join(&encoded_header).unwrap();
            inputs.path = &route;
        } else {
            req.body = Bytes::from(serde_json::json!({"value": &encoded_header}).to_string());
        }
        let write = Operation {
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        };
        let failure = super::super::run(
            Runtime {
                configured_credentials: None,
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &sleeper,
                discovery: None,
                jitter: &mut || 0,
            },
            &write,
            Auth::Key,
            &req,
            inputs,
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(failure.error, Error::Provider(_)));
        assert_eq!(failure.dispatch, crate::WriteDispatch::NotSent);
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn raw_uri_and_header_checks_refuse_over_limit_credentials() {
    let credentials = SentCredentials::for_test(vec![Secret::new("x".repeat((256 << 10) + 1))]);
    let mut refused = [false; 2];
    for (index, raw_header) in [false, true].into_iter().enumerate() {
        let server = Server::start(vec![response("200 OK", &[])]);
        let (ctx, clock, deadline) = ctx();
        let mut req = request(&format!("{}/ordinary?path=ordinary", server.origin));
        let auth = if raw_header {
            req.headers.insert(
                "x-note",
                http::HeaderValue::from_bytes(b"\xffordinary").unwrap(),
            );
            Auth::None
        } else {
            req.credentials.push(CredentialHeader {
                name: http::header::AUTHORIZATION,
                value: credentials.values()[0].clone(),
                bearer: true,
            });
            Auth::Key
        };
        let result = super::super::run(
            Runtime {
                configured_credentials: Some(&credentials),
                client: &client(&server),
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &Immediate::default(),
                discovery: None,
                jitter: &mut || 0,
            },
            &operation(Method::GET, redirect::Retry::Once),
            auth,
            &req,
            RouteInputs::default(),
        )
        .await;
        refused[index] = result
            .err()
            .is_some_and(|failure| matches!(failure.error, Error::InvalidRequest))
            && server.requests() == 0;
    }
    assert_eq!(refused, [true, true]);
}

#[tokio::test]
async fn plain_headers_reject_credentials() {
    for name in ["authorization", "x-api-key"] {
        let server = Server::start(vec![response("200 OK", &[])]);
        let clients = client(&server);
        let (ctx, clock, deadline) = ctx();
        let sleeper = Immediate::default();
        let mut req = request(&server.origin);
        req.headers.insert(
            http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            http::HeaderValue::from_static("toy-key"),
        );
        let result = run!(
            &clients,
            &ctx,
            &clock,
            deadline,
            &operation(Method::GET, redirect::Retry::Repeatable),
            Auth::None,
            &req,
            &sleeper,
            &mut || 0
        )
        .await;
        assert!(matches!(
            result,
            Err(Failure {
                error: Error::InvalidRequest,
                ..
            })
        ));
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn plain_header_cannot_repeat_bearer_value() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let mut req = request(&server.origin);
    req.headers.insert(
        "x-note",
        http::HeaderValue::from_static("prefix-toy-first-suffix"),
    );
    let result = run!(
        &clients,
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &req,
        &sleeper,
        &mut || 0
    )
    .await;
    assert!(matches!(
        result,
        Err(Failure {
            error: Error::InvalidRequest,
            ..
        })
    ));
    assert_eq!(server.requests(), 0);
}
#[tokio::test]
async fn encoded_header_cannot_repeat_refreshed_bearer() {
    let server = Server::start(vec![
        response("401 Unauthorized", &[]),
        response("200 OK", &[]),
    ]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let mut req = request(&server.origin);
    req.headers
        .insert("x-note", http::HeaderValue::from_static("to%79-next"));
    let result = run!(
        &clients,
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &req,
        &sleeper,
        &mut || 0
    )
    .await;
    assert!(matches!(
        result,
        Err(Failure {
            error: Error::InvalidRequest,
            ..
        })
    ));
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn initial_uri_with_bearer_is_refused() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let req = request(&format!("{}/?copy=to%79-first", server.origin));
    let result = run!(
        &clients,
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &req,
        &sleeper,
        &mut || 0
    )
    .await;
    assert!(matches!(
        result,
        Err(Failure {
            error: Error::InvalidRequest,
            ..
        })
    ));
    assert_eq!(server.requests(), 0);
}
#[tokio::test]
async fn redaction_only_values_can_be_sent_but_credentials_cannot() {
    use crate::wire::product::evidence::Evidence;

    let server = Server::start(vec![response("200 OK", &[]), response("200 OK", &[])]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let mut evidence = Evidence::new();
    evidence.add_redaction(&Secret::new("toy-resource-label"));
    evidence.absorb(&SentCredentials::for_test(vec![Secret::new(
        "toy-configured",
    )]));
    let op = operation(Method::POST, redirect::Retry::Once);
    for (body, query, accepted) in [
        ("toy-resource-label", "toy-resource-label", true),
        ("toy%2dconfigured", "toy-resource-label", false),
        ("toy%2dfirst", "toy-resource-label", false),
        ("toy-resource-label", "toy%2dfirst", false),
    ] {
        let mut request = request(&server.origin);
        request.url.query_pairs_mut().append_pair("label", query);
        request.body = Bytes::from(serde_json::to_vec(&serde_json::json!({"label":body})).unwrap());
        let source = Provider::default();
        let outcome = super::super::run(
            Runtime {
                configured_credentials: Some(evidence.credentials()),
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &Immediate::default(),
                discovery: None,
                jitter: &mut || 0,
            },
            &op,
            Auth::Bearer(&PublicSource(&source)),
            &request,
            RouteInputs {
                path: &[],
                query: &[("label", query)],
                ..RouteInputs::default()
            },
        )
        .await;
        if accepted {
            let response = outcome.unwrap();
            assert!(response.credentials.reflects(b"toy-resource-label"));
        } else {
            assert!(outcome.is_err());
        }
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn database_password_slot_refuses_reused_configured_iam_password() {
    use crate::wire::product::evidence::Evidence;
    use crate::{Config, ConfigOptions, IamUserAuth};

    let password = Secret::new("ToyOperationPassword9");
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_iam_user(IamUserAuth::new(
                "toy@example.test".into(),
                "toy-user".into(),
                password.clone(),
            )),
    )
    .unwrap();
    let server = Server::start(vec![
        response("200 OK", &[]),
        response("200 OK", &[]),
        response("200 OK", &[]),
    ]);
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    let (ctx, clock, deadline) = ctx();
    let mut jitter = || 0;
    let configured = config
        .session()
        .runtime(&ctx, &mut jitter)
        .unwrap()
        .configured_credentials
        .unwrap();
    let clients = client(&server);
    let mut request = request(&server.origin);
    request.body = Bytes::from(
        serde_json::to_vec(
            &serde_json::json!({"user":{"password":password.expose_secret()},"name":"toy-db"}),
        )
        .unwrap(),
    );
    let operation = operation(Method::POST, redirect::Retry::Once);
    let mut refused = [false; 3];
    for (index, order) in [None, Some(false), Some(true)].into_iter().enumerate() {
        let mut evidence = Evidence::new();
        if order == Some(true) {
            evidence.absorb(configured);
        }
        evidence.add_operation_password(&password);
        if order == Some(false) {
            evidence.absorb(configured);
        }
        let source = Provider::default();
        let result = super::super::run(
            Runtime {
                configured_credentials: Some(evidence.credentials()),
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &Immediate::default(),
                discovery: None,
                jitter: &mut || 0,
            },
            &operation,
            Auth::Bearer(&PublicSource(&source)),
            &request,
            RouteInputs {
                password_slot: Some(crate::wire::product::options::PasswordSlot::DatabaseUser(
                    &password,
                )),
                ..RouteInputs::default()
            },
        )
        .await;
        refused[index] = match result {
            Ok(_) => false,
            Err(Failure {
                error: Error::Provider(error),
                ..
            }) => {
                assert_eq!(error.class(), crate::ErrorClass::InvalidInput);
                true
            }
            Err(_) => panic!("unexpected sender failure"),
        };
    }
    assert_eq!(refused, [false, true, true]);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn dropped_database_write_records_the_submitted_password() {
    use crate::wire::product::{evidence::Evidence, exit, options::PasswordSlot};
    let (sent, received) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![Response::StallBeforeHead(sent)]);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let operation = operation(Method::POST, redirect::Retry::Once);
    let password = Secret::new("toy-database-password");
    let mut evidence = Evidence::new();
    evidence.add_operation_password(&password);
    let mut request = request(&server.origin);
    request.body =
        Bytes::from(serde_json::json!({"user":{"password":password.expose_secret()}}).to_string());
    crate::RequestContext::with_response_screening(async {
        let mut jitter = || 0;
        let sleeper = Immediate::default();
        let source = Provider::default();
        let source = PublicSource(&source);
        let send = super::super::run(
            Runtime {
                configured_credentials: Some(evidence.credentials()),
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &sleeper,
                discovery: None,
                jitter: &mut jitter,
            },
            &operation,
            Auth::Bearer(&source),
            &request,
            RouteInputs {
                password_slot: Some(PasswordSlot::DatabaseUser(&password)),
                ..RouteInputs::default()
            },
        );
        tokio::select! {
            signal = received => signal.unwrap(),
            _ = send => panic!("write should still be pending"),
        }
        assert!(exit::recorded_exactly(password.expose_secret()));
        assert!(exit::private_safe(&password));
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn post_receipt_refusal_revokes_the_projection_and_private_delivery() {
    assert_post_receipt_refusal(
        redirect::Classification::Write,
        crate::WriteDispatch::MayHaveBeenSent,
        crate::ErrorClass::NotSettled,
    )
    .await;
}

#[tokio::test]
async fn side_effect_free_post_does_not_set_mutation_evidence_on_exhaustion() {
    assert_post_receipt_refusal(
        redirect::Classification::Read,
        crate::WriteDispatch::NotAWrite,
        crate::ErrorClass::Api,
    )
    .await;
}

async fn assert_post_receipt_refusal(
    class: redirect::Classification,
    dispatch: crate::WriteDispatch,
    error_class: crate::ErrorClass,
) {
    use crate::wire::product::{
        evidence::Evidence as PublicEvidence,
        exit,
        response::{BodyMatcher, Screen},
    };
    let canary = "!".repeat(131_073);
    let response_bytes =
        serde_json::to_vec(&serde_json::json!({"issued":canary,"echo":canary})).unwrap();
    let server = Server::start(vec![Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), response_bytes.len().to_string())],
        body: response_bytes,
    }]);
    let (ctx, clock, deadline) = ctx();
    let finished = exit::finish!("", async {
        let reply = super::super::run(
            Runtime {
                configured_credentials: None,
                client: &client(&server),
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &Immediate::default(),
                discovery: None,
                jitter: &mut || 0,
            },
            &Operation {
                class,
                cap: 1 << 20,
                ..operation(Method::POST, redirect::Retry::Once)
            },
            Auth::None,
            &request(&server.origin),
            RouteInputs::default(),
        )
        .await
        .unwrap();
        assert!(!exit::bytes_reflect(b"earlier clean diagnostic"));
        let mut evidence = PublicEvidence::from_credentials(&reply.credentials);
        evidence.add_issued_secret(&Secret::new(&canary));
        assert!(exit::bytes_reflect(b"earlier clean diagnostic"));
        assert_eq!(
            BodyMatcher::new(evidence.credentials(), 0).scan(b"", false),
            Screen::Indeterminate
        );
        assert!(!exit::private_safe(&Secret::new(
            "independent-private-value"
        )));
        Err(crate::Failure::new(
            crate::Error::new(crate::ErrorClass::Api),
            Some(serde_json::json!({"issued":canary,"echo":canary})),
            crate::WriteDispatch::NotAWrite,
        )
        .with_private_delivery(Secret::new(&canary)))
    })
    .unwrap_err();
    assert_eq!(finished.error().class(), error_class);
    assert!(finished.error().is_credential_exhaustion());
    assert_eq!(finished.write_dispatch(), dispatch);
    assert!(finished.partial().is_none());
    assert!(finished.private_delivery().is_none());
    assert_eq!(server.requests(), 1);
}
