use super::*;
use crate::wire::product::{exit, guard::decide_with_sources, options::FailureRule};

fn target(
    server: &Server,
    operation: &'static str,
    method: Method,
    route: &'static str,
    id: &str,
    query: &[(&str, &str)],
) -> crate::wire::product::operation::RequestTarget {
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    crate::wire::product::operation::RequestTarget::new(
        &base,
        operation,
        method,
        route,
        &[id],
        query,
    )
    .unwrap()
}

#[tokio::test]
async fn declaration_does_not_turn_bad_replies_or_diagnostics_into_sources() {
    let cases = [
        response("403 Forbidden", b"{"),
        response("403 Forbidden", &[b'x'; 101]),
        Response::RawClose(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\n\r\n{".to_vec()),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/elsewhere".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ];
    for (index, reply) in cases.into_iter().enumerate() {
        let server = Server::start(vec![reply]);
        let empty = SourceSet::default();
        let options = Options {
            failure_rule: FailureRule::range(
                StatusCode::BAD_REQUEST,
                StatusCode::from_u16(599).unwrap(),
                true,
            ),
            ..Options::with_sources(&empty)
        };
        let mut evidence = Evidence::new();
        let failure = call_evidence(
            &server,
            &declaration(),
            &options,
            "one",
            "toy-first",
            &mut evidence,
        )
        .await
        .unwrap_err();
        if index < 3 {
            assert!(failure.error().classified_source().is_err());
        } else {
            assert!(!matches!(failure.error().classified_source(), Ok(Some(_))));
        }
        if index < 3 {
            assert!(failure.error().detail::<RefusedGuard>().is_some());
        }
        if index == 1 || index == 2 {
            assert!(failure.error().detail::<BodyReadFailure>().is_some());
            let remapped =
                crate::Error::new(ErrorClass::Api).retaining_response_proof(failure.error());
            assert!(remapped.is_err());
        }
        let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
        let (context, _) = crate::RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        assert!(!matches!(
            failure
                .error()
                .no_response_allows(&target, &context, &clock),
            Ok(true)
        ));
        assert_eq!(server.requests(), 1);
    }
    let server = Server::start(vec![response("403 Forbidden", b"{}")]);
    let empty = SourceSet::default();
    let failure = call_evidence(
        &server,
        &declaration(),
        &Options::with_sources(&empty),
        "one",
        "toy-first",
        &mut Evidence::new(),
    )
    .await
    .unwrap_err();
    assert!(failure.error().classified_source().unwrap().is_none());
    let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
    let forged = crate::Error::new(ErrorClass::Api).with_http_status(StatusCode::FORBIDDEN);
    assert!(
        forged
            .declared_failure_sources(StatusCode::FORBIDDEN, &target, |_| true)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn no_response_provenance_excludes_provider_and_local_failures() {
    let server = Server::start(vec![
        Response::Close,
        response("200 OK", br#"{"id":"next"}"#),
    ]);
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[], true),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    let mut evidence = Evidence::new();
    let failure = call_evidence(&server, &op, &options, "one", "toy-first", &mut evidence)
        .await
        .unwrap_err();
    let other_target = target(&server, op.id, Method::POST, op.template, "one", &[]);
    let target = target(&server, op.id, Method::GET, op.template, "one", &[]);
    let (ctx, cancel) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    assert!(
        failure
            .error()
            .no_response_allows(&target, &ctx, &clock)
            .unwrap()
    );
    assert!(
        !failure
            .error()
            .no_response_allows(&other_target, &ctx, &clock)
            .unwrap()
    );
    assert!(
        call_evidence(
            &server,
            &op,
            &Options::with_sources(&empty),
            "next",
            "toy-first",
            &mut evidence
        )
        .await
        .is_ok()
    );
    assert_eq!(server.requests(), 2);
    cancel.cancel();
    assert!(
        failure
            .error()
            .no_response_allows(&target, &ctx, &clock)
            .is_err()
    );
    let (ctx, _) = crate::RequestContext::new();
    let provider = call_evidence_with(
        &server,
        &op,
        &options,
        "one",
        &[],
        EvidenceSource::FailedSignin,
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(
        !provider
            .error()
            .no_response_allows(&target, &ctx, &clock)
            .unwrap()
    );
    let local = call_evidence(&server, &op, &options, "bad_id", "toy-first", &mut evidence)
        .await
        .unwrap_err();
    assert!(
        !local
            .error()
            .no_response_allows(&target, &ctx, &clock)
            .unwrap()
    );
}

#[tokio::test]
async fn declared_404_and_absence_share_one_receipt() {
    let server = Server::start(vec![response("404 Not Found", b"{}")]);
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::NOT_FOUND], false),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    let failure = call_evidence(
        &server,
        &op,
        &options,
        "one",
        "toy-first",
        &mut Evidence::new(),
    )
    .await
    .unwrap_err();
    let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
    let generic = failure
        .error()
        .declared_failure_sources(StatusCode::NOT_FOUND, &target, |_| true)
        .unwrap()
        .unwrap();
    let absence = failure
        .error()
        .absence_sources(
            crate::wire::product::absence::AbsenceRoute::global(op.id, "GET", op.template),
            &["one"],
        )
        .unwrap()
        .unwrap();
    assert!(
        generic
            .receipts()
            .next()
            .unwrap()
            .same_receipt(absence.receipts().next().unwrap())
    );
}

#[tokio::test]
async fn declared_forbidden_response_is_captured_on_raw_path() {
    let server = Server::start(vec![response("403 Forbidden", b"{}")]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::FORBIDDEN], false),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    let mut evidence = Evidence::new();
    let reply = execute_raw(
        sender::Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &clock,
            deadline: clock.monotonic_now() + Duration::from_secs(5),
            sleeper: &Immediate,
            discovery: None,
            jitter: &mut || 0,
        },
        &base,
        &op,
        &options,
        &["one"],
        &[],
        RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
        bytes::Bytes::new(),
        &mut evidence,
    )
    .await
    .unwrap();
    let local = reply.with_declared_failure(crate::Error::new(ErrorClass::InvalidInput));
    assert!(local.classified_source().unwrap().is_none());
    let error = reply
        .classify(op.id, op.success, (true, false, op.retry), false)
        .unwrap_err();
    let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
    assert!(
        error
            .declared_failure_sources(StatusCode::FORBIDDEN, &target, |_| true)
            .is_ok_and(|source| source.is_some())
    );
}

#[tokio::test]
async fn changed_generation_refuses_classified_capture() {
    let server = Server::start(vec![response("403 Forbidden", b"{}")]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::FORBIDDEN], false),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    exit::scope(async {
        let mut evidence = Evidence::new();
        let reply = execute_raw(
            sender::Runtime {
                configured_credentials: None,
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline: clock.monotonic_now() + Duration::from_secs(5),
                sleeper: &Immediate,
                discovery: None,
                jitter: &mut || 0,
            },
            &base,
            &op,
            &options,
            &["one"],
            &[],
            RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await
        .unwrap();
        let credentials = sender::SentCredentials::for_test(vec![Secret::new("toy-concurrent")]);
        assert!(
            exit::current_index()
                .unwrap()
                .admit(&credentials, false)
                .is_some()
        );
        let error = reply
            .classify(op.id, op.success, (true, false, op.retry), false)
            .unwrap_err();
        assert!(error.detail::<RefusedGuard>().is_some());
        assert!(error.classified_source().is_err());
    })
    .await;
}

#[tokio::test]
async fn poll_replaces_failure_receipt_and_releases_its_slot() {
    let server = Server::start((0..520).map(|_| response("403 Forbidden", b"{}")).collect());
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
    let op = declaration();
    exit::scope(async {
        let mut evidence = Evidence::new();
        let mut sources = SourceSet::default();
        for _ in 0..520 {
            let options = Options {
                failure_rule: FailureRule::statuses(&[StatusCode::FORBIDDEN], false),
                ..Options::with_sources(&sources)
            };
            let failure = execute_with_evidence::<Json>(
                sender::Runtime {
                    configured_credentials: None,
                    client: &clients,
                    ctx: &ctx,
                    clock: &clock,
                    deadline: clock.monotonic_now() + Duration::from_secs(5),
                    sleeper: &Immediate,
                    discovery: None,
                    jitter: &mut || 0,
                },
                &base,
                &op,
                &options,
                &["one"],
                &[],
                &EvidenceSource::Token("toy-first"),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await
            .unwrap_err();
            sources = failure
                .error()
                .declared_failure_sources(StatusCode::FORBIDDEN, &target, |_| true)
                .unwrap()
                .unwrap();
        }
        assert!(decide_with_sources(&evidence, &sources, |_| ()).is_ok());
        assert_eq!(server.requests(), 520);
    })
    .await;
}

#[tokio::test]
async fn single_classification_attaches_the_provider_code_proof() {
    for (reply, status, declared) in [
        ("403 Forbidden", 403, true),
        ("404 Not Found", 404, true),
        ("500 Internal Server Error", 500, true),
        ("500 Internal Server Error", 500, false),
    ] {
        let server = Server::start(vec![response(reply, br#"{"code":"InvalidResponse"}"#)]);
        let clients = sender::Clients {
            pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
            one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
        };
        let (ctx, _) = crate::RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        let empty = SourceSet::default();
        let options = Options {
            failure_rule: FailureRule::range(
                StatusCode::BAD_REQUEST,
                StatusCode::from_u16(599).unwrap(),
                false,
            )
            .filter(|_| declared),
            ..Options::with_sources(&empty)
        };
        let op = declaration();
        exit::scope(async {
            let mut evidence = Evidence::new();
            let reply = execute_raw(
                sender::Runtime {
                    configured_credentials: None,
                    client: &clients,
                    ctx: &ctx,
                    clock: &clock,
                    deadline: clock.monotonic_now() + Duration::from_secs(5),
                    sleeper: &Immediate,
                    discovery: None,
                    jitter: &mut || 0,
                },
                &base,
                &op,
                &options,
                &["one"],
                &[],
                RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await
            .unwrap();
            let error = reply
                .classify(op.id, op.success, (true, false, op.retry), false)
                .unwrap_err();
            let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
            let sources = error.declared_failure_sources(
                StatusCode::from_u16(status).unwrap(),
                &target,
                |_| true,
            );
            if declared {
                let sources = sources
                    .unwrap_or_else(|_| panic!("declared {status} lost its proof"))
                    .unwrap_or_else(|| panic!("declared {status} has no proof"));
                assert!(decide_with_sources(&evidence, &sources, |_| ()).is_ok());
                assert!(!error.receipt_refused());
            } else {
                assert!(sources.is_err());
                assert!(error.receipt_refused());
            }
        })
        .await;
    }
}

#[tokio::test]
async fn provider_invalid_response_code_is_a_proof_only_under_declaration() {
    for (reply, status, declared) in [
        ("403 Forbidden", 403, true),
        ("404 Not Found", 404, true),
        ("500 Internal Server Error", 500, true),
        ("500 Internal Server Error", 500, false),
    ] {
        let server = Server::start(vec![response(reply, br#"{"code":"InvalidResponse"}"#)]);
        let empty = SourceSet::default();
        let options = Options {
            failure_rule: FailureRule::range(
                StatusCode::BAD_REQUEST,
                StatusCode::from_u16(599).unwrap(),
                false,
            )
            .filter(|_| declared),
            ..Options::with_sources(&empty)
        };
        let mut evidence = Evidence::new();
        let failure = call_evidence(
            &server,
            &declaration(),
            &options,
            "one",
            "toy-first",
            &mut evidence,
        )
        .await
        .unwrap_err();
        let error = failure.error();
        let api = error.api_error().unwrap();
        assert!(api.is_invalid_response() && !api.is_local_invalid_response());
        assert_eq!(api.is_provider_invalid_response(), !declared);
        let target = target(&server, "test.get", Method::GET, "items/{}", "one", &[]);
        let sources =
            error
                .declared_failure_sources(StatusCode::from_u16(status).unwrap(), &target, |_| true);
        if declared {
            let sources = sources
                .unwrap_or_else(|_| panic!("declared {status} was refused"))
                .unwrap();
            assert!(decide_with_sources(&evidence, &sources, |_| ()).is_ok());
            assert!(!error.receipt_refused());
        } else {
            assert!(sources.is_err());
            assert!(error.receipt_refused());
        }
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn declared_forbidden_response_is_captured_on_typed_path() {
    let server = Server::start(vec![response(
        "403 Forbidden",
        br#"{"message":"denied","ignored":"public"}"#,
    )]);
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::FORBIDDEN], false),
        ..Options::with_sources(&empty)
    };
    let failure = call_evidence(
        &server,
        &declaration(),
        &options,
        "one",
        "toy-first",
        &mut Evidence::new(),
    )
    .await
    .unwrap_err();
    assert!(failure.error().classified_source().unwrap().is_some());
}

#[tokio::test]
async fn declared_failure_sources_bind_request_and_recheck_later_credentials() {
    for later_token in ["toy-clean", "toy-later-secret"] {
        let server = Server::start(vec![
            response(
                "403 Forbidden",
                br#"{"message":"denied","ignored":"toy-later-secret"}"#,
            ),
            response("200 OK", br#"{"id":"next"}"#),
        ]);
        exit::scope(async {
            let empty = SourceSet::default();
            let options = Options {
                failure_rule: FailureRule::statuses(&[StatusCode::FORBIDDEN], false),
                ..Options::with_sources(&empty)
            };
            let op = declaration();
            let mut evidence = Evidence::new();
            let failure = call_evidence_with(
                &server,
                &op,
                &options,
                "one",
                &[("page", "2")],
                EvidenceSource::Token("toy-first"),
                &mut evidence,
            )
            .await
            .unwrap_err();
            let error = failure.error();
            let wrong = [
                (
                    StatusCode::NOT_FOUND,
                    target(
                        &server,
                        op.id,
                        Method::GET,
                        op.template,
                        "one",
                        &[("page", "2")],
                    ),
                ),
                (
                    StatusCode::FORBIDDEN,
                    target(
                        &server,
                        "other",
                        Method::GET,
                        op.template,
                        "one",
                        &[("page", "2")],
                    ),
                ),
                (
                    StatusCode::FORBIDDEN,
                    target(
                        &server,
                        op.id,
                        Method::POST,
                        op.template,
                        "one",
                        &[("page", "2")],
                    ),
                ),
                (
                    StatusCode::FORBIDDEN,
                    target(
                        &server,
                        op.id,
                        Method::GET,
                        "other/{}",
                        "one",
                        &[("page", "2")],
                    ),
                ),
                (
                    StatusCode::FORBIDDEN,
                    target(
                        &server,
                        op.id,
                        Method::GET,
                        op.template,
                        "two",
                        &[("page", "2")],
                    ),
                ),
                (
                    StatusCode::FORBIDDEN,
                    target(
                        &server,
                        op.id,
                        Method::GET,
                        op.template,
                        "one",
                        &[("page", "3")],
                    ),
                ),
            ];
            for (status, target) in wrong {
                assert!(
                    error
                        .declared_failure_sources(status, &target, |_| true)
                        .unwrap()
                        .is_none()
                );
            }
            let target = target(
                &server,
                op.id,
                Method::GET,
                op.template,
                "one",
                &[("page", "2")],
            );
            assert!(
                error
                    .declared_failure_sources(StatusCode::FORBIDDEN, &target, |_| false)
                    .unwrap()
                    .is_none()
            );
            let sources = error
                .declared_failure_sources(StatusCode::FORBIDDEN, &target, |_| true)
                .unwrap()
                .unwrap();
            let result = call_evidence(
                &server,
                &op,
                &Options::with_sources(&sources),
                "next",
                later_token,
                &mut evidence,
            )
            .await;
            let clean = later_token == "toy-clean";
            assert_eq!(result.is_ok(), clean);
            assert_eq!(server.requests(), if clean { 2 } else { 1 });
            assert_eq!(
                decide_with_sources(&evidence, &sources, |_| ()).is_ok(),
                clean
            );
            let public = evidence.screen_public_error(
                crate::Error::new(ErrorClass::Api)
                    .retaining_response_proof(error)
                    .unwrap(),
            );
            assert!(public.classified_source().unwrap().is_none());
            assert!(!format!("{public:?}").contains("toy-later-secret"));
        })
        .await;
    }
}
