use super::*;

#[tokio::test]
async fn child_reads_ignore_dropped_fields_in_flow_check() {
    let cases = [
        (
            "listeners",
            include_str!("../../../tests/fixtures/loadbalancer/list-listeners.json"),
        ),
        (
            "listener",
            include_str!("../../../tests/fixtures/loadbalancer/get-listener.json"),
        ),
        (
            "pools",
            include_str!("../../../tests/fixtures/loadbalancer/list-pools.json"),
        ),
        (
            "pool",
            include_str!("../../../tests/fixtures/loadbalancer/get-pool.json"),
        ),
        (
            "health",
            include_str!("../../../tests/fixtures/loadbalancer/get-pool-health-monitor.json"),
        ),
        (
            "members",
            include_str!("../../../tests/fixtures/loadbalancer/list-pool-members.json"),
        ),
        (
            "policies",
            include_str!("../../../tests/fixtures/loadbalancer/list-policies.json"),
        ),
        (
            "policy",
            include_str!("../../../tests/fixtures/loadbalancer/get-policy.json"),
        ),
    ];
    let detail = include_str!("../../../tests/fixtures/loadbalancer/get-load-balancer.json")
        .replace("lb-1", "independent-load");
    let mut observed = Vec::new();
    for (kind, fixture) in cases {
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        first["ignored"] = serde_json::json!("independent-load");
        let server = Server::start(vec![
            response("200 OK", first.to_string()),
            response("200 OK", &detail),
        ]);
        let client = client(&server, CANARY);
        let ctx = RequestContext::new().0;
        let lb = || "lb-1".to_owned();
        let result = crate::testing::flow_check_scope(
            "load balancer child projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                match kind {
                    "listeners" => client
                        .list_listeners(
                            &ctx,
                            ListListenersInput {
                                load_balancer_id: lb(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "listener" => client
                        .get_listener(
                            &ctx,
                            GetListenerInput {
                                load_balancer_id: lb(),
                                listener_id: "listener-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "pools" => client
                        .list_pools(
                            &ctx,
                            ListPoolsInput {
                                load_balancer_id: lb(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "pool" => client
                        .get_pool(
                            &ctx,
                            GetPoolInput {
                                load_balancer_id: lb(),
                                pool_id: "pool-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "health" => client
                        .get_pool_health_monitor(
                            &ctx,
                            GetPoolHealthMonitorInput {
                                load_balancer_id: lb(),
                                pool_id: "pool-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "members" => client
                        .list_pool_members(
                            &ctx,
                            ListPoolMembersInput {
                                load_balancer_id: lb(),
                                pool_id: "pool-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "policies" => client
                        .list_policies(
                            &ctx,
                            ListPoliciesInput {
                                load_balancer_id: lb(),
                                listener_id: "listener-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "policy" => client
                        .get_policy(
                            &ctx,
                            GetPolicyInput {
                                load_balancer_id: lb(),
                                listener_id: "listener-1".into(),
                                policy_id: "policy-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                client
                    .get_load_balancer(
                        &ctx,
                        GetLoadBalancerInput {
                            load_balancer_id: "independent-load".into(),
                        },
                    )
                    .await
            }),
        )
        .await;
        observed.push((server.requests(), result.is_ok()));
    }
    assert_eq!(observed, [(2, true); 8]);
}

#[tokio::test]
async fn inventory_reads_ignore_dropped_fields_in_flow_check() {
    let cases = [
        (
            "balancers",
            include_str!("../../../tests/fixtures/loadbalancer/list-load-balancers.json"),
        ),
        (
            "packages",
            include_str!("../../../tests/fixtures/loadbalancer/list-packages.json"),
        ),
        (
            "certificates",
            include_str!("../../../tests/fixtures/loadbalancer/list-certificates.json"),
        ),
        (
            "certificate",
            include_str!("../../../tests/fixtures/loadbalancer/get-certificate.json"),
        ),
        (
            "tags",
            include_str!("../../../tests/fixtures/loadbalancer/list-tags.json"),
        ),
    ];
    let detail = include_str!("../../../tests/fixtures/loadbalancer/get-load-balancer.json")
        .replace("lb-1", "independent-load");
    let mut observed = Vec::new();
    for (kind, fixture) in cases {
        let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
        if kind == "tags" {
            first[0]["ignored"] = serde_json::json!("independent-load");
        } else {
            first["ignored"] = serde_json::json!("independent-load");
        }
        let server = Server::start(vec![
            response("200 OK", first.to_string()),
            response("200 OK", &detail),
        ]);
        let client = client(&server, CANARY);
        let ctx = RequestContext::new().0;
        let result = crate::testing::flow_check_scope(
            "load balancer inventory projection",
            &[],
            None,
            RequestContext::with_response_screening(async {
                match kind {
                    "balancers" => client
                        .list_load_balancers(&ctx, ListLoadBalancersInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "packages" => client
                        .list_packages(&ctx, ListPackagesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "certificates" => client
                        .list_certificates(&ctx, ListCertificatesInput::default())
                        .await
                        .map(drop)
                        .unwrap(),
                    "certificate" => client
                        .get_certificate(
                            &ctx,
                            GetCertificateInput {
                                certificate_id: "cert-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    "tags" => client
                        .list_tags(
                            &ctx,
                            ListTagsInput {
                                load_balancer_id: "lb-1".into(),
                            },
                        )
                        .await
                        .map(drop)
                        .unwrap(),
                    _ => unreachable!(),
                }
                client
                    .get_load_balancer(
                        &ctx,
                        GetLoadBalancerInput {
                            load_balancer_id: "independent-load".into(),
                        },
                    )
                    .await
            }),
        )
        .await;
        observed.push((server.requests(), result.is_ok()));
    }
    assert_eq!(observed, [(2, true); 5]);
}

#[tokio::test]
async fn detail_read_ignores_dropped_fields_in_flow_check() {
    let fixture = include_str!("../../../tests/fixtures/loadbalancer/get-load-balancer.json");
    let mut first: serde_json::Value = serde_json::from_str(fixture).unwrap();
    first["data"]["name"] = serde_json::json!("derived-load");
    first["ignored"] = serde_json::json!("independent-load");
    let second = fixture.replace("lb-1", "independent-load");
    let server = Server::start(vec![
        response("200 OK", first.to_string()),
        response("200 OK", &second),
        response("200 OK", fixture),
    ]);
    let client = client(&server, CANARY);
    let ctx = RequestContext::new().0;
    let input = |id: &str| GetLoadBalancerInput {
        load_balancer_id: id.into(),
    };
    let (independent, known) = crate::testing::flow_check_scope(
        "load balancer detail projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client.get_load_balancer(&ctx, input("lb-1")).await.unwrap();
            let independent = client
                .get_load_balancer(&ctx, input("independent-load"))
                .await;
            let known = client.get_load_balancer(&ctx, input("derived-load")).await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn pool_origins_exclude_health_path_and_host_header() {
    let server = Server::start(vec![]);
    let client = client(&server, CANARY);
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let path_secret = "/health?token=toy-token";
    let host_secret = "toy-host-secret";
    crate::testing::flow_check_composite_scope("pool secret origins", &[], None, async {
        let create = CreatePoolInput {
            name: "public-pool-name".into(),
            health_check_path: path_secret.into(),
            health_check_domain_name: host_secret.into(),
            ..Default::default()
        };
        let _ = client.create_pool(&ctx, create).await;
        let update = UpdatePoolInput {
            load_balancer_id: "public-lb-id".into(),
            health_check_path: Some(path_secret.into()),
            health_check_domain_name: Some(host_secret.into()),
            ..Default::default()
        };
        let _ = client.update_pool(&ctx, update).await;
        assert!(crate::testing::flow_origin_contains("public-pool-name"));
        assert!(crate::testing::flow_origin_contains("public-lb-id"));
        assert!(!crate::testing::flow_origin_contains(path_secret));
        assert!(!crate::testing::flow_origin_contains(host_secret));
    })
    .await;
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn policy_origins_exclude_redirect_urls() {
    let server = Server::start(vec![]);
    let client = client(&server, CANARY);
    let (ctx, cancel) = RequestContext::new();
    cancel.cancel();
    let secret = "https://example.test/path?token=toy-token#toy-fragment";
    crate::testing::flow_check_composite_scope("policy URL origin", &[], None, async {
        let create = CreatePolicyInput {
            name: "public-policy-name".into(),
            redirect_url: secret.into(),
            ..Default::default()
        };
        let _ = client.create_policy(&ctx, create).await;
        let update = UpdatePolicyInput {
            policy_id: "public-policy-id".into(),
            redirect_url: Some(secret.into()),
            ..Default::default()
        };
        let _ = client.update_policy(&ctx, update).await;
        assert!(crate::testing::flow_origin_contains("public-policy-name"));
        assert!(crate::testing::flow_origin_contains("public-policy-id"));
        assert!(!crate::testing::flow_origin_contains(secret));
    })
    .await;
    assert_eq!(server.requests(), 0);
}
