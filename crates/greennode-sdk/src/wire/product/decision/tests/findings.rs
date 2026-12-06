use super::*;
use crate::wire::product::{operation::RouteAuth, options::Options};
use http::{Method, StatusCode};

const ONCE: Route = Route {
    operation: "volume.GetVolume",
    method: Method::GET,
    template: "v2/{}/volumes/{}",
    product: "vserver",
    probe_project: true,
    recovery: false,
};

fn code(error: &Error) -> Option<&str> {
    error.api_error().map(crate::ApiError::code)
}

async fn send(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    verified: &Verified<'_>,
    (operation, ids): (&Operation, &[&str]),
) -> Result<StatusCode, Box<Error>> {
    send_with(session, ctx, evidence, verified, (operation, ids, &[])).await
}

async fn send_with(
    session: &Session,
    ctx: &RequestContext,
    evidence: &mut Evidence,
    verified: &Verified<'_>,
    (operation, ids, query): (&Operation, &[&str], &[(&str, &str)]),
) -> Result<StatusCode, Box<Error>> {
    let mut jitter = || session.retry_jitter();
    let runtime = session.runtime(ctx, &mut jitter)?;
    let base = session.endpoints().vserver.as_ref().unwrap();
    operation::execute_raw(
        runtime,
        base,
        operation,
        &verified.options(),
        ids,
        query,
        RouteAuth::Bearer(verified.source()),
        bytes::Bytes::new(),
        evidence,
    )
    .await
    .map(|response| response.status)
    .map_err(|failure| Box::new(failure.into_parts().0))
}

type Mutation = fn(&mut Operation, &mut [&'static str; 2]);

const MUTATIONS: [(&str, Mutation); 5] = [
    ("operation", |op, _| op.id = "test.GetVolume"),
    ("template", |op, _| op.template = "v2/{}/snapshots/{}"),
    ("method", |op, _| op.method = Method::PUT),
    ("project", |_, ids| ids[0] = "project-2"),
    ("recovery", |op, _| {
        op.retry = Retry::Once;
        op.allow_recovery = false;
    }),
];

#[tokio::test]
async fn a_resource_that_departs_from_the_route_sends_nothing() {
    for (name, mutate) in MUTATIONS {
        let fx = fixture(vec![caller("user-1"), projects(), ok("{}")], None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let session = fx.config.session();
            let prerequisites = SourceSet::default();
            let exchange =
                Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites).unwrap();
            let verified = exchange.verify(&mut evidence).await.unwrap();
            let mut operation = resource_operation(verified.route());
            let mut ids = ["project-1", "vol-1"];
            mutate(&mut operation, &mut ids);
            let error = send(session, &ctx, &mut evidence, &verified, (&operation, &ids))
                .await
                .unwrap_err();
            assert_eq!(code(&error), Some("InvalidResponse"), "{name}");
            assert_eq!(fx.server.requests(), 2, "{name}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_resource_on_another_product_sends_nothing() {
    let fx = fixture(vec![caller("user-1"), projects(), ok("{}")], None, true);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let route = Route {
            product: "vlb",
            ..VOLUME
        };
        let exchange =
            Exchange::new(session, &ctx, route, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let operation = resource_operation(verified.route());
        let error = send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert_eq!(fx.server.requests(), 2);
    })
    .await;
}

#[tokio::test]
async fn a_resolved_project_binds_the_resource_path() {
    let fx = fixture(vec![caller("user-1"), projects(), ok("{}")], None, false);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange = Exchange::new(session, &ctx, VOLUME, None, &prerequisites)
            .unwrap()
            .resolving_project();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let operation = resource_operation(verified.route());
        let error = send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-2", "vol-1"]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert_eq!(fx.server.requests(), 2);
        send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await
        .unwrap();
        assert_eq!(fx.server.requests(), 3);
    })
    .await;
}

#[tokio::test]
async fn a_resource_that_cannot_replay_is_not_restarted_after_a_401() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http("401 Unauthorized", Vec::new(), "{}"),
        ],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let error = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (ONCE, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap_err();
        assert!(error.has_class(ErrorClass::Auth));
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
}

