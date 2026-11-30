use super::*;
use crate::wire::product::options::AttemptCheck;

struct Signin;
impl BearerSource for Signin {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            Ok(BearerToken {
                token: Token::new(Secret::new("toy-first"), None),
                obtained_at: None,
                signin_credentials: crate::wire::product::evidence::SigninManifest::new(
                    &SentCredentials::for_test(vec![Secret::new("toy-signin")]),
                ),
            })
        })
    }
    fn rejected<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn refuse_if(
    secret: &'static str,
) -> impl Fn(&SentCredentials) -> Option<Box<crate::Error>> + Sync {
    move |credentials| {
        credentials
            .contains_exact(secret, false)
            .then(|| Box::new(crate::Error::new(crate::ErrorClass::Api)))
    }
}

fn write(check: AttemptCheck<'_>) -> Operation<'_> {
    Operation {
        attempt_check: Some(check),
        class: redirect::Classification::Write,
        no_redirect: true,
        ..operation(Method::POST, redirect::Retry::Repeatable)
    }
}

#[tokio::test]
async fn known_route_reflection_refuses_before_signin() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let source = Provider {
        empty: true,
        ..Provider::default()
    };
    let configured = SentCredentials::for_test(vec![Secret::new("jkl")]);
    let failure = super::super::run(
        Runtime {
            configured_credentials: Some(&configured),
            client: &client(&server),
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &Immediate::default(),
            discovery: None,
            jitter: &mut || 0,
        },
        &Operation {
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        },
        Auth::Bearer(&PublicSource(&source)),
        &request(&format!("{}/pre6A6B6Cpost", server.origin)),
        RouteInputs {
            path: &["pre6A6B6Cpost"],
            ..RouteInputs::default()
        },
    )
    .await
    .err()
    .unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(matches!(failure.error, Error::InvalidRequest));
    assert_eq!(failure.dispatch, crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn first_attempt_compares_the_sign_in_credentials() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let check = refuse_if("toy-signin");
    let failure = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &write(AttemptCheck(&check)),
        Auth::Bearer(&Signin),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(failure.error, Error::Provider(_)));
    assert_eq!(failure.dispatch, crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn bearer_refreshed_after_a_401_is_compared_without_the_401_status() {
    let server = Server::start(vec![
        response("401 Unauthorized", &[]),
        response("200 OK", &[]),
    ]);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let source = Provider::default();
    let check = refuse_if("Bearer toy-next");
    let failure = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &write(AttemptCheck(&check)),
        Auth::Bearer(&PublicSource(&source)),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(failure.error, Error::Provider(_)));
    assert_eq!(failure.status, None);
    assert_eq!(failure.dispatch, crate::WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn guard_reflection_on_401_rejects_and_evicts_without_resending() {
    struct Aged {
        age: i64,
        rejection: Mutex<Option<bool>>,
        acquisitions: AtomicUsize,
    }
    impl BearerSource for Aged {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>> {
            self.acquisitions.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(Ok(BearerToken {
                token: Token::new(Secret::new("toy-session-token"), None),
                obtained_at: Some(unauthorized::ObtainedAt::Disk(
                    OffsetDateTime::UNIX_EPOCH - time::Duration::seconds(self.age),
                )),
                signin_credentials: None,
            })))
        }
        fn rejected<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
            evict: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            *self.rejection.lock().unwrap() = Some(evict);
            Box::pin(std::future::ready(Ok(())))
        }
    }
    fn refuse(
        _: &'static str,
        _: http::StatusCode,
        _: &[u8],
        _: &SentCredentials,
        _: &SentCredentials,
        _: crate::wire::product::response::Screen,
        _: &crate::wire::product::response::ScanBudget,
    ) -> Option<Box<crate::Error>> {
        Some(Box::new(crate::Error::new(crate::ErrorClass::Api)))
    }
    for (callback, age, evict) in [
        (false, 29, false),
        (false, 30, true),
        (true, 29, false),
        (true, 30, true),
    ] {
        let body = br#"{"reason":"toy-session-token"}"#;
        let server = Server::start(vec![Response::Http {
            status: "401 Unauthorized".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let source = Aged {
            age,
            rejection: Mutex::new(None),
            acquisitions: AtomicUsize::new(0),
        };
        let (ctx, clock, deadline) = ctx();
        let result = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &Operation {
                guard: (!callback).then_some("test.guard"),
                response_guard: callback.then_some(("test.guard", refuse as ResponseGuard)),
                ..operation(Method::GET, redirect::Retry::Repeatable)
            },
            Auth::Bearer(&source),
            &request(&server.origin),
            &Immediate::default(),
            &mut || 0
        )
        .await;
        let failure = result.err().unwrap();
        assert_eq!(*source.rejection.lock().unwrap(), Some(evict));
        assert_eq!(source.acquisitions.load(Ordering::SeqCst), 1);
        assert_eq!(
            failure.status,
            callback.then_some(http::StatusCode::UNAUTHORIZED)
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn capped_guard_and_outbound_body_allow_a_loopback_write() {
    use crate::wire::product::{
        evidence::Evidence,
        response::{
            Screen,
            work_tests::{CAP, bulk, credential_limit_fixture},
        },
    };
    let credentials = credential_limit_fixture();
    let body = format!("{{\"payload\":\"{}\"}}", bulk(CAP - 14, true));
    let mut guard = Evidence::from_credentials(&credentials);
    assert_eq!(guard.go_peer_body_screen(body.as_bytes()), Screen::Clean);
    assert!(guard.keep_guard_for_test("test.guard", body.as_bytes()));
    guard
        .keep_decoded_operands("test.guard", &bulk(CAP, false))
        .unwrap();
    guard
        .keep_cached_check("test.guard", CAP, || {
            |creds, budget| {
                let matcher = crate::wire::product::response::BodyMatcher::shared(creds, budget);
                matcher
                    .reflects(bulk(CAP, false).as_bytes(), false)
                    .then(|| Box::new(crate::Error::new(crate::ErrorClass::Api)))
            }
        })
        .unwrap();
    let price = crate::wire::product::guard::Guarded::price(&mut guard, 10.0, 20.0).unwrap();
    assert!(price.recheck(&guard).is_ok());
    assert!(guard.recheck_read_proofs().is_ok());

    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let check = |_: &SentCredentials| guard.recheck_read_proofs().err();
    let mut outgoing = request(&format!("{}/ordinary?view=public", server.origin));
    outgoing
        .headers
        .insert("x-note", http::HeaderValue::from_static("public heading"));
    outgoing.body = bytes::Bytes::from(body);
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
        &write(AttemptCheck(&check)),
        Auth::None,
        &outgoing,
        RouteInputs {
            path: &["ordinary"],
            query: &[("view", "public")],
            ..Default::default()
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
    assert_eq!(server.bodies()[0].len(), CAP);
}

#[tokio::test]
async fn capped_password_body_uses_the_same_index_for_both_views() {
    use crate::wire::product::{
        evidence::Evidence,
        options::PasswordSlot,
        response::work_tests::{CAP, bulk},
    };
    let password = Secret::new("local-password");
    let mut evidence = Evidence::new();
    evidence.add_secret(&Secret::new("unrelated-transport"));
    evidence.add_operation_password(&password);
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let mut outgoing = request(&server.origin);
    let pieces = [
        "{\"password\":\"",
        password.expose_secret(),
        "\",\"payload\":\"",
        "\"}",
    ];
    let fill = bulk(
        CAP - pieces.iter().map(|piece| piece.len()).sum::<usize>(),
        true,
    );
    outgoing.body = format!(
        "{}{}{}{}{}",
        pieces[0], pieces[1], pieces[2], fill, pieces[3]
    )
    .into();
    let result = super::super::run(
        Runtime {
            configured_credentials: Some(evidence.credentials()),
            client: &client(&server),
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &Immediate::default(),
            discovery: None,
            jitter: &mut || 0,
        },
        &Operation {
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        },
        Auth::None,
        &outgoing,
        RouteInputs {
            password_slot: Some(PasswordSlot::IamUser(&password)),
            ..Default::default()
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
    assert_eq!(server.bodies()[0].len(), CAP);
}

#[tokio::test]
async fn a_refused_257th_raw_value_revokes_a_queued_attempt_before_the_wire() {
    use crate::wire::send::{self, Encoding};
    let server = Server::start(vec![response("200 OK", &[])]);
    let (_, clock, deadline) = ctx();
    crate::wire::product::exit::scope(async {
        let mut full = SentCredentials::default();
        for i in 0..256 {
            full.record(&Secret::new(format!("synthetic-value-{i:03}")));
        }
        let outgoing = || {
            http::Request::get(&server.origin)
                .body(http_body_util::Full::new(bytes::Bytes::new()))
                .unwrap()
        };
        let queued = send::admit(outgoing(), &full, &full, false).unwrap();
        let mut exceeded = full.clone();
        exceeded.record(&Secret::new("one additional synthetic value"));
        assert!(matches!(
            send::admit(outgoing(), &exceeded, &exceeded, false),
            Err(send::Error::CredentialAdmission)
        ));
        assert!(matches!(
            send::once(
                client(&server).one_send.as_client(),
                queued,
                1,
                Encoding::Identity,
                &clock,
                deadline
            )
            .await,
            Err(send::Error::CredentialAdmission)
        ));
        assert!(matches!(
            send::admit(outgoing(), &full, &full, false),
            Err(send::Error::CredentialAdmission)
        ));
    })
    .await;
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn seed_failure_refuses_a_product_write_before_dispatch() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let mut outgoing = request(&server.origin);
    outgoing.credentials.push(CredentialHeader {
        name: http::header::AUTHORIZATION,
        value: Secret::new("synthetic-key"),
        bearer: true,
    });
    let result = crate::wire::product::exit::admission_seed_failure_scope(super::super::run(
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
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        },
        Auth::Key,
        &outgoing,
        RouteInputs::default(),
    ))
    .await
    .err()
    .unwrap();
    assert!(matches!(result.error, Error::InvalidRequest));
    assert_eq!(result.dispatch, crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn post_receipt_refusal_revokes_the_projection_and_private_delivery() {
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
    let finished = exit::finish!(async {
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
                class: redirect::Classification::Write,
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
            crate::WriteDispatch::MayHaveBeenSent,
        )
        .with_private_delivery(Secret::new(&canary)))
    })
    .unwrap_err();
    assert_eq!(finished.error().class(), crate::ErrorClass::InvalidInput);
    assert_eq!(
        finished.write_dispatch(),
        crate::WriteDispatch::MayHaveBeenSent
    );
    assert!(finished.partial().is_none());
    assert!(finished.private_delivery().is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn rotating_bearer_checks_every_registered_request_role() {
    const REFLECTION: &str = "pre66post";
    const QUERY: &[(&str, &str)] = &[("resourceUuid", REFLECTION)];
    const ALARM: &[(&str, &str)] = &[("alarm", REFLECTION)];
    const DIMENSIONS: &[(&str, &str)] = &[("dimensions", REFLECTION)];
    const VALUES: &[&str] = &[REFLECTION];
    const PATHS: &[crate::wire::product::request_roles::IdentifierPath] = &[&["routes", "target"]];
    const VPC: &[crate::wire::product::request_roles::IdentifierPath] = &[&["vpc"]];
    let aliases = [
        "policyIdList",
        "serverIdList",
        "associatedNetworks",
        "subnetAssociationList",
        "iamUsers",
        "iamGroups",
        "serviceAccounts",
        "encryptionType",
        "region",
    ];
    for (label, body) in aliases
        .into_iter()
        .map(|name| {
            (
                if name == "region" {
                    "body region"
                } else {
                    name
                },
                Some(serde_json::json!({(name): REFLECTION})),
            )
        })
        .chain([
            (
                "nested target",
                Some(serde_json::json!({"routes":[{"target":REFLECTION}]})),
            ),
            ("ACL vpc", Some(serde_json::json!({"vpc": REFLECTION}))),
            ("query", None),
            ("alarm", None),
            ("dimensions", None),
            ("filter", None),
            ("portal-user-id", None),
            ("region", None),
            ("region_id", None),
        ])
    {
        let server = Server::start(vec![
            response("401 Unauthorized", &[]),
            response("200 OK", &[]),
        ]);
        let (ctx, clock, deadline) = ctx();
        let source = Provider {
            later: Some("f"),
            ..Provider::default()
        };
        let mut outbound = request(&server.origin);
        let mut inputs = RouteInputs::default();
        match label {
            "nested target" => inputs.identifier_paths = PATHS,
            "ACL vpc" => inputs.identifier_paths = VPC,
            "query" => inputs.query = QUERY,
            "alarm" => {
                inputs.query = ALARM;
                inputs.identifier_query_keys = &["alarm"];
            }
            "dimensions" => {
                inputs.query = DIMENSIONS;
                inputs.identifier_query_keys = &["dimensions"];
            }
            "filter" => inputs.identifier_values = VALUES,
            "portal-user-id" => {
                outbound
                    .headers
                    .insert(label, http::HeaderValue::from_static("1236612"));
            }
            "region" | "region_id" => {
                outbound
                    .headers
                    .insert(label, http::HeaderValue::from_static(REFLECTION));
            }
            _ => {}
        }
        if let Some(body) = body {
            outbound.body = serde_json::to_vec(&body).unwrap().into();
        }
        let result = super::super::run(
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
            &operation(Method::POST, redirect::Retry::Repeatable),
            Auth::Bearer(&PublicSource(&source)),
            &outbound,
            inputs,
        )
        .await;
        assert!(result.is_err(), "{label}");
        assert_eq!(server.requests(), 1, "{label}");
        assert_eq!(source.count.load(Ordering::SeqCst), 2, "{label}");
    }
}

#[tokio::test]
async fn previous_response_receipt_is_revoked_by_new_admission() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    crate::wire::product::exit::scope(async {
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
            &operation(Method::GET, redirect::Retry::Once),
            Auth::None,
            &request(&server.origin),
            RouteInputs {
                descriptor: Some(("test", "")),
                project_output: true,
                ..RouteInputs::default()
            },
        )
        .await
        .unwrap();
        assert!(reply.clean_receipt().is_some());
        let mut batch = SentCredentials::default();
        batch.record(&Secret::new("new-synthetic-credential"));
        let index = crate::wire::product::exit::current_index().unwrap();
        assert!(index.admit(&batch, false).is_some());
        assert!(reply.clean_receipt().is_none());
        assert!(reply.clean_request().is_none());
        assert!(reply.decode_projection(|_| Ok(())).is_err());
    })
    .await;
}

#[tokio::test]
async fn write_checks_and_outbound_use_the_same_last_work_unit() {
    use crate::wire::product::response::{ScanBudget, active_budget};
    let credentials = SentCredentials::default();
    let budget = ScanBudget::new(16);
    let before = budget.remaining();
    let sample = request("https://localhost/ordinary");
    let inputs = RouteInputs {
        path: &["ordinary"],
        ..Default::default()
    };
    super::super::screening::outbound(
        &sample,
        inputs,
        Auth::None,
        &credentials,
        &credentials,
        &budget,
    )
    .unwrap();
    let needed = before - budget.remaining();
    assert!(needed > 0);
    for short in [0, 1] {
        let server = Server::start(vec![response("200 OK", &[])]);
        let (ctx, clock, deadline) = ctx();
        let outgoing = request(&format!("{}/ordinary", server.origin));
        let check = |_: &SentCredentials| {
            let decision = active_budget().unwrap();
            assert!(decision.charge(decision.remaining() - needed + short));
            None
        };
        let result = super::super::run(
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
            &write(AttemptCheck(&check)),
            Auth::None,
            &outgoing,
            inputs,
        )
        .await;
        assert_eq!(result.is_ok(), short == 0);
        assert_eq!(server.requests(), 1 - short);
    }
}
