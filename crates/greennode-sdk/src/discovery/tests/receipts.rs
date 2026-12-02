use super::*;

struct RefreshSource(std::sync::atomic::AtomicBool);
impl BearerSource for RefreshSource {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, Error>> + Send + 'a>> {
        let refreshed = self.0.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            Ok(BearerToken {
                token: Token::new(
                    Secret::new(if refreshed {
                        "later-bearer"
                    } else {
                        "first-bearer"
                    }),
                    None,
                ),
                obtained_at: None,
                signin_credentials: None,
            })
        })
    }
    fn rejected<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

async fn refuses_project_in_request(place: &str) {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"project-1"},{"projectId":"project-2","region":"other","name":"later-bearer"}]}"#),
        response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    let source = RotatingSource(std::sync::Mutex::new("first-bearer"));
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
        .await
        .unwrap();
    *source.0.lock().unwrap() = "later-bearer";
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.template = "other";
    let headers = [("region", "project-1")];
    let options = Options {
        headers: if place == "header" { &headers } else { &[] },
        ..Options::DEFAULT
    };
    let body = if place == "body" {
        bytes::Bytes::from_static(br#"{"scope":"project-1"}"#)
    } else {
        bytes::Bytes::new()
    };
    let query = [("scope", "project-1")];
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline,
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &options,
        &[],
        if place == "query" { &query } else { &[] },
        operation::RouteAuth::Bearer(&source),
        body,
        &mut Evidence::new(),
    )
    .await;
    let failure = result.err().unwrap();
    assert!(!format!("{failure:?} {}", failure.error()).contains("later-bearer"));
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn discovery_proof_is_checked_when_id_only_occurs_in_a_header() {
    refuses_project_in_request("header").await;
}

#[tokio::test]
async fn discovery_proof_is_checked_when_id_only_occurs_in_a_body() {
    refuses_project_in_request("body").await;
}

#[tokio::test]
async fn discovery_proof_is_checked_when_id_only_occurs_in_query() {
    refuses_project_in_request("query").await;
}

async fn encoded_redirect_refuses(location: &str) {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"project-1"},{"projectId":"other","region":"other","name":"later-bearer"}]}"#),
        Response::Http { status: "302 Found".into(), headers: vec![("Location".into(), location.into()), ("Content-Length".into(), "0".into())], body: Vec::new() },
        response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    let source = RotatingSource(std::sync::Mutex::new("first-bearer"));
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
        .await
        .unwrap();
    *source.0.lock().unwrap() = "later-bearer";
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.id = "test.redirect";
    op.template = "initial";
    op.no_redirect = false;
    op.report_redirect = false;
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline,
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options::DEFAULT,
        &[],
        &[],
        operation::RouteAuth::Bearer(&source),
        bytes::Bytes::new(),
        &mut Evidence::new(),
    )
    .await;
    let failure = result.err().unwrap();
    assert!(!format!("{failure:?} {}", failure.error()).contains("later-bearer"));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn discovery_proof_checks_percent_encoded_redirect_path() {
    encoded_redirect_refuses("/other/project%2D1").await;
}

#[tokio::test]
async fn discovery_proof_checks_percent_encoded_redirect_query() {
    encoded_redirect_refuses("/other?scope=project%2D1").await;
}

#[tokio::test]
async fn discovery_proof_checks_decoded_json_body_string() {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"project\"1"},{"projectId":"other","region":"other","name":"later-bearer"}]}"#),
        response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    let source = RotatingSource(std::sync::Mutex::new("first-bearer"));
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
        .await
        .unwrap();
    *source.0.lock().unwrap() = "later-bearer";
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.template = "other";
    let body = bytes::Bytes::from_static(br#"{"scope":"project\"1"}"#);
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline,
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options::DEFAULT,
        &[],
        &[],
        operation::RouteAuth::Bearer(&source),
        body,
        &mut Evidence::new(),
    )
    .await;
    let failure = result.err().unwrap();
    assert!(!format!("{failure:?} {}", failure.error()).contains("later-bearer"));
    assert_eq!(server.requests(), 1);
}

#[test]
fn discovery_query_matches_form_encoded_space() {
    let budget = crate::wire::product::response::ScanBudget::new(64);
    assert_eq!(
        decoded_url_contains(b"scope=project+1", "project 1", &budget, true),
        Some(true)
    );
}

