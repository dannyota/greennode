use super::*;

#[tokio::test]
async fn locked_child_delete_waits_for_recognized_parent_readiness() {
    for pool in [false, true] {
        let mut replies = vec![lb_status("UNKNOWN"), lb_status("CREATED")];
        replies.push(response(
            "200 OK",
            if pool {
                r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#
            } else {
                LISTENER_READY
            },
        ));
        if pool {
            replies.push(response("200 OK", r#"{"data":[]}"#));
        }
        replies.push(response("202 Accepted", ""));
        let server = Server::start(replies);
        let client = settlement_client(&server);
        let ctx = RequestContext::new().0;
        let result = if pool {
            client
                .delete_pool(&ctx, pool_input(true))
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        } else {
            client
                .delete_listener(&ctx, listener_input(true))
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        };
        assert!(result.is_ok());
        if pool {
            server.assert_trace(&['P', 'P', 'U', 'L', 'X']);
        } else {
            server.assert_trace(&['P', 'P', 'C', 'D']);
        }
    }
}

#[tokio::test]
async fn locked_child_delete_confirmation_replaces_poll_receipts() {
    for pool in [false, true] {
        let child_id = if pool { "pool-1" } else { "listener-1" };
        let mut replies = vec![
            lb_status("CREATED"),
            response(
                "200 OK",
                format!(r#"{{"data":{{"uuid":"{child_id}","progressStatus":"CREATED"}}}}"#),
            ),
        ];
        if pool {
            replies.push(response("200 OK", r#"{"data":[]}"#));
        }
        replies.push(response("202 Accepted", ""));
        let large_list = format!(
            r#"{{"data":[{{"uuid":"{child_id}","padding":"{}"}}]}}"#,
            "x".repeat(900 * 1024)
        );
        for _ in 0..80 {
            replies.push(response("200 OK", &large_list));
            replies.push(response(
                "200 OK",
                format!(r#"{{"data":{{"uuid":"{child_id}","progressStatus":"DELETING"}}}}"#),
            ));
        }
        replies.push(response("200 OK", r#"{"data":[]}"#));
        replies.push(lb_status("CREATED"));
        let server = Server::start(replies);
        let client = settlement_client(&server);
        let ctx = RequestContext::new().0;
        let result = if pool {
            client
                .delete_pool(&ctx, pool_input(false))
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        } else {
            client
                .delete_listener(&ctx, listener_input(false))
                .await
                .map(|_| ())
                .map_err(|error| error.error().class())
        };
        assert!(result.is_ok());
    }
}

#[tokio::test]
async fn child_delete_with_a_full_receipt_pool_and_clean_non_busy_keeps_the_decision_error() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response("200 OK", LISTENER_READY),
        response("409 Conflict", r#"{"message":"name exists"}"#),
    ]);
    let client = client(&server, CANARY);
    let ctx = RequestContext::new().0;
    let failure = super::super::receipt_fixtures::with_retained_receipts(502, async {
        client.delete_listener(&ctx, listener_input(true)).await
    })
    .await
    .unwrap_err();
    super::super::receipt_fixtures::assert_conflict_mapping(&failure, "decision request failed");
    assert!(failure.partial().is_none());
    server.assert_trace(&['P', 'C', 'D']);
}