#[tokio::test]
async fn a_probe_401_recovers_before_a_non_replayable_resource_is_sent() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            http("401 Unauthorized", Vec::new(), "{}"),
            caller("user-1"),
            projects(),
            ok("{}"),
        ],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (ONCE, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
    })
    .await;
    assert_eq!(
        paths(&fx.server),
        [
            "/accounts-api/v1/auth/userinfo",
            "/accounts-api/v1/auth/userinfo",
            "/v1/projects",
            "/v2/project-1/volumes/vol-1"
        ]
    );
}

#[tokio::test]
async fn one_recovery_covers_probes_and_resource_together() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            http("401 Unauthorized", Vec::new(), "{}"),
            caller("user-1"),
            projects(),
            http("401 Unauthorized", Vec::new(), "{}"),
        ],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let error = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap_err();
        assert!(error.has_class(ErrorClass::Auth));
    })
    .await;
    assert_eq!(fx.server.requests(), 4);
}

const PROJECTS_ROUTE: Route = Route {
    operation: "project.ListProjects",
    method: Method::GET,
    template: "v1/projects",
    product: "vserver",
    probe_project: true,
    recovery: true,
};

#[tokio::test]
async fn the_projects_descriptor_resolves_a_project_without_a_placeholder() {
    let fx = fixture(vec![caller("user-1"), projects(), projects()], None, false);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange = Exchange::new(session, &ctx, PROJECTS_ROUTE, None, &prerequisites)
            .unwrap()
            .resolving_project();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let operation = resource_operation(verified.route());
        let status = send(session, &ctx, &mut evidence, &verified, (&operation, &[]))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        let error = send_with(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &[], &[("page", "1")]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert_eq!(fx.server.requests(), 3);
    })
    .await;
}

#[tokio::test]
async fn the_projects_accessor_returns_the_probe_selected_project_on_a_cache_hit() {
    let fx = fixture(vec![caller("user-1"), projects()], None, false);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let sources = SourceSet::default();
        for _ in 0..2 {
            let exchange = Exchange::new(session, &ctx, PROJECTS_ROUTE, None, &sources)
                .unwrap()
                .resolving_project();
            let verified = exchange.verify(&mut evidence).await.unwrap();
            assert_eq!(verified.project(), Some("project-1"));
        }
        assert_eq!(fx.server.requests(), 2);
    })
    .await;
}

#[tokio::test]
async fn a_same_origin_redirect_is_never_followed() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http(
                "302 Found",
                vec![("Location".into(), "/v2/project-2/servers/vol-1".into())],
                "",
            ),
            ok("{}"),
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
            Exchange::new(session, &ctx, SERVER, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let operation = resource_operation(verified.route());
        let result = send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));

        assert_eq!(fx.server.requests(), 3);
    })
    .await;
}

#[tokio::test]
async fn a_resource_with_a_query_sends_nothing() {
    let fx = fixture(vec![caller("user-1"), projects(), ok("{}")], None, true);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        let exchange =
            Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let operation = resource_operation(verified.route());
        let error = send_with(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"], &[("expand", "all")]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert_eq!(fx.server.requests(), 2);
    })
    .await;
}

fn redirect() -> Response {
    http(
        "302 Found",
        vec![("Location".into(), "https://localhost/elsewhere".into())],
        "",
    )
}

