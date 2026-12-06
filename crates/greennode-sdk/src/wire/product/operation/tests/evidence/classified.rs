use super::*;
use crate::wire::product::{exit, guard::decide_with_sources, options::FailureRule};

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
        assert!(failure.error().classified_source().is_none());
        if index < 3 {
            assert!(failure.error().detail::<RefusedGuard>().is_some());
        }
        if index == 1 || index == 2 {
            assert!(failure.error().detail::<BodyReadFailure>().is_some());
            let remapped =
                crate::Error::new(ErrorClass::Api).retaining_response_proof(failure.error());
            assert!(remapped.detail::<BodyReadFailure>().is_some());
            assert!(remapped.detail::<RefusedGuard>().is_some());
        }
        let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
        let (context, _) = crate::RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        assert!(
            !failure
                .error()
                .no_response_allows("test.get", "GET", "items/{}", &target, &context, &clock)
        );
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
    assert!(failure.error().classified_source().is_none());
    let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
    let forged = crate::Error::new(ErrorClass::Api).with_http_status(StatusCode::FORBIDDEN);
    assert!(
        forged
            .declared_failure_sources(
                StatusCode::FORBIDDEN,
                "test.get",
                "GET",
                "items/{}",
                &target,
                |_| true
            )
            .is_err()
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
    let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
    let (ctx, cancel) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    assert!(
        failure
            .error()
            .no_response_allows(op.id, "GET", op.template, &target, &ctx, &clock)
    );
    assert!(
        !failure
            .error()
            .no_response_allows(op.id, "POST", op.template, &target, &ctx, &clock)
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
        !failure
            .error()
            .no_response_allows(op.id, "GET", op.template, &target, &ctx, &clock)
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
            .no_response_allows(op.id, "GET", op.template, &target, &ctx, &clock)
    );
    let local = call_evidence(&server, &op, &options, "bad_id", "toy-first", &mut evidence)
        .await
        .unwrap_err();
    assert!(
        !local
            .error()
            .no_response_allows(op.id, "GET", op.template, &target, &ctx, &clock)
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
    let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
    let generic = failure
        .error()
        .declared_failure_sources(
            StatusCode::NOT_FOUND,
            op.id,
            "GET",
            op.template,
            &target,
            |_| true,
        )
        .unwrap();
    let absence = failure
        .error()
        .absence_sources(
            crate::wire::product::absence::AbsenceRoute::global(op.id, "GET", op.template),
            &["one"],
        )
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
    assert!(local.classified_source().is_none());
    let error = reply
        .classify(op.id, op.success, (true, false, op.retry), false)
        .unwrap_err();
    let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
    assert!(
        error
            .declared_failure_sources(
                StatusCode::FORBIDDEN,
                op.id,
                "GET",
                op.template,
                &target,
                |_| true
            )
            .is_ok()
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
        assert!(error.classified_source().is_none());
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
    let target = url::Url::parse(&format!("{}/items/one", server.origin)).unwrap();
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
                .declared_failure_sources(
                    StatusCode::FORBIDDEN,
                    op.id,
                    "GET",
                    op.template,
                    &target,
                    |_| true,
                )
                .unwrap();
        }
        assert!(decide_with_sources(&evidence, &sources, |_| ()).is_ok());
        assert_eq!(server.requests(), 520);
    })
    .await;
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
    assert!(failure.error().classified_source().is_some());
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
            let target =
                |suffix: &str| url::Url::parse(&format!("{}{suffix}", server.origin)).unwrap();
            let error = failure.error();
            for (status, operation, method, route, url) in [
                (
                    StatusCode::NOT_FOUND,
                    op.id,
                    "GET",
                    op.template,
                    "/items/one?page=2",
                ),
                (
                    StatusCode::FORBIDDEN,
                    "other",
                    "GET",
                    op.template,
                    "/items/one?page=2",
                ),
                (
                    StatusCode::FORBIDDEN,
                    op.id,
                    "POST",
                    op.template,
                    "/items/one?page=2",
                ),
                (
                    StatusCode::FORBIDDEN,
                    op.id,
                    "GET",
                    "other/{}",
                    "/items/one?page=2",
                ),
                (
                    StatusCode::FORBIDDEN,
                    op.id,
                    "GET",
                    op.template,
                    "/items/two?page=2",
                ),
                (
                    StatusCode::FORBIDDEN,
                    op.id,
                    "GET",
                    op.template,
                    "/items/one?page=3",
                ),
            ] {
                assert!(
                    error
                        .declared_failure_sources(
                            status,
                            operation,
                            method,
                            route,
                            &target(url),
                            |_| true
                        )
                        .is_err()
                );
            }
            let url = target("/items/one?page=2");
            assert!(
                error
                    .declared_failure_sources(
                        StatusCode::FORBIDDEN,
                        op.id,
                        "GET",
                        op.template,
                        &url,
                        |_| false
                    )
                    .is_err()
            );
            let sources = error
                .declared_failure_sources(
                    StatusCode::FORBIDDEN,
                    op.id,
                    "GET",
                    op.template,
                    &url,
                    |_| true,
                )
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
                crate::Error::new(ErrorClass::Api).retaining_response_proof(error),
            );
            assert!(public.classified_source().is_none());
            assert!(!format!("{public:?}").contains("toy-later-secret"));
        })
        .await;
    }
}
