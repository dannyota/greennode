use super::*;

fn request(
    operation: &'static str,
    method: Method,
    route: &'static str,
    path: &str,
) -> TargetRequest {
    TargetRequest::new(
        operation,
        method,
        route,
        Url::parse(&format!("https://example.invalid/{path}")).unwrap(),
        bytes::Bytes::new(),
    )
}

fn lock() -> TargetLock {
    TargetLock::new(
        request(
            "vks.GetCluster",
            Method::GET,
            "v1/clusters/{}",
            "v1/clusters/cluster-1",
        ),
        vec![request(
            "iam.GetCallerIdentity",
            Method::GET,
            "accounts-api/v1/auth/userinfo",
            "accounts-api/v1/auth/userinfo",
        )],
        request(
            "vks.DeleteCluster",
            Method::DELETE,
            "v1/clusters/{}",
            "v1/clusters/cluster-1",
        ),
        vec![request(
            "vks.GetCluster",
            Method::GET,
            "v1/clusters/{}",
            "v1/clusters/cluster-1",
        )],
        ("hcm-3", "vks", None, false),
    )
    .unwrap()
}

#[test]
fn declared_parent_guard_is_allowed_and_other_routes_are_refused() {
    let mut lock = TargetLock::new(
        request(
            "loadbalancer.GetListener",
            Method::GET,
            "v2/{}/loadBalancers/{}/listeners/{}",
            "v2/project-1/loadBalancers/lb-1/listeners/listener-1",
        ),
        vec![
            request(
                "iam.GetCallerIdentity",
                Method::GET,
                "accounts-api/v1/auth/userinfo",
                "accounts-api/v1/auth/userinfo",
            ),
            request(
                "project.ListProjects",
                Method::GET,
                "v1/projects",
                "v1/projects",
            ),
        ],
        request(
            "loadbalancer.DeleteListener",
            Method::DELETE,
            "v2/{}/loadBalancers/{}/listeners/{}",
            "v2/project-1/loadBalancers/lb-1/listeners/listener-1",
        ),
        vec![],
        (
            "hcm-3",
            "vlb",
            Some(("project-1".into(), "hcm-3".into())),
            true,
        ),
    )
    .unwrap();
    let parent = request(
        "loadbalancer.GetLoadBalancer",
        Method::GET,
        "v2/{}/loadBalancers/{}",
        "v2/project-1/loadBalancers/lb-1",
    );
    let parent_url = parent.url.clone();
    assert!(lock.declare_guard(parent).is_ok());
    let other = request(
        "loadbalancer.GetCertificate",
        Method::GET,
        "v2/{}/certificates/{}",
        "v2/project-1/certificates/cert-1",
    );
    assert!(lock.declare_guard(other).is_err());
    lock.mark_verified_for_test(
        "loadbalancer.GetLoadBalancer",
        Method::GET,
        "v2/{}/loadBalancers/{}",
    );
    let sources = SourceSet::default();
    assert!(
        lock.check(
            (
                "loadbalancer.GetLoadBalancer",
                &Method::GET,
                "v2/{}/loadBalancers/{}",
                &parent_url,
                &[]
            ),
            &Secret::new("toy"),
            Some(&sources),
            None,
            true
        )
        .is_ok()
    );
}

