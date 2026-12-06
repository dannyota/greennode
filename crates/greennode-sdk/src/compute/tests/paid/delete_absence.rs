use super::*;

#[tokio::test]
async fn delete_server_reports_observed_preflight_absence() {
    let server = locked_server(vec![http(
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
    assert_server_requests(&server, false, false, false, false);
}

#[tokio::test]
async fn delete_server_rejects_unproven_preflight_404() {
    let server = locked_server(vec![http("404 Not Found", "{}")]);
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
    assert_server_requests(&server, false, false, false, false);
}

#[tokio::test]
async fn delete_server_rejects_unproven_preflight_404_when_truncated() {
    let server = locked_server(vec![crate::wire::test_server::Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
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
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), crate::WriteDispatch::NotSent);
    assert_server_requests(&server, false, false, false, false);
}

#[tokio::test]
async fn delete_server_rejects_unproven_delete_404() {
    let server = locked_server(vec![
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
    assert_server_requests(&server, true, true, false, false);
}

#[tokio::test]
async fn delete_server_refuses_redirect() {
    let server = locked_server(vec![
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
    assert_server_requests(&server, true, true, false, false);
}

#[tokio::test]
async fn delete_server_rejects_unproven_confirmation_404() {
    let server = locked_server(vec![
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
    assert_server_requests(&server, true, true, true, false);
}

#[tokio::test]
async fn retained_volume_accepts_empty_object() {
    let server = locked_server(vec![
        response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
        response(r#"[{"uuid":"vol-data"}]"#),
        http("202 Accepted", ""),
        http(
            "404 Not Found",
            r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
        ),
        response("{}"),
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
}

#[tokio::test]
async fn retained_volume_keeps_id_when_caller_probe_fails() {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    for status in ["403 Forbidden", "500 Internal Server Error"] {
        let server = TestServer::start(vec![
            response(caller),
            response(projects),
            response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
            response(r#"[{"uuid":"vol-data"}]"#),
            response(caller),
            response(projects),
            http("202 Accepted", ""),
            http(
                "404 Not Found",
                r#"{"message":"The server server-1 was not found in the requested project inventory"}"#,
            ),
            http(status, "{}"),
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
        let heads = server.heads();
        assert_eq!(heads.len(), 9);
        assert!(heads[8].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    }
}

#[tokio::test]
async fn retained_volume_decision_verifies_identity() {
    let server = locked_server(vec![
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
    let heads = server.heads();
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
            .count(),
        3
    );
    assert_eq!(
        heads
            .iter()
            .filter(|head| head.starts_with(b"GET /v1/projects "))
            .count(),
        3
    );
}

#[tokio::test]
async fn delete_server_does_not_drop_volume_on_unproven_404() {
    let server = locked_server(vec![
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
    assert_server_requests(&server, true, true, true, true);
}

#[tokio::test]
async fn delete_rejects_reflected_credential_in_server_detail_before_volume_listing() {
    let server = locked_server(vec![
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
    assert_server_requests(&server, false, false, false, false);
}

#[tokio::test]
async fn delete_server_rejects_reflected_acknowledgement() {
    for no_wait in [true, false] {
        let server = locked_server(vec![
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
        assert_server_requests(&server, true, true, false, false);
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
        let server = locked_server(replies);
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
        assert_server_requests(&server, true, true, !no_wait, false);
    }
}

pub(super) fn locked_server(responses: Vec<Response>) -> TestServer {
    TestServer::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        )),
    )
}

pub(super) fn client(server: &TestServer) -> Client {
    client_with_token(server, CANARY)
}

pub(super) fn client_with_token(server: &TestServer, token: &str) -> Client {
    client_with_options(
        server,
        ConfigOptions::default().with_static_token(Secret::new(token)),
    )
}

pub(super) fn client_with_options(server: &TestServer, options: ConfigOptions) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = options
        .with_region("hcm-3".into())
        .with_project_id("project-1".into());
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

pub(super) fn assert_server_requests(
    server: &TestServer,
    inventory: bool,
    write: bool,
    confirmation: bool,
    retained: bool,
) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/servers/server-1 ",
    ];
    if inventory {
        expected.push("GET /v2/project-1/volumes/servers/server-1 ");
    }
    if write {
        expected.extend([
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "DELETE /v2/project-1/servers/server-1 ",
        ]);
    }
    if confirmation {
        expected.push("GET /v2/project-1/servers/server-1 ");
    }
    if retained {
        expected.extend([
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /v1/projects ",
            "GET /v2/project-1/volumes/vol-data ",
        ]);
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

pub(super) fn assert_kept_requests(server: &TestServer, second_volume: bool, reprobed: bool) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/servers/server-1 ",
        "GET /v2/project-1/volumes/servers/server-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "DELETE /v2/project-1/servers/server-1 ",
        "GET /v2/project-1/servers/server-1 ",
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /v1/projects ",
        "GET /v2/project-1/volumes/vol-a ",
    ];
    if reprobed {
        expected.extend(["GET /accounts-api/v1/auth/userinfo ", "GET /v1/projects "]);
    }
    if second_volume {
        expected.push("GET /v2/project-1/volumes/vol-b ");
    }
    let heads = server.heads();
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}
