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
    let server = Server::start(vec![
        lb("CREATED", "package-1", true),
        response("202 Accepted", ""),
    ]);
    let failure = rotating(&server, 1)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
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
        let server = Server::start(vec![
            listeners_doc(dirty == 0),
            lb("CREATED", "package-1", dirty == 1),
            pool_doc("CREATED", dirty == 2),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 3)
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
        assert_eq!(server.requests(), 3, "dirty={dirty}");
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    }

    for dirty in 0..2 {
        let server = Server::start(vec![
            lb("CREATED", "package-1", dirty == 0),
            listener_doc("CREATED", dirty == 1),
            response("202 Accepted", ""),
        ]);
        let failure = rotating(&server, 2)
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
        assert_eq!(server.requests(), 2, "listener dirty={dirty}");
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
