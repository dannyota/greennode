use super::*;

#[tokio::test]
async fn delete_server_reports_observed_preflight_absence() {
    let server = TestServer::start(vec![http(
        "404 Not Found",
        r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
    )]);
    let failure = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                no_wait: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_server_rejects_unproven_preflight_404() {
    let server = TestServer::start(vec![http("404 Not Found", "{}")]);
    let failure = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                no_wait: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_server_rejects_unproven_delete_404() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"uuid":"server-1"}}"#),
        response("[]"),
        http("404 Not Found", "{}"),
    ]);
    let failure = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                no_wait: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn delete_server_refuses_redirect() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"uuid":"server-1"}}"#),
        response("[]"),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let failure = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                no_wait: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn delete_server_rejects_unproven_confirmation_404() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
        response("[]"),
        http("202 Accepted", ""),
        http("404 Not Found", "{}"),
    ]);
    let failure = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn delete_server_does_not_drop_volume_on_unproven_404() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
        response(r#"[{"uuid":"vol-data"}]"#),
        http("202 Accepted", ""),
        http(
            "404 Not Found",
            r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
        ),
        http("404 Not Found", "{}"),
    ]);
    let output = client(&server)
        .delete_server(
            &RequestContext::new().0,
            DeleteServerInput {
                server_id: "server-1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(output.kept_volume_ids, ["vol-data"]);
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn delete_rejects_reflected_credential_in_server_detail_before_volume_listing() {
    let server = TestServer::start(vec![
        response(r#"{"data":{"uuid":"server-1","name":"toy%2Dsecret"}}"#),
        response("[]"),
        http("202 Accepted", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .delete_server(
            &ctx,
            DeleteServerInput {
                server_id: "server-1".into(),
                no_wait: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_eq!(server.heads().len(), 1);
}

#[tokio::test]
async fn delete_server_rejects_reflected_acknowledgement() {
    for no_wait in [true, false] {
        let server = TestServer::start(vec![
            response(r#"{"data":{"uuid":"server-1"}}"#),
            response("[]"),
            http("202 Accepted", CANARY),
        ]);
        let failure = client(&server)
            .delete_server(
                &RequestContext::new().0,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    no_wait,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn delete_server_accepts_clean_plain_text_acknowledgement() {
    for no_wait in [true, false] {
        let mut replies = vec![
            response(r#"{"data":{"uuid":"server-1"}}"#),
            response("[]"),
            http("202 Accepted", "accepted"),
        ];
        if !no_wait {
            replies.push(http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ));
        }
        let server = TestServer::start(replies);
        let result = client(&server)
            .delete_server(
                &RequestContext::new().0,
                DeleteServerInput {
                    server_id: "server-1".into(),
                    no_wait,
                    ..Default::default()
                },
            )
            .await;
        assert!(result.is_ok());
        assert_eq!(server.requests(), if no_wait { 3 } else { 4 });
    }
}
