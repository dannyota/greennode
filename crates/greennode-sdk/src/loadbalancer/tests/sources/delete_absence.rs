use super::*;

#[tokio::test]
async fn delete_load_balancer_rejects_unproven_preflight_404() {
    let server = delete_fixture::server(vec![response("404 Not Found", "{}")]);
    let failure = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_parent_requests(&server, false, false);
}

#[tokio::test]
async fn delete_load_balancer_rejects_unproven_preflight_404_when_truncated() {
    let server = delete_fixture::server(vec![crate::wire::test_server::Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
    )]);
    let failure = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_parent_requests(&server, false, false);
}

#[tokio::test]
async fn delete_load_balancer_rejects_invalid_preflight_progress() {
    let server = delete_fixture::server(vec![lb("bad", "package-1", false)]);
    let failure = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_parent_requests(&server, false, false);
}

#[tokio::test]
async fn delete_load_balancer_refuses_redirect() {
    let server = delete_fixture::server(vec![
        lb("CREATED", "package-1", false),
        Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let failure = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    delete_fixture::assert_parent_requests(&server, true, false);
}