#[tokio::test]
async fn child_route_requires_parent_receipt_before_identity_probe() {
    use crate::testing::{Product, Response, Server, with_write_loopback};
    for declared in [false, true] {
        let reply = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let server = Server::start(vec![
            reply(r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#),
            reply(r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#),
        ]);
        let options = crate::ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_static_token(Secret::new("toy-token"));
        let options = with_write_loopback(Product::Vlb, options, &server);
        let options = with_write_loopback(Product::Vserver, options, &server);
        let options = with_write_loopback(Product::Dashboard, options, &server);
        let config = crate::Config::new(options).unwrap();
        let url = |path: &str| Url::parse(&format!("{}{path}", server.origin)).unwrap();
        let spec = |id, method, route, path: &str| {
            TargetRequest::new(id, method, route, url(path), bytes::Bytes::new())
        };
        let mut lock = TargetLock::new(
            spec(
                "loadbalancer.GetListener",
                Method::GET,
                "v2/{}/loadBalancers/{}/listeners/{}",
                "/v2/project-1/loadBalancers/lb-1/listeners/listener-1",
            ),
            vec![
                spec(
                    "iam.GetCallerIdentity",
                    Method::GET,
                    "accounts-api/v1/auth/userinfo",
                    "/accounts-api/v1/auth/userinfo",
                ),
                spec(
                    "project.ListProjects",
                    Method::GET,
                    "v1/projects",
                    "/v1/projects",
                ),
            ],
            spec(
                "loadbalancer.DeleteListener",
                Method::DELETE,
                "v2/{}/loadBalancers/{}/listeners/{}",
                "/v2/project-1/loadBalancers/lb-1/listeners/listener-1",
            ),
            vec![],
            (
                "hcm-3",
                "vlb",
                Some(("project-1".into(), "hcm-3".into())),
                true,
            ),
        )
        .unwrap();
        if declared {
            lock.declare_guard(spec(
                "loadbalancer.GetLoadBalancer",
                Method::GET,
                "v2/{}/loadBalancers/{}",
                "/v2/project-1/loadBalancers/lb-1",
            ))
            .unwrap();
        }
        let mut evidence = Evidence::for_write();
        let (ctx, _) = crate::RequestContext::new();
        let result = verify_route_after(
            config.session(),
            &ctx,
            &lock,
            &mut evidence,
            (
                "loadbalancer.GetListener",
                Method::GET,
                "v2/{}/loadBalancers/{}/listeners/{}",
            ),
            &SourceSet::default(),
        )
        .await;
        assert_eq!(server.requests(), 0);
        assert!(result.is_err());
    }
}

#[test]
fn mutation_must_name_the_preflight_target() {
    let result = TargetLock::new(
        request(
            "vks.GetCluster",
            Method::GET,
            "v1/clusters/{}",
            "v1/clusters/cluster-1",
        ),
        vec![request(
            "iam.GetCallerIdentity",
            Method::GET,
            "accounts-api/v1/auth/userinfo",
            "accounts-api/v1/auth/userinfo",
        )],
        request(
            "vks.DeleteCluster",
            Method::DELETE,
            "v1/clusters/{}",
            "v1/clusters/cluster-2",
        ),
        vec![],
        ("hcm-3", "vks", None, false),
    );
    assert!(result.is_err());
}

#[test]
fn inactive_lock_refuses_mutation() {
    let lock = lock();
    let url = Url::parse("https://example.invalid/v1/clusters/cluster-1").unwrap();
    assert!(
        lock.check(
            (
                "vks.DeleteCluster",
                &Method::DELETE,
                "v1/clusters/{}",
                &url,
                &[]
            ),
            &Secret::new("toy"),
            None,
            None,
            true
        )
        .is_err()
    );
    assert!(lock.before_credential(None).is_err());
}

#[test]
fn changed_bearer_revokes_before_another_request() {
    let lock = lock();
    lock.mark_verified_for_test("vks.GetCluster", Method::GET, "v1/clusters/{}");
    let sources = SourceSet::default();
    let url = Url::parse("https://example.invalid/v1/clusters/cluster-1").unwrap();
    let request = (
        "vks.GetCluster",
        &Method::GET,
        "v1/clusters/{}",
        &url,
        &[][..],
    );
    assert!(
        lock.check(request, &Secret::new("first"), Some(&sources), None, true)
            .is_ok()
    );
    assert!(
        lock.check(request, &Secret::new("second"), Some(&sources), None, false)
            .is_err()
    );
    assert!(lock.before_credential(None).is_err());
    assert!(!format!("{lock:?}").contains("first"));
}

#[test]
fn changed_project_revokes_before_credential_selection() {
    let lock = lock();
    {
        let mut state = lock.state.lock().unwrap();
        state.active = true;
        state.origin_project = Some(Some("project-1".into()));
    }
    let discovery = crate::discovery::Discovery::new(Some("project-2".into()), "hcm-3");
    assert!(lock.before_credential(Some(&discovery)).is_err());
    assert!(lock.before_credential(None).is_err());
}

#[test]
fn changed_target_revokes_the_lock() {
    let lock = lock();
    lock.mark_verified_for_test("vks.GetCluster", Method::GET, "v1/clusters/{}");
    let sources = SourceSet::default();
    let url = Url::parse("https://example.invalid/v1/clusters/cluster-2").unwrap();
    assert!(
        lock.check(
            ("vks.GetCluster", &Method::GET, "v1/clusters/{}", &url, &[]),
            &Secret::new("toy"),
            Some(&sources),
            None,
            true
        )
        .is_err()
    );
    assert!(lock.before_credential(None).is_err());
}

#[test]
fn changed_caller_revokes_the_lock_after_restart() {
    let lock = lock();
    let first = CallerIdentity {
        user_id: "user-1".into(),
        account_id: 1,
        user_type: "iam-user".into(),
    };
    let second = CallerIdentity {
        user_id: "user-2".into(),
        account_id: 1,
        user_type: "iam-user".into(),
    };
    assert!(lock.record_caller(&first).is_ok());
    assert!(matches!(
        lock.unauthorized_action(true),
        UnauthorizedAction::Restart
    ));
    assert!(lock.restart_after_unauthorized());
    assert!(lock.record_caller(&second).is_err());
    assert!(lock.before_credential(None).is_err());
}

#[test]
fn preactivation_401_restarts_only_once() {
    let lock = lock();
    assert!(matches!(
        lock.unauthorized_action(true),
        UnauthorizedAction::Restart
    ));
    assert!(lock.before_credential(None).is_err());
    assert!(lock.restart_after_unauthorized());
    assert!(lock.before_credential(None).is_ok());
    assert!(matches!(
        lock.unauthorized_action(true),
        UnauthorizedAction::Exhausted
    ));
}
