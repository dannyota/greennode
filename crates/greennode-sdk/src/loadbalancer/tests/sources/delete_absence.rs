use super::*;

#[tokio::test]
async fn delete_load_balancer_rejects_unproven_preflight_404() {
    let server = Server::start(vec![response("404 Not Found", "{}")]);
    let failure = rotating(&server, 5)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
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
async fn delete_load_balancer_rejects_invalid_preflight_progress() {
    let server = Server::start(vec![lb("bad", "package-1", false)]);
    let failure = rotating(&server, 5)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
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
async fn delete_load_balancer_refuses_redirect() {
    let server = Server::start(vec![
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
    let failure = rotating(&server, 5)
        .delete_load_balancer(&RequestContext::new().0, delete_input(true))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.error().api_error().unwrap().status(), Some(302));
    assert_eq!(server.requests(), 2);
}
