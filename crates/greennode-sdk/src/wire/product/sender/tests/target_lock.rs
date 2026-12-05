use super::*;
use crate::wire::product::{
    guard::SourceSet,
    target_lock::{TargetLock, TargetRequest},
};

#[tokio::test]
async fn revocation_between_final_check_and_handoff_sends_nothing() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let target = Url::parse(&format!("{}/v1/clusters/cluster-1", server.origin)).unwrap();
    let other = Url::parse(&format!("{}/v1/clusters/cluster-2", server.origin)).unwrap();
    let caller = Url::parse(&format!("{}/accounts-api/v1/auth/userinfo", server.origin)).unwrap();
    let spec = |id, method, route, url| TargetRequest::new(id, method, route, url, Bytes::new());
    let lock = TargetLock::new(
        spec(
            "vks.GetCluster",
            Method::GET,
            "v1/clusters/{}",
            target.clone(),
        ),
        vec![spec(
            "iam.GetCallerIdentity",
            Method::GET,
            "accounts-api/v1/auth/userinfo",
            caller,
        )],
        spec(
            "vks.DeleteCluster",
            Method::DELETE,
            "v1/clusters/{}",
            target.clone(),
        ),
        vec![spec(
            "vks.GetCluster",
            Method::GET,
            "v1/clusters/{}",
            target.clone(),
        )],
        ("hcm-3", "vks", None, false),
    )
    .unwrap();
    lock.mark_verified_for_test("vks.GetCluster", Method::GET, "v1/clusters/{}");
    let called = AtomicBool::new(false);
    let sources = SourceSet::default();
    let hook = || {
        called.store(true, Ordering::SeqCst);
        assert!(
            lock.check(
                (
                    "vks.GetCluster",
                    &Method::GET,
                    "v1/clusters/{}",
                    &other,
                    &[]
                ),
                &Secret::new("toy-first"),
                Some(&sources),
                None,
                false
            )
            .is_err()
        );
    };
    let provider = Provider::default();
    let source = PublicSource(&provider);
    let clients = client(&server);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let mut jitter = || 0;
    let mut op = operation(Method::GET, redirect::Retry::Once);
    op.guard = Some("vks.GetCluster");
    let result = super::super::run(
        Runtime {
            configured_credentials: None,
            client: &clients,
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &sleeper,
            discovery: None,
            jitter: &mut jitter,
        },
        &op,
        Auth::Bearer(&source),
        &request(target.as_str()),
        RouteInputs {
            descriptor: Some(("vks.GetCluster", "v1/clusters/{}")),
            target_lock: Some(&lock),
            sources: Some(&sources),
            before_handoff: Some(&hook),
            ..RouteInputs::default()
        },
    )
    .await;
    assert!(called.load(Ordering::SeqCst));
    assert!(result.is_err());
    assert_eq!(server.requests(), 0);
}
