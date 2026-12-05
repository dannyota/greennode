use super::*;

#[tokio::test]
async fn delete_no_wait_rejects_array_acknowledgement() {
    let server = Server::start(vec![
        response("200 OK", CALLER),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("200 OK", CALLER),
        response("202 Accepted", "[]"),
    ]);
    let mut input = DeleteClusterInput::new("cluster-1");
    input.no_wait = true;
    let failure = test_client(&server, "hcm-3", BEARER)
        .delete_cluster_inner(&RequestContext::new().0, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn delete_no_wait_accepts_object_acknowledgement() {
    let server = Server::start(vec![
        response("200 OK", CALLER),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("200 OK", CALLER),
        response("202 Accepted", "{}"),
    ]);
    let mut input = DeleteClusterInput::new("cluster-1");
    input.no_wait = true;
    let output = test_client(&server, "hcm-3", BEARER)
        .delete_cluster_inner(&RequestContext::new().0, input)
        .await
        .unwrap();
    assert!(!output.deleted);
    assert_eq!(server.requests(), 4);
}
