use super::*;

#[tokio::test]
async fn delete_does_not_settle_on_unproven_confirmation_404() {
    let server = locked_server(vec![
        response(AVAILABLE),
        reply(ACCEPTED, ""),
        reply("404 Not Found", "{}"),
    ]);
    let options = crate::ConfigOptions::default().with_static_token(crate::Secret::new("404"));
    let client = volume_with_options(&server, options, true);
    let (ctx, _) = RequestContext::new();
    let result = client
        .delete_volume(
            &ctx,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: false,
            },
        )
        .await;
    assert_volume_requests(&server, true, true);
    assert!(
        result
            .unwrap_err()
            .error()
            .has_identity(ErrorClass::NotSettled)
    );
}

#[tokio::test]
async fn delete_volume_refuses_redirect() {
    let server = locked_server(vec![
        response(AVAILABLE),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    assert_volume_requests(&server, true, false);
}

#[tokio::test]
async fn delete_refuses_unproven_write_404() {
    let server = locked_server(vec![response(AVAILABLE), reply("404 Not Found", "{}")]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_volume_requests(&server, true, false);
}

#[tokio::test]
async fn delete_refuses_unproven_preflight_404() {
    let server = locked_server(vec![reply("404 Not Found", "{}")]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_volume_requests(&server, false, false);
}

#[tokio::test]
async fn delete_refuses_unproven_preflight_404_when_truncated() {
    let server = locked_server(vec![crate::wire::test_server::Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
    )]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_volume_requests(&server, false, false);
}

#[tokio::test]
async fn delete_reports_observed_preflight_absence() {
    let server = locked_server(vec![reply(
        "404 Not Found",
        r#"{"message":"The volume volume-1 was not found in the requested project inventory"}"#,
    )]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: true,
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "resource not found"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_volume_requests(&server, false, false);
}

#[tokio::test]
async fn delete_settles_on_observed_volume_absence() {
    let server = locked_server(vec![
        response(AVAILABLE),
        reply(ACCEPTED, ""),
        reply(
            "404 Not Found",
            r#"{"message":"The volume volume-1 was not found in the requested project inventory"}"#,
        ),
    ]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap();
    assert_volume_requests(&server, true, true);
}

#[tokio::test]
async fn opaque_volume_delete_accepts_plain_text() {
    let server = locked_server(vec![response(AVAILABLE), reply(ACCEPTED, "accepted")]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    assert!(
        client
            .delete_volume(
                &RequestContext::new().0,
                DeleteVolumeInput {
                    volume_id: "volume-1".into(),
                    no_wait: true
                }
            )
            .await
            .is_ok()
    );
    assert_volume_requests(&server, true, false);
}

pub(super) fn locked_server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(
        responses,
        "/accounts-api/v1/auth/userinfo",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#,
        Some((
            "/server/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"han-1"}]}"#,
        )),
    )
}

pub(super) fn volume_with_options(
    server: &Server,
    options: crate::ConfigOptions,
    project: bool,
) -> Client {
    use crate::testing::{Product, with_write_loopback};
    let options = if project {
        options.with_project_id("project-1".into())
    } else {
        options
    };
    let options =
        options
            .with_region("han-1".into())
            .with_endpoint_overrides(crate::EndpointOverrides {
                vserver: Some(format!("{}/server/", server.origin)),
                portal: Some(format!("{}/portal/", server.origin)),
                ..Default::default()
            });
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Portal, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&crate::Config::new(options).unwrap())
}

pub(super) fn assert_volume_requests(server: &Server, write: bool, confirmation: bool) {
    let mut expected = vec![
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /server/v1/projects ",
        "GET /server/v2/project-1/volumes/volume-1 ",
    ];
    if write {
        expected.extend([
            "GET /accounts-api/v1/auth/userinfo ",
            "GET /server/v1/projects ",
            "DELETE /server/v2/project-1/volumes/volume-1 ",
        ]);
    }
    if confirmation {
        expected.push("GET /server/v2/project-1/volumes/volume-1 ");
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

#[tokio::test]
async fn truncated_volume_delete_confirmation_stays_unsettled() {
    let server = locked_server(vec![
        response(AVAILABLE),
        reply(ACCEPTED, ""),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let client = volume_with_options(
        &server,
        crate::ConfigOptions::default().with_static_token(crate::Secret::new("toy-bearer")),
        true,
    );
    let failure = client
        .delete_volume(
            &RequestContext::new().0,
            DeleteVolumeInput {
                volume_id: "volume-1".into(),
                no_wait: false,
            },
        )
        .await
        .unwrap_err();
    assert_volume_requests(&server, true, true);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}
