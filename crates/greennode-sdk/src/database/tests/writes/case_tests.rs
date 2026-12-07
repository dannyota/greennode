use super::*;

async fn unicode_create(catalog: &str, detail: &str) {
    let mut replies = catalogs();
    replies[0] = response("200 OK", catalog.as_bytes());
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(response("200 OK", detail.as_bytes()));
    let server = delete_absence::locked_server(replies);
    let result = fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await;
    assert!(
        result.is_ok(),
        "class={:?}, requests={}",
        result.as_ref().err().map(|failure| (
            failure.error().class(),
            failure.error().api_error().map(|api| api.code().to_owned())
        )),
        server.requests()
    );
    assert_eq!(server.requests(), 8);
}

#[tokio::test]
async fn create_confirmation_stops_on_truncated_database_response() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1"}]}"#,
    ));
    replies.push(Response::RawClose(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
    ));
    let server = Server::start(replies);
    let failure = fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 7);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn create_catalog_engine_uses_go_fold() {
    let mut replies = catalogs();
    replies[0] = response(
        "200 OK",
        r#"{"code":200,"data":[{"type":"MyſQL","version":"8.0"}]}"#.as_bytes(),
    );
    let server = Server::start(replies);
    let failure = fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(failure.error().has_class(ErrorClass::InvalidInput));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn create_status_uses_go_upper() {
    let detail = std::str::from_utf8(DETAIL)
        .unwrap()
        .replace("ACTIVE", "ACTıVE");
    unicode_create(
        r#"{"code":200,"data":[{"type":"MySQL","version":"8.0"}]}"#,
        &detail,
    )
    .await;
}

#[tokio::test]
async fn create_confirmed_engine_uses_go_fold() {
    let detail = std::str::from_utf8(DETAIL)
        .unwrap()
        .replace("MySQL", "MyſQL");
    unicode_create(
        r#"{"code":200,"data":[{"type":"MySQL","version":"8.0"}]}"#,
        &detail,
    )
    .await;
}

#[tokio::test]
async fn delete_engine_guard_uses_go_fold() {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    let detail = std::str::from_utf8(DETAIL)
        .unwrap()
        .replace("MySQL", "MyſQL");
    replies[0] = response("200 OK", detail.as_bytes());
    replies.push(response("204 No Content", b""));
    replies.push(database_absent());
    let server = delete_absence::locked_server(replies);
    assert!(
        delete_absence::fixture(&server)
            .delete_database_instance(
                &RequestContext::new().0,
                DeleteDatabaseInstanceInput::new("db-1")
            )
            .await
            .is_ok()
    );
    delete_absence::assert_database_requests(&server, true, true);
}

#[tokio::test]
async fn rejected_field_uses_go_lowercase() {
    let mut replies = catalogs();
    replies.push(response(
        "400 Bad Request",
        r#"{"fieldError":[{"field":"volumeSİZE"}]}"#.as_bytes(),
    ));
    let server = Server::start(replies);
    let failure = fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().message(),
        "invalid input rejected by the API: StorageSize"
    );
}
