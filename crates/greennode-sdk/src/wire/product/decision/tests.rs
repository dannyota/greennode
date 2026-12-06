use super::exchange::Verified;
use super::*;
use crate::testing::{Product, Response, Server, with_write_loopback};
use crate::wire::product::operation::Output;
use crate::wire::product::{
    DiscoveryDocument,
    absence::AbsenceRoute,
    operation::{Operation, Reflection, RouteAuth},
    redirect::{Classification, Retry},
    retry,
};
use crate::wire::product::{evidence::Evidence, exit, guard::SourceSet};
use crate::{ConfigOptions, CredentialsProvider, ErrorClass, Failure, Token, WriteDispatch};
use crate::{RequestContext, Secret, config::Session};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::{future::Future, pin::Pin};

const VOLUME: Route = Route {
    operation: "volume.GetVolume",
    method: http::Method::GET,
    template: "v2/{}/volumes/{}",
    product: "vserver",
    probe_project: true,
    recovery: true,
};

const SERVER: Route = Route {
    operation: "compute.GetServer",
    method: http::Method::GET,
    template: "v2/{}/servers/{}",
    product: "vserver",
    probe_project: true,
    recovery: true,
};

const VOLUME_ABSENCE: AbsenceRoute =
    AbsenceRoute::in_project("volume.GetVolume", "GET", "v2/{}/volumes/{}");

#[derive(Default)]
struct Rotating {
    turn: AtomicUsize,
    calls: AtomicUsize,
    invalidations: AtomicUsize,
}

impl Rotating {
    fn rotate(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
    }
}