#[test]
fn discovery_decoding_prechecks_debit_the_work_allowance() {
    let url_budget = crate::wire::product::response::ScanBudget::new(0);
    assert!(url_budget.charge(65_536 - 100));
    assert_eq!(
        decoded_url_contains(&[b'x'; 200], "unrelated", &url_budget, true),
        None
    );
    let body_budget = crate::wire::product::response::ScanBudget::new(0);
    assert!(body_budget.charge(65_536 - 100));
    assert_eq!(json_contains(&[b'x'; 200], "unrelated", &body_budget), None);
}

#[tokio::test]
async fn discovery_preserves_go_case_matching() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"ProjectID":"one"}]}"#,
    )]);
    assert_eq!(
        call(&Discovery::default(), &server, &RequestContext::new().0)
            .await
            .unwrap()
            .id,
        "one"
    );
}

#[tokio::test]
async fn discovery_oversized_not_found_preserves_status() {
    let server = Server::start(vec![response("404 Not Found", &vec![b'x'; (8 << 20) + 1])]);
    let error = call(&Discovery::default(), &server, &RequestContext::new().0)
        .await
        .unwrap_err();
    assert_eq!(
        error.api_error().map(crate::ApiError::code),
        Some("NotFound")
    );
    assert_eq!(error.http_status(), Some(StatusCode::NOT_FOUND));
}

