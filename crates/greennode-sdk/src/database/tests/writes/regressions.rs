use super::*;

#[tokio::test]
async fn delete_rejects_non_array_acknowledgement_data_without_polling() {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.extend([
        response("200 OK", br#"{"data":{"x":1}}"#),
        database_absent(),
    ]);
    let server = delete_absence::locked_server(replies);
    let result = delete_absence::fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await;
    let failure = result.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_absence::assert_database_requests(&server, true, false);
}

#[tokio::test]
async fn create_rejects_noncanonical_nested_acknowledgement_key() {
    let mut replies = catalogs();
    replies.push(response(
        "200 OK",
        br#"{"code":200,"data":[{"resourceId":"db-1","extra":{"Name":"small"}}]}"#,
    ));
    replies.push(response("200 OK", DETAIL));
    let server = Server::start(replies);
    let failure = fixture(&server)
        .create_database_instance(&RequestContext::new().0, create_input())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn delete_accepts_valid_acknowledgement_and_honors_rejection() {
    for (reply, accepted) in [
        (br#"{"data":[{"success":true}]}"#.as_slice(), true),
        (
            br#"{"data":null,"extra":{"Success":true}}"#.as_slice(),
            true,
        ),
        (br#"{"data":[{"success":false}]}"#.as_slice(), false),
    ] {
        let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
        replies.extend([response("200 OK", reply), database_absent()]);
        let server = delete_absence::locked_server(replies);
        let result = delete_absence::fixture(&server)
            .delete_database_instance(
                &RequestContext::new().0,
                DeleteDatabaseInstanceInput::new("db-1"),
            )
            .await;
        if accepted {
            assert!(result.unwrap().deleted);
        } else {
            assert_eq!(
                result.unwrap_err().error().api_error().unwrap().code(),
                "DeleteRejected"
            );
        }
        delete_absence::assert_database_requests(&server, true, accepted);
    }
}

async fn assert_delete_acknowledgement_unsettled(body: &[u8]) {
    let mut replies = delete_reads(br#"{"code":200,"data":[]}"#);
    replies.extend([response("200 OK", body), database_absent()]);
    let server = delete_absence::locked_server(replies);
    let failure = delete_absence::fixture(&server)
        .delete_database_instance(
            &RequestContext::new().0,
            DeleteDatabaseInstanceInput::new("db-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_absence::assert_database_requests(&server, true, false);
}

#[tokio::test]
async fn delete_rejects_noncanonical_success_in_acknowledgement() {
    assert_delete_acknowledgement_unsettled(br#"{"data":[{"Success":true}]}"#).await;
}

#[tokio::test]
async fn delete_rejects_noncanonical_data_in_acknowledgement() {
    assert_delete_acknowledgement_unsettled(br#"{"Data":[]}"#).await;
}

#[tokio::test]
async fn delete_rejects_null_acknowledgement() {
    assert_delete_acknowledgement_unsettled(b"null").await;
}

#[tokio::test]
async fn delete_rejects_invalid_unicode_in_acknowledgement() {
    assert_delete_acknowledgement_unsettled(br#"{"note":"\ud800"}"#).await;
}

#[tokio::test]
async fn delete_rejects_invalid_utf8_in_acknowledgement() {
    assert_delete_acknowledgement_unsettled(b"{\"note\":\"\xff\"}").await;
}

#[tokio::test]
async fn delete_rejects_unicode_case_variant_in_acknowledgement() {
    assert_delete_acknowledgement_unsettled(r#"{"data":[{"ſuccess":true}]}"#.as_bytes()).await;
}
