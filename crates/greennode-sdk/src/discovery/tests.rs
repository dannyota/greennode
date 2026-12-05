mod locked_selection;

use super::*;
use crate::wire::{
    connection::{HeadLimit, OneSendClient, PooledClient, Trust},
    product::sender::{self, BearerToken},
    test_server::{Response, Server},
};
use crate::{Clock, RequestContext, Secret, SystemClock, Token};
use std::{future::Future, pin::Pin, time::Duration};

struct Source;
impl BearerSource for Source {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, Error>> + Send + 'a>> {
        Box::pin(async {
            Ok(BearerToken {
                token: Token::new(Secret::new("toy-token"), None),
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
        Box::pin(async { Ok(()) })
    }
}
struct RotatingSource(std::sync::Mutex<&'static str>);
impl BearerSource for RotatingSource {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, Error>> + Send + 'a>> {
        let value = *self.0.lock().unwrap();
        Box::pin(async move {
            Ok(BearerToken {
                token: Token::new(Secret::new(value), None),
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
        Box::pin(async { Ok(()) })
    }
}
struct Sleeper;
impl sender::Sleeper for Sleeper {
    fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}
fn response(status: &str, body: &[u8]) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.to_vec(),
    }
}
async fn call(
    discovery: &Discovery,
    server: &Server,
    ctx: &RequestContext,
) -> Result<Project, Box<Error>> {
    call_at(
        discovery,
        server,
        ctx,
        &SystemClock,
        SystemClock.monotonic_now() + Duration::from_secs(60),
    )
    .await
}

async fn call_at(
    discovery: &Discovery,
    server: &Server,
    ctx: &RequestContext,
    clock: &dyn Clock,
    deadline: tokio::time::Instant,
) -> Result<Project, Box<Error>> {
    call_at_source(discovery, server, ctx, clock, deadline, &Source).await
}

async fn call_at_source(
    discovery: &Discovery,
    server: &Server,
    ctx: &RequestContext,
    clock: &dyn Clock,
    deadline: tokio::time::Instant,
    source: &dyn BearerSource,
) -> Result<Project, Box<Error>> {
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    discovery
        .require(
            Runtime {
                configured_credentials: None,
                client: &clients,
                ctx,
                clock,
                deadline,
                sleeper: &Sleeper,
                discovery: None,
                jitter: &mut || 0,
            },
            &base,
            source,
            "han-1",
            ProjectRead::Id,
        )
        .await
}

#[tokio::test]
async fn discovery_rejects_malformed_json_errors_and_screens_complete_identifier_fields() {
    let source = RotatingSource(std::sync::Mutex::new("jkl"));
    for status in ["401 Unauthorized", "503 Service Unavailable"] {
        for body in [
            br#"  {"projectId":"ordinary-id""#.as_slice(),
            br#"[{"projectId":"ordinary-id"}"#,
            br#""unterminated"#,
            b"\xef\xbb\xbf {\"projectId\":\"ordinary-id\"",
            br#"{"projectId":"pre6A6B6Cpost"}"#,
            br#"1 {"projectId":"pre6A6B6Cpost"}"#,
            b"\xef\xbb\xbf 1 {\"projectId\":\"pre6A6B6Cpost\"}",
            b"true{bad",
            b"1 {} unavailable",
        ] {
            let server = Server::start(vec![
                response(status, body),
                response("200 OK", br#"{"projects":[{"projectId":"one"}]}"#),
            ]);
            let result = call_at_source(
                &Discovery::default(),
                &server,
                &RequestContext::new().0,
                &SystemClock,
                SystemClock.monotonic_now() + Duration::from_secs(60),
                &source,
            )
            .await;
            let Err(error) = result else {
                panic!("discovery retried an unsafe error response");
            };
            assert_eq!(
                error.api_error().map(crate::ApiError::code),
                Some("InvalidResponse")
            );
            assert_eq!(server.requests(), 1);
        }
    }
}

#[tokio::test]
async fn discovery_recovers_from_clean_error_bodies() {
    for status in ["401 Unauthorized", "503 Service Unavailable"] {
        for body in [
            b"token expired".as_slice(),
            b"<html>Try again</html>",
            br#"1 {"projectId":"ordinary-id"}"#,
            b"503 Service Unavailable",
        ] {
            let server = Server::start(vec![
                response(status, body),
                response("200 OK", br#"{"projects":[{"projectId":"one"}]}"#),
            ]);
            let project = call(&Discovery::default(), &server, &RequestContext::new().0)
                .await
                .unwrap();
            assert_eq!(project.id, "one");
            assert_eq!(server.requests(), 2);
        }
    }
}

#[tokio::test]
async fn discovery_a_nonaccepted_201_uses_the_ordinary_status_diagnostic() {
    let server = Server::start(vec![response("201 Created", b"unaccepted response")]);
    let error = call(&Discovery::default(), &server, &RequestContext::new().0)
        .await
        .unwrap_err();
    let api = error.api_error().unwrap();
    assert_eq!(api.status(), Some(201));
    assert_eq!(api.message(), "Created");
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn paced_discovery_rejects_plain_text_on_a_nonaccepted_201() {
    let server = Server::start(vec![response("201 Created", b"unaccepted response")]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let (ctx, _) = RequestContext::new();
    let mut limit = NoLimit(Pacing::new(Duration::ZERO));
    let Err(error) = read_projects_with_evidence(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &SystemClock,
            deadline: SystemClock.monotonic_now() + Duration::from_secs(60),
            sleeper: &Sleeper,
            discovery: None,
            jitter: &mut || 0,
        },
        &base,
        &Source,
        "han-1",
        &mut Evidence::new(),
        (Some(&mut limit), None),
        (false, false),
    )
    .await
    else {
        panic!("expected discovery refusal");
    };
    let api = error.api_error().unwrap();
    assert_eq!(api.status(), Some(201));
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn discovery_adds_bearer_to_caller_evidence() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"}]}"#,
    )]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let (ctx, _) = RequestContext::new();
    let mut evidence = Evidence::new();
    Discovery::default()
        .require_with_evidence(
            Runtime {
                configured_credentials: None,
                client: &clients,
                ctx: &ctx,
                clock: &SystemClock,
                deadline: SystemClock.monotonic_now() + Duration::from_secs(60),
                sleeper: &Sleeper,
                discovery: None,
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
    assert!(evidence.output_reflects(&serde_json::json!("toy-token")));
}

#[tokio::test]
async fn discovery_receipt_survives_selection_and_cache() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"},{"projectId":"two","region":"other","name":"later-bearer"}]}"#,
    )]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let (ctx, _) = RequestContext::new();
    let discovery = Discovery::default();
    for _ in 0..2 {
        let mut evidence = Evidence::new();
        discovery
            .require_with_evidence(
                Runtime {
                    configured_credentials: None,
                    client: &clients,
                    ctx: &ctx,
                    clock: &SystemClock,
                    deadline: SystemClock.monotonic_now() + Duration::from_secs(60),
                    sleeper: &Sleeper,
                    discovery: None,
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
        evidence.add_bearer(&Secret::new("later-bearer"));
        let sources = discovery.project_sources(&evidence).unwrap().unwrap();
        let error = crate::wire::product::guard::decide_with_sources(&evidence, &sources, |_| ())
            .unwrap_err();
        assert!(!format!("{error:?} {error}").contains("later-bearer"));
    }
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn short_base64url_credential_cannot_be_cached_as_project_id() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"prefixYT9iY2Qsuffix"}]}"#,
    )]);
    let discovery = Discovery::default();
    let source = RotatingSource(std::sync::Mutex::new("a?bcd"));
    let (ctx, _) = RequestContext::new();
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    assert!(
        call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
            .await
            .is_err()
    );
    assert!(
        discovery
            .project_id_context(&ctx, &SystemClock)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn credential_project_id_is_not_cached_after_rotation() {
    let server = Server::start(vec![
        response("200 OK", br#"{"projects":[{"projectId":"toy%2Dtoken"}]}"#),
        response("200 OK", br#"{"projects":[{"projectId":"safe-project"}]}"#),
    ]);
    let discovery = Discovery::default();
    let (ctx, _) = RequestContext::new();
    let source = RotatingSource(std::sync::Mutex::new("toy-token"));
    let deadline = SystemClock.monotonic_now() + Duration::from_secs(60);
    assert!(
        call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
            .await
            .is_err()
    );
    assert!(
        discovery
            .project_id_context(&ctx, &SystemClock)
            .await
            .unwrap()
            .is_none()
    );
    *source.0.lock().unwrap() = "new-token";
    assert_eq!(
        call_at_source(&discovery, &server, &ctx, &SystemClock, deadline, &source)
            .await
            .unwrap()
            .id,
        "safe-project"
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn selected_and_cached() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"}]}"#,
    )]);
    let discovery = Discovery::default();
    let (ctx, _) = RequestContext::new();
    assert_eq!(call(&discovery, &server, &ctx).await.unwrap().id, "one");
    assert_eq!(
        call(&discovery, &server, &ctx).await.unwrap().region,
        "han-1"
    );
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /v1/projects "));
}

#[tokio::test]
async fn no_match_and_multiple_matches() {
    for (body, class) in [
        (
            br#"{"projects":[]}"#.as_slice(),
            ErrorClass::ProjectNotFound,
        ),
        (
            br#"{"projects":[{"projectId":"one"},{"projectId":"two"}]}"#,
            ErrorClass::ProjectAmbiguous,
        ),
    ] {
        let server = Server::start(vec![response("200 OK", body)]);
        let (ctx, _) = RequestContext::new();
        assert_eq!(
            call(&Discovery::default(), &server, &ctx)
                .await
                .unwrap_err()
                .class(),
            class
        );
    }
}

#[tokio::test]
async fn supplied_id_bypasses_request() {
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    assert_eq!(
        call(
            &Discovery::new(Some("given".into()), "han-1"),
            &server,
            &ctx
        )
        .await
        .unwrap()
        .id,
        "given"
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn concurrent_calls_share_read() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"}]}"#,
    )]);
    let discovery = Discovery::default();
    let (a, _) = RequestContext::new();
    let (b, _) = RequestContext::new();
    let (first, second) =
        tokio::join!(call(&discovery, &server, &a), call(&discovery, &server, &b));
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn canceled_waiter_does_not_stop_holder() {
    let (started, ready) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![Response::StallBeforeHead(started)]);
    let discovery = Discovery::default();
    let (holder, holder_cancel) = RequestContext::new();
    let (waiter, cancel) = RequestContext::new();
    let holder_future = call(&discovery, &server, &holder);
    tokio::pin!(holder_future);
    tokio::select! { _ = &mut holder_future => panic!("holder finished early"), _ = ready => {} }
    let waiter_future = call(&discovery, &server, &waiter);
    tokio::pin!(waiter_future);
    tokio::select! { _ = &mut waiter_future => panic!("waiter finished early"), _ = tokio::task::yield_now() => {} }
    cancel.cancel();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(60), waiter_future)
            .await
            .expect("waiter did not cancel")
            .unwrap_err()
            .class(),
        ErrorClass::Cancelled
    );
    assert_eq!(server.requests(), 1);
    tokio::select! { _ = &mut holder_future => panic!("holder stopped after waiter cancellation"), _ = tokio::task::yield_now() => {} }
    holder_cancel.cancel();
    assert_eq!(
        holder_future.await.unwrap_err().class(),
        ErrorClass::Cancelled
    );
}