#[tokio::test]
async fn discovery_proof_is_rechecked_after_unauthorized_refresh() {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"project-1"},{"projectId":"project-2","region":"other","name":"later-bearer"}]}"#),
        response("401 Unauthorized", b"{}"), response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    let source = RefreshSource(std::sync::atomic::AtomicBool::new(false));
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
        .await
        .unwrap();
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.template = "other/{}";
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline,
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options::DEFAULT,
        &["project-1"],
        &[],
        operation::RouteAuth::Bearer(&source),
        bytes::Bytes::new(),
        &mut Evidence::new(),
    )
    .await;
    let failure = result.err().unwrap();
    assert!(!format!("{failure:?} {}", failure.error()).contains("later-bearer"));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn discovery_proof_uses_attempt_work_allowance() {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"project-1"}]}"#),
        response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    call(&discovery, &server, &ctx).await.unwrap();
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.template = "other/{}";
    let check = |_: &SentCredentials| {
        let budget = crate::wire::product::response::active_budget().unwrap();
        (budget.spent() == 0).then(|| Box::new(Error::new(ErrorClass::InvalidInput)))
    };
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline: SystemClock.monotonic_now() + Duration::from_secs(60),
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options {
            attempt_check: Some(crate::wire::product::options::AttemptCheck(&check)),
            ..Options::DEFAULT
        },
        &["project-1"],
        &[],
        operation::RouteAuth::Bearer(&Source),
        bytes::Bytes::new(),
        &mut Evidence::new(),
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn write_rechecks_retained_discovery_receipt_once() {
    for recheck in [false, true] {
        let server = Server::start(vec![
            response("200 OK", br#"{"projects":[{"projectId":"project-1"}]}"#),
            response("200 OK", b"{}"),
        ]);
        let discovery = Discovery::default();
        let ctx = RequestContext::new().0;
        let clients = sender::Clients {
            pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
            one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
        };
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
        let mut evidence = Evidence::for_write();
        discovery
            .require_with_evidence(
                Runtime {
                    configured_credentials: None,
                    client: &clients,
                    ctx: &ctx,
                    clock: &SystemClock,
                    deadline,
                    sleeper: &Sleeper,
                    discovery: Some(&discovery),
                    jitter: &mut || 0,
                },
                &base,
                &Source,
                "han-1",
                ProjectRead::Id,
                &mut evidence,
            )
            .await
            .unwrap();
        let before = discovery
            .proof
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get()
            .1
            .checks();
        let mut op = projects_operation();
        op.template = "other/{}";
        op.id = "test.write";
        op.method = Method::POST;
        op.class = Classification::Write;
        let result = operation::execute_raw(
            Runtime {
                configured_credentials: None,
                client: &clients,
                ctx: &ctx,
                clock: &SystemClock,
                deadline,
                sleeper: &Sleeper,
                discovery: Some(&discovery),
                jitter: &mut || 0,
            },
            &base,
            &op,
            &Options {
                recheck_guards: recheck,
                ..Options::DEFAULT
            },
            &["project-1"],
            &[],
            operation::RouteAuth::Bearer(&Source),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await;
        assert!(result.is_ok());
        let after = discovery
            .proof
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get()
            .1
            .checks();
        assert_eq!(after - before, 1);
        assert_eq!(server.requests(), 2);
    }
}

#[tokio::test]
async fn declared_project_sources_deduplicate_only_the_cached_receipt() {
    use crate::wire::product::options::Sources;

    for duplicate in [true, false] {
        let server = Server::start(vec![
            response("200 OK", br#"{"projects":[{"projectId":"project-1"}]}"#),
            response(
                "200 OK",
                if duplicate {
                    b"{}"
                } else {
                    br#"{"projects":[{"projectId":"project-1","name":"later-bearer"}]}"#
                },
            ),
        ]);
        let discovery = Discovery::default();
        let ctx = RequestContext::new().0;
        let clients = sender::Clients {
            pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
            one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
        };
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        let source = RotatingSource(std::sync::Mutex::new("first-bearer"));
        let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
        fn runtime<'a>(
            clients: &'a sender::Clients,
            ctx: &'a RequestContext,
            discovery: &'a Discovery,
            deadline: tokio::time::Instant,
            jitter: &'a mut (dyn FnMut() -> u64 + Send),
        ) -> Runtime<'a> {
            Runtime {
                configured_credentials: None,
                client: clients,
                ctx,
                clock: &SystemClock,
                deadline,
                sleeper: &Sleeper,
                discovery: Some(discovery),
                jitter,
            }
        }
        let mut evidence = Evidence::new();

        discovery
            .require_with_evidence(
                runtime(&clients, &ctx, &discovery, deadline, &mut || 0),
                &base,
                &source,
                "han-1",
                ProjectRead::Id,
                &mut evidence,
            )
            .await
            .unwrap();
        let (_, proof) = discovery.cached_proof().unwrap();
        let mut metadata = None;
        let cached;
        let sources = if duplicate {
            cached = proof.sources(&evidence).unwrap();
            &cached
        } else {
            let selected = discovery
                .require_with_limits(
                    runtime(&clients, &ctx, &discovery, deadline, &mut || 0),
                    &base,
                    &source,
                    "han-1",
                    ProjectRead::GuardedMetadata,
                    &mut evidence,
                    None,
                )
                .await
                .unwrap();
            metadata
                .insert(ProjectMetadata::from_selection(selected).unwrap())
                .sources()
                .unwrap()
        };
        *source.0.lock().unwrap() = "later-bearer";
        let before = proof.checks();
        let mut op = projects_operation();
        op.id = "test.project";
        op.template = "other/{}";
        let result = operation::execute_raw(
            runtime(&clients, &ctx, &discovery, deadline, &mut || 0),
            &base,
            &op,
            &Options {
                sources: Sources::Declared(sources),
                ..Options::DEFAULT
            },
            &["project-1"],
            &[],
            RouteAuth::Bearer(&source),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await;
        assert_eq!(server.requests(), 2);
        assert_eq!(proof.checks() - before, 1);
        assert_eq!(result.is_ok(), duplicate);
        if let Err(failure) = result {
            assert!(!format!("{failure:?}").contains("later-bearer"));
        }
    }
}

#[tokio::test]
async fn long_discovered_id_is_shared_during_short_request_admission() {
    let id = "x".repeat(100_000);
    let body = format!(r#"{{"projects":[{{"projectId":"{id}"}}]}}"#);
    let server = Server::start(vec![
        response("200 OK", body.as_bytes()),
        response("200 OK", b"{}"),
    ]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    call(&discovery, &server, &ctx).await.unwrap();
    {
        let cache = discovery.proof.read().unwrap();
        let (cached_id, _) = cache.as_ref().unwrap().get();
        let copied_handle = cached_id.clone();
        assert_eq!(cached_id.as_ptr(), copied_handle.as_ptr());
    }
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let mut op = projects_operation();
    op.id = "test.short";
    op.template = "short";
    let result = operation::execute_raw(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline: SystemClock.monotonic_now() + Duration::from_secs(60),
            sleeper: &Sleeper,
            discovery: Some(&discovery),
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options::DEFAULT,
        &[],
        &[],
        operation::RouteAuth::Bearer(&Source),
        bytes::Bytes::new(),
        &mut Evidence::new(),
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 2);
}

#[test]
fn a_long_discovered_id_does_not_exhaust_short_request_screening() {
    let budget = crate::wire::product::response::ScanBudget::new(5);
    assert_eq!(
        contains_id(b"short", &"x".repeat(100_000), &budget),
        Some(false)
    );
}

#[tokio::test]
async fn discovery_accepts_ids_with_underscores() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"project_1"}]}"#,
    )]);
    let discovery = Discovery::default();
    let ctx = RequestContext::new().0;
    assert_eq!(
        call(&discovery, &server, &ctx).await.unwrap().id,
        "project_1"
    );
    assert_eq!(
        call(&discovery, &server, &ctx).await.unwrap().id,
        "project_1"
    );
}
