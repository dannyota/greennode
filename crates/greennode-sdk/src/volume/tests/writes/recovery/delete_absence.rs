use super::*;

#[tokio::test]
async fn delete_does_not_settle_on_unproven_confirmation_404() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
    assert!(
        result
            .unwrap_err()
            .error()
            .has_identity(ErrorClass::NotSettled)
    );
}

#[tokio::test]
async fn delete_volume_refuses_redirect() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn delete_refuses_unproven_write_404() {
    let server = Server::start(vec![response(AVAILABLE), reply("404 Not Found", "{}")]);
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
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn delete_refuses_unproven_preflight_404() {
    let server = Server::start(vec![reply("404 Not Found", "{}")]);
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
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_reports_observed_preflight_absence() {
    let server = Server::start(vec![reply(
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
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_settles_on_observed_volume_absence() {
    let server = Server::start(vec![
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
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn opaque_volume_delete_accepts_plain_text() {
    let server = Server::start(vec![response(AVAILABLE), reply(ACCEPTED, "accepted")]);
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
}
