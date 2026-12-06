use super::*;
use crate::wire::product::{
    decision::{self, Exchange, Gate, Route},
    exit,
};
use crate::{ApiError, RequestContext};

const OPERATION: &str = "globalloadbalancer.DeleteListener";
const TEMPLATE: &str = "v1/global-load-balancers/{}/global-listeners/{}";

fn identity(user: &str) -> CallerIdentity {
    CallerIdentity {
        user_id: user.into(),
        account_id: 1,
        user_type: "iam-user".into(),
    }
}

fn route() -> Route {
    Route {
        operation: OPERATION,
        method: Method::GET,
        template: TEMPLATE,
        product: "glb",
        probe_project: false,
        recovery: true,
    }
}

fn code(error: &Error) -> Option<&str> {
    error.api_error().map(ApiError::code)
}

fn config(server: &crate::testing::Server) -> crate::Config {
    let options = crate::testing::with_write_loopback(
        crate::testing::Product::Dashboard,
        crate::ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-bearer")),
        server,
    );
    crate::Config::new(options).unwrap()
}

fn preflight_url() -> Url {
    Url::parse("https://example.invalid/v1/global-load-balancers/glb-1/global-listeners/listener-1")
        .unwrap()
}

#[tokio::test]
async fn a_caller_change_seen_by_the_lock_revokes_the_operation() {
    exit::scope(async {
        let lock = lock();
        assert!(lock.record_caller(&identity("user-1")).is_ok());
        assert!(!decision::revoked());
        let error = lock.accept_caller(&identity("user-2")).unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert!(decision::revoked());
    })
    .await;
}

#[tokio::test]
async fn a_caller_change_seen_by_the_operation_revokes_the_lock() {
    exit::scope(async {
        let lock = lock();
        decision::record_caller("vks.DeleteCluster", &identity("user-1"))
            .unwrap()
            .unwrap();
        let error = lock.accept_caller(&identity("user-2")).unwrap_err();
        assert_eq!(code(&error), Some("InvalidResponse"));
        assert!(lock.before_credential(None).is_err());
        assert!(decision::revoked());
    })
    .await;
}

#[tokio::test]
async fn a_lock_reuses_an_identity_an_unlocked_decision_verified() {
    let server = crate::testing::Server::start(vec![caller_reply("user-1")]);
    let config = config(&server);
    let lock = glb_lock_for_dashboard(&server);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::for_write();
        let session = config.session();
        let prerequisites = SourceSet::default();
        let exchange = Exchange::new(session, &ctx, route(), None, &prerequisites).unwrap();
        exchange.verify(&mut evidence).await.unwrap();
        assert_eq!(server.requests(), 1);
        let sources = super::super::identity::verify_route_after(
            session,
            &ctx,
            &lock,
            &mut evidence,
            (OPERATION, Method::GET, TEMPLATE),
            &SourceSet::default(),
        )
        .await
        .unwrap();
        assert_eq!(server.requests(), 1);
        assert!(sources.receipts().next().is_some());
        assert!(lock.state.lock().unwrap().caller_digest.is_some());
        let wrong = lock.check(
            (OPERATION, &Method::GET, TEMPLATE, &preflight_url(), &[]),
            &Secret::new("other-bearer"),
            Some(&sources),
            None,
            true,
        );
        assert!(wrong.is_err());
    })
    .await;
}

#[tokio::test]
async fn an_unlocked_decision_reuses_an_identity_a_lock_verified() {
    let server = crate::testing::Server::start(vec![caller_reply("user-1")]);
    let config = config(&server);
    let lock = glb_lock_for_dashboard(&server);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::for_write();
        let session = config.session();
        super::super::identity::verify_route_after(
            session,
            &ctx,
            &lock,
            &mut evidence,
            (OPERATION, Method::GET, TEMPLATE),
            &SourceSet::default(),
        )
        .await
        .unwrap();
        assert_eq!(server.requests(), 1);
        let prerequisites = SourceSet::default();
        let exchange = Exchange::new(session, &ctx, route(), None, &prerequisites).unwrap();
        let verified = exchange.verify(&mut evidence).await.unwrap();
        assert_eq!(server.requests(), 1);
        assert!(verified.sources().receipts().next().is_some());
    })
    .await;
}