#[tokio::test]
async fn caller_probe_statuses_other_than_401_and_403_are_invalid_responses() {
    for reply in [
        http("404 Not Found", Vec::new(), "{}"),
        http("500 Internal Server Error", Vec::new(), "{}"),
        redirect(),
        ok("not json"),
        ok(r#"{"userId":" ","accountId":1,"userType":"iam-user"}"#),
        ok(r#"{"userId":"user-1","accountId":0,"userType":"iam-user"}"#),
        ok(r#"{"userId":"user-1","accountId":1,"userType":"other"}"#),
    ] {
        let fx = fixture(vec![reply, projects(), ok("{}")], None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let error = pass(
                fx.config.session(),
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1",
            )
            .await
            .unwrap_err();
            assert_eq!(code(&error), Some("InvalidResponse"));
            assert!(!error.has_class(ErrorClass::NotFound));
        })
        .await;
        assert_eq!(fx.server.requests(), 1);
    }
}

#[tokio::test]
async fn project_probe_statuses_other_than_401_and_403_are_invalid_responses() {
    for reply in [
        http("404 Not Found", Vec::new(), "{}"),
        http("500 Internal Server Error", Vec::new(), "{}"),
        redirect(),
        ok("not json"),
    ] {
        let fx = fixture(vec![caller("user-1"), reply, ok("{}")], None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let error = pass(
                fx.config.session(),
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1",
            )
            .await
            .unwrap_err();
            assert_eq!(code(&error), Some("InvalidResponse"));
            assert!(!error.has_class(ErrorClass::NotFound));
        })
        .await;
        assert_eq!(fx.server.requests(), 2);
    }
}

#[tokio::test]
async fn probe_403_stays_permission_denied() {
    for replies in [
        vec![http("403 Forbidden", Vec::new(), "{}")],
        vec![caller("user-1"), http("403 Forbidden", Vec::new(), "{}")],
    ] {
        let fx = fixture(replies, None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let error = pass(
                fx.config.session(),
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1",
            )
            .await
            .unwrap_err();
            assert!(error.has_class(ErrorClass::PermissionDenied));
            assert_eq!(
                error.api_error().and_then(crate::ApiError::status),
                Some(403)
            );
        })
        .await;
    }
}

#[tokio::test]
async fn a_revoked_operation_refuses_ordinary_requests() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            ok("{}"),
            caller("user-2"),
            ok("{}"),
        ],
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
        let operation = resource_operation(verified.route());
        send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await
        .unwrap();
        provider.rotate();
        let second =
            Exchange::new(session, &ctx, SERVER, Some("project-1"), &prerequisites).unwrap();
        assert!(second.verify(&mut evidence).await.is_err());
        assert!(revoked());
        let sent = fx.server.requests();
        let error = send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        let mut jitter = || session.retry_jitter();
        let runtime = session.runtime(&ctx, &mut jitter).unwrap();
        let sources = SourceSet::default();
        let ordinary = operation::execute_raw(
            runtime,
            session.endpoints().vserver.as_ref().unwrap(),
            &operation,
            &Options::with_sources(&sources),
            &["project-1", "vol-1"],
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await
        .map_err(|failure| failure.into_parts().0);
        assert_eq!(code(&ordinary.unwrap_err()), Some("InvalidResponse"));
        assert_eq!(fx.server.requests(), sent);
    })
    .await;
}

struct Same;

impl CredentialsProvider for Same {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<crate::Token, Error>> + Send + 'a>> {
        Box::pin(async { Ok(crate::Token::new(Secret::new("toy-same"), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_restart_after_a_401_reprobes_even_when_the_bearer_is_unchanged() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http("401 Unauthorized", Vec::new(), "{}"),
            caller("user-1"),
            projects(),
            ok("{}"),
        ],
        Some(Arc::new(Same)),
        true,
    );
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
    assert_eq!(
        paths(&fx.server),
        [
            "/accounts-api/v1/auth/userinfo",
            "/v1/projects",
            "/v2/project-1/volumes/vol-1",
            "/accounts-api/v1/auth/userinfo",
            "/v1/projects",
            "/v2/project-1/volumes/vol-1"
        ]
    );
}

#[tokio::test]
async fn a_redirect_is_a_terminal_error_even_for_an_operation_that_accepts_it() {
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            http(
                "302 Found",
                vec![("Location".into(), "/v2/project-1/servers/vol-1".into())],
                "",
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
            Exchange::new(session, &ctx, SERVER, Some("project-1"), &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        let mut operation = resource_operation(verified.route());
        operation.success = &[StatusCode::OK, StatusCode::FOUND];
        let error = send(
            session,
            &ctx,
            &mut evidence,
            &verified,
            (&operation, &["project-1", "vol-1"]),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert_eq!(probe_status(&error), None);
        assert_eq!(fx.server.requests(), 3);
    })
    .await;
}
