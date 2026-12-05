use super::*;

#[tokio::test]
async fn delete_rejects_unproven_preflight_and_confirmation_404() {
    for after_delete in [false, true] {
        let mut responses = vec![response("200 OK", CALLER)];
        if after_delete {
            responses.push(response(
                "200 OK",
                r#"{"id":"cluster-1","status":"ACTIVE"}"#,
            ));
            responses.push(response("200 OK", CALLER));
            responses.push(response("202 Accepted", ""));
        }
        responses.push(response("404 Not Found", "proxy error"));
        let server = Server::start(responses);
        let failure = test_client(&server, "hcm-3", BEARER)
            .delete_cluster_inner(
                &RequestContext::new().0,
                DeleteClusterInput::new("cluster-1"),
            )
            .await
            .unwrap_err();
        assert_eq!(server.requests(), if after_delete { 5 } else { 2 });
        if after_delete {
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(!failure.partial().unwrap().deleted);
        } else {
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        }
    }
}

#[tokio::test]
async fn delete_rejects_empty_confirmation_with_content_type() {
    let server = Server::start(vec![
        response("200 OK", CALLER),
        response("200 OK", r#"{"id":"cluster-1","status":"ACTIVE"}"#),
        response("200 OK", CALLER),
        response("202 Accepted", ""),
        Response::Http {
            status: "404 Not Found".into(),
            headers: vec![
                ("Content-Length".into(), "0".into()),
                ("Content-Type".into(), "text/plain".into()),
            ],
            body: Vec::new(),
        },
    ]);
    let failure = test_client(&server, "hcm-3", BEARER)
        .delete_cluster_inner(
            &RequestContext::new().0,
            DeleteClusterInput::new("cluster-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(server.requests(), 5);
}
