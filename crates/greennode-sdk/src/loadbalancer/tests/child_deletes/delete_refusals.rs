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
    assert_eq!(server.requests(), 3);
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
    assert_eq!(server.requests(), 3);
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
    assert_eq!(server.requests(), 3);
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
    assert_eq!(server.requests(), 3);
}