impl CredentialsProvider for Rotating {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let generation =
                self.turn.load(Ordering::SeqCst) + self.invalidations.load(Ordering::SeqCst);
            Ok(Token::new(Secret::new(format!("toy-{generation}")), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async move {
            self.invalidations.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

struct Fixture {
    server: Server,
    config: crate::Config,
}

fn http(status: &str, headers: Vec<(String, String)>, body: &str) -> Response {
    let mut headers = headers;
    headers.push(("Content-Length".into(), body.len().to_string()));
    Response::Http {
        status: status.into(),
        headers,
        body: body.as_bytes().to_vec(),
    }
}

fn ok(body: &str) -> Response {
    http("200 OK", Vec::new(), body)
}

fn caller(user: &str) -> Response {
    ok(&format!(
        r#"{{"userId":"{user}","accountId":1,"userType":"iam-user"}}"#
    ))
}

fn projects() -> Response {
    ok(r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#)
}

fn fixture(
    replies: Vec<Response>,
    provider: Option<Arc<dyn CredentialsProvider>>,
    configured: bool,
) -> Fixture {
    let server = Server::start(replies);
    let options = ConfigOptions::default().with_region("hcm-3".into());
    let options = if configured {
        options.with_project_id("project-1".into())
    } else {
        options
    };
    let options = match provider {
        Some(provider) => options.with_credentials_provider(provider),
        None => options.with_static_token(Secret::new("toy-bearer")),
    };
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let options = with_write_loopback(Product::Vserver, options, &server);
    let config = crate::Config::new(options).unwrap();
    Fixture { server, config }
}

fn paths(server: &Server) -> Vec<String> {
    server
        .heads()
        .iter()
        .map(|head| {
            String::from_utf8_lossy(head)
                .lines()
                .next()
                .and_then(|line| line.split(' ').nth(1))
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

fn authorizations(server: &Server) -> Vec<String> {
    server
        .heads()
        .iter()
        .map(|head| {
            String::from_utf8_lossy(head)
                .lines()
                .find(|line| crate::go_text::go_lower(line).starts_with("authorization:"))
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

fn resource_operation(route: &Route) -> Operation {
    Operation {
        id: route.operation,
        template: route.template,
        method: route.method.clone(),
        class: Classification::Read,
        retry: if route.recovery {
            Retry::Repeatable
        } else {
            Retry::Once
        },
        success: &[http::StatusCode::OK],
        cap: 1 << 20,
        allow_recovery: route.recovery,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: Reflection::Refuse,
        no_redirect: matches!(
            route.operation,
            "compute.GetServer" | "project.ListProjects"
        ),
        report_redirect: matches!(
            route.operation,
            "compute.GetServer" | "project.ListProjects"
        ),
        retry_config: retry::Config::default(),
    }
}

async fn resource(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    verified: &Verified<'_>,
    id: &str,
) -> Result<http::StatusCode, Box<Error>> {
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    let base = session.endpoints().vserver.as_ref().unwrap();
    operation::execute_raw(
        runtime,
        base,
        &resource_operation(verified.route()),
        &verified.options(),
        &["project-1", id],
        &[],
        RouteAuth::Bearer(verified.source()),
        bytes::Bytes::new(),
        evidence,
    )
    .await
    .map_err(|failure| Box::new(failure.into_parts().0))
    .and_then(|response| {
        match DiscoveryDocument::decode_response(&resource_operation(verified.route()), &response) {
            Ok(_) => {
                response.record_projection(&());
                Ok(response.status)
            }
            Err(error) => {
                response.discard_flow();
                Err(error)
            }
        }
    })
}

async fn pass(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    (route, project): (Route, Option<&str>),
    id: &str,
) -> Result<(http::StatusCode, SourceSet), Box<Error>> {
    let prerequisites = SourceSet::default();
    let exchange = Exchange::new(session, ctx, route, project, &prerequisites)?;
    loop {
        let attempt = async {
            let verified = exchange.verify(evidence).await?;
            let status = resource(session, ctx, evidence, &verified, id).await?;
            Ok::<_, Box<Error>>((status, verified.sources().clone()))
        }
        .await;
        match attempt {
            Ok(done) => return Ok(done),
            Err(error) => {
                if !exchange.restart() {
                    return Err(error);
                }
            }
        }
    }
}

mod findings;
mod probe_status;
mod resolved_project;
mod revocation;

#[tokio::test]
async fn probes_and_resource_use_one_selected_bearer() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![caller("user-1"), projects(), ok("{}")],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange =
            Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        provider.rotate();
        resource(session, &ctx, &mut evidence, &verified, "vol-1")
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    })
    .await;
    assert_eq!(
        paths(&fx.server),
        [
            "/accounts-api/v1/auth/userinfo",
            "/v1/projects",
            "/v2/project-1/volumes/vol-1"
        ]
    );
    let sent = authorizations(&fx.server);
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|value| !value.is_empty() && *value == sent[0])
    );
}

#[tokio::test]
async fn identity_cache_is_keyed_by_route_bearer_and_project() {
    let provider = Arc::new(Rotating::default());
    let mut replies = vec![caller("user-1"), projects(), ok("{}"), ok("{}")];
    for _ in 0..3 {
        replies.extend([caller("user-1"), projects(), ok("{}")]);
    }
    let fx = fixture(replies, Some(provider.clone()), false);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        pass(session, &ctx, &mut evidence, (VOLUME, None), "vol-1")
            .await
            .unwrap();
        assert_eq!(fx.server.requests(), 3);
        pass(session, &ctx, &mut evidence, (VOLUME, None), "vol-2")
            .await
            .unwrap();
        assert_eq!(fx.server.requests(), 4);
        pass(session, &ctx, &mut evidence, (SERVER, None), "vol-1")
            .await
            .unwrap();
        assert_eq!(fx.server.requests(), 7);
        pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
        assert_eq!(fx.server.requests(), 10);
        provider.rotate();
        pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
        assert_eq!(fx.server.requests(), 13);
    })
    .await;
}

#[tokio::test]
async fn failures_are_not_cached() {
    let fx = fixture(
        vec![
            http("403 Forbidden", Vec::new(), "{}"),
            caller("user-1"),
            projects(),
            ok("{}"),
        ],
        None,
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let denied = pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap_err();
        assert!(denied.has_class(ErrorClass::PermissionDenied));
        assert_eq!(fx.server.requests(), 1);
        pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
        assert_eq!(fx.server.requests(), 4);
    })
    .await;
}

#[tokio::test]
async fn separate_operations_share_no_identity() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            ok("{}"),
            caller("user-2"),
            projects(),
            ok("{}"),
        ],
        None,
        true,
    );
    for _ in 0..2 {
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            pass(
                fx.config.session(),
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1",
            )
            .await
            .unwrap();
        })
        .await;
    }
    assert_eq!(fx.server.requests(), 6);
}

