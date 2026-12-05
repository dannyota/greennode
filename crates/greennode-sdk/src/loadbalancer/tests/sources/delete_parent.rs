use super::*;

#[tokio::test]
async fn delete_load_balancer_settlement_rechecks_deleting_preflight_and_continuation() {
    let server = delete_fixture::server(vec![
        lb("DELETING", "package-1", true),
        response("404 Not Found", "{}"),
    ]);
    let failure = locked_rotating(&server, 5)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_polls(&server, false, 0);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = delete_fixture::server(vec![
        lb("DELETING", "package-1", true),
        lb("DELETING", "package-1", false),
        response("404 Not Found", "{}"),
    ]);
    let failure = locked_rotating(&server, 6)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_polls(&server, false, 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = delete_fixture::server(vec![
        lb("CREATED", "package-1", false),
        response("202 Accepted", ""),
        lb("DELETING", "package-1", true),
        response("404 Not Found", "{}"),
    ]);
    let failure = locked_rotating(&server, 9)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_polls(&server, true, 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));

    let server = delete_fixture::server(vec![
        lb("ERROR", "package-1", true),
        response("202 Accepted", ""),
        lb("ERROR", "package-1", false),
        response("404 Not Found", "{}"),
    ]);
    let failure = locked_rotating(&server, 9)
        .delete_load_balancer(&RequestContext::new().0, delete_input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_polls(&server, true, 1);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
}
