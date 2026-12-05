use super::*;

#[tokio::test]
async fn delete_rejects_unproven_database_preflight_404() {
    let server = Server::start(vec![response("404 Not Found", b"{}")]);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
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
async fn database_delete_404_is_unconfirmed() {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.push(response("404 Not Found", b"{}"));
    let server = Server::start(replies);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn delete_reports_observed_database_preflight_absence() {
    let server = Server::start(vec![database_absent()]);
    let failure = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_confirms_observed_database_absence() {
    let body = br#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"typeError":null,"action":null,"request":null}]}"#;
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.extend([
        response("204 No Content", b""),
        Response::Http {
            status: "404 Not Found".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.to_vec(),
        },
    ]);
    let server = Server::start(replies);
    let output = fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap();
    assert!(output.deleted);
    assert_eq!(server.requests(), 7);
}