fn invalid_caller_replies() -> Vec<Response> {
    vec![
        http("404 Not Found", Vec::new(), "{}"),
        http("403 Forbidden", Vec::new(), "{}"),
        http(
            "302 Found",
            vec![("Location".into(), "https://localhost/elsewhere".into())],
            "",
        ),
        ok("not json"),
        ok(r#"{"userId":" ","accountId":1,"userType":"iam-user"}"#),
        ok(r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#),
        ok(r#"{"userId":"user-1","accountId":1,"userType":"other"}"#),
        http("500 Internal Server Error", Vec::new(), "{}"),
    ]
}

#[tokio::test]
async fn invalid_probe_replies_stop_before_anything_else_is_sent() {
    for (index, reply) in invalid_caller_replies().into_iter().enumerate() {
        let fx = fixture(vec![reply, projects(), ok("{}")], None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let result = pass(
                fx.config.session(),
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1",
            )
            .await;
            let error = result.unwrap_err();
            assert_eq!(error.has_class(ErrorClass::PermissionDenied), index == 1);
        })
        .await;
        assert_eq!(fx.server.requests(), 1);
    }
}

#[tokio::test]
async fn a_failed_project_probe_sends_no_resource_read() {
    let fx = fixture(
        vec![
            caller("user-1"),
            ok(r#"{"projects":[{"projectId":"project-2","region":"hcm-3"}]}"#),
            ok("{}"),
        ],
        None,
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let result = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await;
        assert!(result.is_err());
    })
    .await;
    assert_eq!(fx.server.requests(), 2);
}

#[tokio::test]
async fn a_cancelled_context_sends_nothing() {
    let fx = fixture(vec![caller("user-1"), projects(), ok("{}")], None, true);
    exit::scope(async {
        let (ctx, cancel) = RequestContext::new();
        cancel.cancel();
        let mut evidence = Evidence::new();
        let result = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await;
        assert!(result.is_err());
    })
    .await;
    assert_eq!(fx.server.requests(), 0);
}

#[tokio::test]
async fn an_unscoped_caller_is_refused() {
    let fx = fixture(vec![caller("user-1")], None, true);
    let (ctx, _) = RequestContext::new();
    let prerequisites = SourceSet::default();
    assert!(
        Exchange::new(
            fx.config.session(),
            &ctx,
            VOLUME,
            Some("project-1"),
            &prerequisites
        )
        .is_err()
    );
    assert_eq!(fx.server.requests(), 0);
}

#[tokio::test]
async fn absence_carries_the_identity_sources() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http(
                "404 Not Found",
                Vec::new(),
                r#"{"message":"The volume vol-1 was not found in the requested project inventory"}"#,
            ),
        ],
        None,
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange =
            Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let error = resource(session, &ctx, &mut evidence, &verified, "vol-1")
            .await
            .unwrap_err();
        let absence = error
            .message_id_absence_sources(VOLUME_ABSENCE, &["vol-1"])
            .unwrap()
            .expect("expected missing volume proof");
        let origin = &fx.server.origin;
        let has = |sources: &SourceSet, operation: &str, route: &str, path: &str| {
            let url = url::Url::parse(&format!("{origin}{path}")).unwrap();
            sources.receipts().any(|receipt| {
                receipt
                    .request()
                    .is_some_and(|request| request.matches_target(operation, "GET", route, &url))
            })
        };
        let caller = (
            "iam.GetCallerIdentity",
            "accounts-api/v1/auth/userinfo",
            "/accounts-api/v1/auth/userinfo",
        );
        let projects = ("project.ListProjects", "v1/projects", "/v1/projects");
        let volume = (
            "volume.GetVolume",
            "v2/{}/volumes/{}",
            "/v2/project-1/volumes/vol-1",
        );
        let union = verified.joined(&absence);
        for (operation, route, path) in [caller, projects] {
            assert!(has(verified.sources(), operation, route, path));
            assert!(has(&union, operation, route, path));
        }
        assert!(has(&absence, volume.0, volume.1, volume.2));
        assert!(!has(verified.sources(), volume.0, volume.1, volume.2));
        assert!(has(&union, volume.0, volume.1, volume.2));
        crate::wire::product::guard::decide_with_sources(&evidence, &union, |_| ()).unwrap();
    })
    .await;
}

#[tokio::test]
async fn an_identity_reply_alone_proves_no_absence() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http("404 Not Found", Vec::new(), r#"{"message":"unrelated"}"#),
        ],
        None,
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange =
            Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let error = resource(session, &ctx, &mut evidence, &verified, "vol-1")
            .await
            .unwrap_err();
        assert!(
            error
                .message_id_absence_sources(VOLUME_ABSENCE, &["vol-1"])
                .unwrap()
                .is_none()
        );
        assert!(verified.sources().receipts().count() >= 2);
    })
    .await;
}

#[tokio::test]
async fn identity_sources_exclude_the_prerequisites() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http(
                "404 Not Found",
                Vec::new(),
                r#"{"message":"The volume vol-1 was not found in the requested project inventory"}"#,
            ),
            caller("user-1"),
            projects(),
        ],
        None,
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let empty = SourceSet::default();
        let exchange = Exchange::new(session, &ctx, VOLUME, Some("project-1"), &empty).unwrap();
        let first = exchange.verify(&mut evidence).await.unwrap();
        let error = resource(session, &ctx, &mut evidence, &first, "vol-1")
            .await
            .unwrap_err();
        let absence = error
            .message_id_absence_sources(VOLUME_ABSENCE, &["vol-1"])
            .unwrap()
            .expect("expected missing volume proof");
        assert_eq!(absence.receipts().count(), 1);
        assert_eq!(first.identity_sources().receipts().count(), 2);
        assert_eq!(first.sources().receipts().count(), 2);
        for route in [SERVER, VOLUME] {
            let exchange =
                Exchange::new(session, &ctx, route, Some("project-1"), &absence).unwrap();
            let verified = exchange.verify(&mut evidence).await.unwrap();
            assert_eq!(verified.identity_sources().receipts().count(), 2);
            assert_eq!(verified.sources().receipts().count(), 3);
            assert!(
                verified
                    .identity_sources()
                    .receipts()
                    .all(|receipt| !absence.contains(receipt))
            );
        }
        assert_eq!(fx.server.requests(), 5);
    })
    .await;
}
