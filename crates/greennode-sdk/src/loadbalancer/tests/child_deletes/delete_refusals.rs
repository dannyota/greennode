use super::*;

#[tokio::test]
async fn listener_delete_unclassified_refusal_uses_status_code() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response("200 OK", LISTENER_READY),
        response(
            "409 Conflict",
            r#"{"code":"provider-code","message":"unrelated"}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
        .delete_listener(&RequestContext::new().0, listener_input(true))
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "Conflict");
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "decision request failed"
    );
    server.assert_trace(&['P', 'C', 'D']);
}

#[tokio::test]
async fn listener_delete_keeps_provider_status_code_with_fixed_message() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response("200 OK", LISTENER_READY),
        response(
            "409 Conflict",
            r#"{"message":"listener is used in listener provider-marker"}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
        .delete_listener(&RequestContext::new().0, listener_input(true))
        .await
        .unwrap_err();
    assert_eq!(failure.error().detail::<WriteError>(), None);
    assert_eq!(failure.error().api_error().unwrap().code(), "Conflict");
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "decision request refused"
    );
    assert!(
        !failure
            .error()
            .api_error()
            .unwrap()
            .message()
            .contains("provider-marker")
    );
    server.assert_trace(&['P', 'C', 'D']);
}

#[tokio::test]
async fn listener_delete_rejects_unproven_delete_404() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response("200 OK", LISTENER_READY),
        response("404 Not Found", "{}"),
    ]);
    let failure = client(&server, CANARY)
        .delete_listener(&RequestContext::new().0, listener_input(true))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    server.assert_trace(&['P', 'C', 'D']);
}

#[tokio::test]
async fn listener_delete_refuses_redirect_without_following() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response("200 OK", LISTENER_READY),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let failure = client(&server, CANARY)
        .delete_listener(&RequestContext::new().0, listener_input(true))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    server.assert_trace(&['P', 'C', 'D']);
}

#[tokio::test]
async fn pool_in_use_refusal_with_address_keeps_classification() {
    let server = Server::start(vec![
        lb_status("CREATED"),
        response(
            "200 OK",
            r#"{"data":{"uuid":"pool-1","progressStatus":"CREATED"}}"#,
        ),
        response("200 OK", r#"{"data":[]}"#),
        response(
            "409 Conflict",
            r#"{"message":"pool-1 is used in listener listener-2; see https://provider.invalid"}"#,
        ),
    ]);
    let failure = client(&server, CANARY)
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
    assert_eq!(
        failure.error().detail::<WriteError>(),
        Some(&WriteError::ResourceInUse)
    );
    assert!(!failure.error().to_string().contains("provider.invalid"));
    server.assert_trace(&['P', 'U', 'L', 'X']);
}

async fn opaque_child_deletes_accept_plain_text_case(pool: bool) {
    let mut replies = Vec::new();
    replies.push(lb_status("CREATED"));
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
    replies.push(response("202 Accepted", "accepted"));
    let server = Server::start(replies);
    let client = client(&server, CANARY);
    let result = if pool {
        client
            .delete_pool(
                &RequestContext::new().0,
                DeletePoolInput {
                    load_balancer_id: "lb-1".into(),
                    pool_id: "pool-1".into(),
                    no_wait: true,
                },
            )
            .await
            .is_ok()
    } else {
        client
            .delete_listener(&RequestContext::new().0, listener_input(true))
            .await
            .is_ok()
    };
    assert!(result, "pool={pool}");
    if pool {
        server.assert_trace(&['P', 'U', 'L', 'X']);
    } else {
        server.assert_trace(&['P', 'C', 'D']);
    }
}

#[tokio::test]
async fn opaque_listener_delete_accepts_plain_text() {
    opaque_child_deletes_accept_plain_text_case(false).await;
}

#[tokio::test]
async fn opaque_pool_delete_accepts_plain_text() {
    opaque_child_deletes_accept_plain_text_case(true).await;
}