#[tokio::test]
async fn canceled_holder_allows_waiter_to_take_over() {
    let (started, ready) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![
        Response::StallBeforeHead(started),
        response("200 OK", br#"{"projects":[{"projectId":"two"}]}"#),
    ]);
    let discovery = Discovery::default();
    let (holder, cancel) = RequestContext::new();
    let (waiter, _) = RequestContext::new();
    let holder_future = call(&discovery, &server, &holder);
    tokio::pin!(holder_future);
    tokio::select! { _ = &mut holder_future => panic!("holder finished early"), _ = ready => {} }
    let waiter_future = call(&discovery, &server, &waiter);
    tokio::pin!(waiter_future);
    tokio::select! { _ = &mut waiter_future => panic!("waiter finished early"), _ = tokio::task::yield_now() => {} }
    cancel.cancel();
    let (first, second) = tokio::join!(&mut holder_future, &mut waiter_future);
    assert_eq!(first.unwrap_err().class(), ErrorClass::Cancelled);
    assert_eq!(second.unwrap().id, "two");
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn runtime_deadline_expires_while_waiting_for_gate() {
    let server = Server::start(vec![]);
    let discovery = Discovery::default();
    let guard = discovery.selected.lock().await;
    let (ctx, _) = RequestContext::new();
    let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let deadline = clock.monotonic_now() + Duration::from_secs(1);
    let future = call_at(&discovery, &server, &ctx, &clock, deadline);
    tokio::pin!(future);
    tokio::select! { _ = &mut future => panic!("waiter finished early"), _ = tokio::task::yield_now() => {} }
    clock.advance(Duration::from_secs(1));
    let result = tokio::time::timeout(Duration::from_secs(60), future).await;
    assert!(result.is_ok(), "waiter did not honor deadline");
    assert_eq!(
        result.unwrap().unwrap_err().class(),
        ErrorClass::DeadlineExceeded
    );
    drop(guard);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn runtime_deadline_crossed_before_publish_leaves_cache_empty() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"}]}"#,
    )]);
    let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let deadline = clock.monotonic_now() + Duration::from_secs(1);
    let advanced = clock.clone();
    let discovery = Discovery {
        selected: Mutex::new(None),
        published: std::sync::RwLock::new(None),
        proof: std::sync::RwLock::new(None),
        configured: false,
        before_publish: Some(Box::new(move || advanced.advance(Duration::from_secs(1)))),
    };
    let (ctx, _) = RequestContext::new();
    let result = call_at(&discovery, &server, &ctx, &clock, deadline).await;
    assert_eq!(result.unwrap_err().class(), ErrorClass::DeadlineExceeded);
    assert!(discovery.selected.lock().await.is_none());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn failed_read_is_not_cached() {
    let server = Server::start(vec![
        response("403 Forbidden", b"{}"),
        response("200 OK", br#"{"projects":[{"projectId":"two"}]}"#),
    ]);
    let discovery = Discovery::default();
    let (ctx, _) = RequestContext::new();
    assert!(call(&discovery, &server, &ctx).await.is_err());
    assert_eq!(call(&discovery, &server, &ctx).await.unwrap().id, "two");
    assert_eq!(server.requests(), 2);
}

struct NoLimit(Pacing);
impl InventoryLimits for NoLimit {
    fn reserve(&mut self) -> Result<(), Box<Error>> {
        Ok(())
    }
    fn check_bytes(&self, _: usize) -> Result<(), Box<Error>> {
        Ok(())
    }
    fn account(&mut self, _: usize, _: usize) -> Result<(), Box<Error>> {
        Ok(())
    }
    fn pacing(&self) -> &Pacing {
        &self.0
    }
}

#[tokio::test]
async fn discovery_plain_text_404_keeps_http_refusal() {
    let server = Server::start(vec![response("404 Not Found", b"404 Not Found")]);
    let error = call(&Discovery::default(), &server, &RequestContext::new().0)
        .await
        .unwrap_err();
    let api = error.api_error().unwrap();
    assert_eq!(api.code(), "NotFound");
    assert_eq!(api.status(), Some(404));
    assert_eq!(server.requests(), 1);
}

mod receipts;

#[tokio::test]
async fn a_held_metadata_lock_does_not_hide_the_session_project() {
    let configured = Discovery::new(Some("proj-1".into()), "hcm-3");
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projects":[{"projectId":"one"}]}"#,
    )]);
    let discovered = Discovery::default();
    let (ctx, _) = RequestContext::new();
    assert_eq!(call(&discovered, &server, &ctx).await.unwrap().id, "one");
    for (discovery, project) in [(&configured, "proj-1"), (&discovered, "one")] {
        let held = discovery.selected.lock().await;
        assert!(leads_with_session_project(
            Some(discovery),
            &[project, "item-1"]
        ));
        assert!(!leads_with_session_project(
            Some(discovery),
            &["other", "item-1"]
        ));
        drop(held);
    }
    assert!(!leads_with_session_project(None, &["proj-1", "item-1"]));
}
