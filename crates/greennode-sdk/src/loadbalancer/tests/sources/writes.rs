use super::*;

#[tokio::test]
async fn paid_writes_recheck_all_sources_independently_before_dispatch() {
    let server = Server::start(vec![
        traced(json!({"optimumPrice": 9}), true),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
    ]);
    let failure = rotating(&server, 1)
        .create_load_balancer(&RequestContext::new().0, create_lb_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().detail::<RefusedGuard>().is_some());

    for dirty in 0..3 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            lb("CREATED", "package-1", dirty == 1),
            traced(json!({"optimumPrice": 9}), dirty == 2),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 3)
            .resize_load_balancer(&RequestContext::new().0, resize_lb_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 3, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.error().detail::<RefusedGuard>().is_some());
    }
}

#[tokio::test]
async fn delete_writes_recheck_all_sources_independently_before_dispatch() {
    let server = delete_fixture::server(vec![
        lb("CREATED", "package-1", true),
        response("202 Accepted", ""),
    ]);
    let failure = locked_rotating(&server, 5)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_requests(&server, false, false);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    let server = Server::start(vec![
        traced(json!({"uuid": "cert-1", "inUse": false}), true),
        response("204 No Content", ""),
    ]);
    let failure = rotating(&server, 1)
        .delete_certificate(
            &RequestContext::new().0,
            DeleteCertificateInput {
                certificate_id: "cert-1".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    for dirty in 0..3 {
        let server = delete_fixture::server(vec![
            lb("CREATED", "package-1", dirty == 1),
            pool_doc("CREATED", dirty == 2),
            listeners_doc(dirty == 0),
            response("202 Accepted", ""),
        ]);
        let failure = locked_rotating(&server, 11)
            .delete_pool(
                &RequestContext::new().0,
                DeletePoolInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    no_wait: true,
                },
            )
            .await
            .unwrap_err();
        delete_fixture::assert_child_before_write(&server, true);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    for dirty in 0..2 {
        let server = delete_fixture::server(vec![
            lb("CREATED", "package-1", dirty == 0),
            listener_doc("CREATED", dirty == 1),
            response("202 Accepted", ""),
        ]);
        let failure = locked_rotating(&server, 8)
            .delete_listener(
                &RequestContext::new().0,
                DeleteListenerInput {
                    load_balancer_id: "lb-1".into(),
                    listener_id: "listener-1".into(),
                    no_wait: true,
                },
            )
            .await
            .unwrap_err();
        delete_fixture::assert_child_before_write(&server, false);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            policy_doc("CREATED", dirty == 1),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 2)
            .delete_policy(
                &RequestContext::new().0,
                DeletePolicyInput {
                    load_balancer_id: "lb-1".into(),
                    listener_id: "listener-1".into(),
                    policy_id: "policy-1".into(),
                    no_wait: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "policy dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }
}

#[tokio::test]
async fn child_create_and_update_writes_recheck_all_sources_independently() {
    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        response("202 Accepted", r#"{"uuid":"listener-1"}"#),
    ]);
    let failure = rotating(&server, 1)
        .create_listener(&RequestContext::new().0, create_listener_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        response("202 Accepted", r#"{"uuid":"pool-1"}"#),
    ]);
    let failure = rotating(&server, 1)
        .create_pool(&RequestContext::new().0, create_pool_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        response("202 Accepted", r#"{"uuid":"policy-1"}"#),
    ]);
    let failure = rotating(&server, 1)
        .create_policy(&RequestContext::new().0, create_policy_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

    for dirty in 0..2 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            listener_doc("CREATED", dirty == 1),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 2)
            .update_listener(&RequestContext::new().0, update_listener_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "listener dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            policy_doc("CREATED", dirty == 1),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 2)
            .update_policy(&RequestContext::new().0, update_policy_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "policy dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    for dirty in 0..3 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            pool_doc("CREATED", dirty == 1),
            monitor_doc(dirty == 2),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 3)
            .update_pool(&RequestContext::new().0, update_pool_input(true))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 3, "pool dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }
}

#[tokio::test]
async fn member_writes_recheck_all_sources_independently_before_dispatch() {
    for dirty in 0..3 {
        let replies = || {
            vec![
                lb("CREATED", "package-1", dirty == 0),
                pool_doc("CREATED", dirty == 1),
                members_doc(dirty == 2),
                response("202 Accepted", ""),
            ]
        };

        let server = Server::start(replies());
        let failure = rotating(&server, 3)
            .add_pool_member(
                &RequestContext::new().0,
                AddPoolMemberInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    address: "10.0.0.2".into(),
                    port: 80,
                    no_wait: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 3, "add dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

        let server = Server::start(replies());
        let failure = rotating(&server, 3)
            .update_pool_member(
                &RequestContext::new().0,
                UpdatePoolMemberInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    address: "10.0.0.1".into(),
                    port: 80,
                    weight: Some(2),
                    no_wait: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 3, "update dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);

        let server = Server::start(replies());
        let failure = rotating(&server, 3)
            .remove_pool_member(
                &RequestContext::new().0,
                RemovePoolMemberInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    address: "10.0.0.1".into(),
                    port: 80,
                    no_wait: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 3, "remove dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }
}

#[tokio::test]
async fn superseded_poll_receipts_do_not_block_later_settlement_polls() {
    let server = Server::start(vec![
        traced(json!({"optimumPrice": 9}), false),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
        lb("CREATING", "package-1", true),
        lb("CREATING", "package-1", false),
        lb("CREATED", "package-1", false),
    ]);
    let output = rotating(&server, 4)
        .create_load_balancer(&RequestContext::new().0, create_lb_input(false))
        .await
        .unwrap();
    assert_eq!(server.requests(), 5);
    assert_eq!(output.load_balancer.uuid, "lb-1");
}

#[tokio::test]
async fn price_guard_preserves_loadbalancer_contract_for_unpriced_errors_and_numeric_credentials() {
    let server = Server::start(vec![response("200 OK", r#"{"optimumPrice":-100}"#)]);
    let failure = client(&server, CANARY)
        .create_load_balancer(
            &RequestContext::new().0,
            CreateLoadBalancerInput {
                max_price: 500_000.0,
                ..create_lb_input(true)
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(failure.error().class(), ErrorClass::Unpriced);

    let refused = r#"{"code":"QuoteRefused","message":"package is not orderable"}"#;
    let server = Server::start(vec![
        response("400 Bad Request", refused),
        lb("CREATED", "package-1", false),
        lb("CREATED", "package-1", false),
        response("400 Bad Request", refused),
    ]);
    let create_err = client(&server, CANARY)
        .create_load_balancer(&RequestContext::new().0, create_lb_input(true))
        .await
        .unwrap_err();
    assert_eq!(create_err.write_dispatch(), WriteDispatch::NotSent);
    let create_api = create_err.error().api_error().unwrap();
    assert_eq!(create_api.operation(), "loadbalancer.CreateLoadBalancer");
    assert_eq!(create_api.code(), "QuoteRefused");
    assert_eq!(create_api.message(), "package is not orderable");
    let resize_err = client(&server, CANARY)
        .resize_load_balancer(&RequestContext::new().0, resize_lb_input(true))
        .await
        .unwrap_err();
    assert_eq!(resize_err.write_dispatch(), WriteDispatch::NotSent);
    let resize_api = resize_err.error().api_error().unwrap();
    assert_eq!(resize_api.operation(), "loadbalancer.ResizeLoadBalancer");
    assert_eq!(resize_api.code(), "QuoteRefused");
    assert_eq!(resize_api.message(), "package is not orderable");
    assert_eq!(server.requests(), 4);

    let server = Server::start(vec![
        response("200 OK", "{}"),
        response("200 OK", r#"{"optimumPrice":null}"#),
    ]);
    for _ in 0..2 {
        let missing = client(&server, CANARY)
            .create_load_balancer(&RequestContext::new().0, create_lb_input(true))
            .await
            .unwrap_err();
        assert_eq!(missing.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(missing.error().class(), ErrorClass::Api);
        let api = missing.error().api_error().unwrap();
        assert_eq!(api.operation(), "loadbalancer.CreateLoadBalancer");
        assert_eq!(api.status(), None);
        assert_eq!(api.code(), "");
        assert_eq!(api.message(), "quote response had no price");
    }
    assert_eq!(server.requests(), 2);

    let server = Server::start(vec![
        response("200 OK", r#"{"optimumPrice":9}"#),
        response("202 Accepted", r#"{"uuid":"lb-1"}"#),
    ]);
    let output = client(&server, "88888888")
        .create_load_balancer(&RequestContext::new().0, create_lb_input(true))
        .await
        .unwrap();
    assert_eq!(server.requests(), 2);
    assert_eq!(output.quoted_price, 9.0);
    assert_eq!(output.load_balancer.uuid, "lb-1");
}

#[tokio::test]
async fn busy_retry_rechecks_member_write_and_delete_pool_sources_independently() {
    let busy_body = |dirty: bool| {
        if dirty {
            format!(r#"{{"message":"pool is updating","trace":"{LATE}"}}"#)
        } else {
            r#"{"message":"pool is updating"}"#.to_owned()
        }
    };
    let add = || AddPoolMemberInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        address: "10.0.0.2".into(),
        port: 80,
        no_wait: true,
        ..Default::default()
    };
    for (rotate_at, expected) in [(4, 4), (7, 7)] {
        let server = Server::start(vec![
            lb("CREATED", "package-1", false),
            pool_doc("CREATED", false),
            members_doc(false),
            response("409 Conflict", busy_body(true)),
            lb("CREATED", "package-1", false),
            pool_doc("CREATED", false),
            members_doc(false),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, rotate_at)
            .add_pool_member(&RequestContext::new().0, add())
            .await
            .unwrap_err();
        assert_eq!(server.requests(), expected, "member rotate_at={rotate_at}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().detail::<RefusedGuard>().is_some());
    }

    let delete_pool_input = || DeletePoolInput {
        load_balancer_id: "lb-1".into(),
        pool_id: "pool-1".into(),
        no_wait: true,
    };
    for dirty_pool in [true, false] {
        for (rotate_at, expected) in [(14, 14), (16, 16)] {
            let server = delete_fixture::server(vec![
                lb("CREATED", "package-1", false),
                pool_doc("CREATED", false),
                listeners_doc(dirty_pool),
                response(
                    "409 Conflict",
                    r#"{"message":"pool id pool-1 is updating"}"#,
                ),
                lb("CREATED", "package-1", false),
                pool_doc("CREATED", false),
                listeners_doc(false),
                response("202 Accepted", ""),
            ]);
            let late = if dirty_pool { LATE } else { "updating" };
            let failure = locked_rotating_with_late(&server, rotate_at, late)
                .delete_pool(&RequestContext::new().0, delete_pool_input())
                .await
                .unwrap_err();
            delete_fixture::assert_pool_retry(&server, expected);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(failure.error().detail::<RefusedGuard>().is_some());
        }
    }
}

#[tokio::test]
async fn child_write_busy_retry_readiness_rechecks_initial_preflight_sources() {
    let server = Server::start(vec![
        lb("CREATED", "package-1", false),
        pool_doc("CREATED", false),
        monitor_doc(true),
        response("409 Conflict", r#"{"message":"pool is updating"}"#),
        lb("CREATED", "package-1", false),
        pool_doc("CREATED", false),
        response("202 Accepted", ""),
    ]);
    let failure = rotating(&server, 4)
        .update_pool(&RequestContext::new().0, update_pool_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().detail::<RefusedGuard>().is_some());
}
