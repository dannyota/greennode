use super::*;

#[tokio::test]
async fn load_balancer_delete_reports_preflight_absence_without_sending() {
    let server = delete_fixture::server(vec![response(
        "404 Not Found",
        r#"{"message":"The load balancer lb-1 was not found in the requested project inventory"}"#,
    )]);
    let client = delete_fixture::client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let error = client
        .delete_load_balancer(&ctx, delete_input(false))
        .await
        .unwrap_err();
    assert!(error.error().has_class(ErrorClass::NotFound));
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_parent_requests(&server, false, false);
}

pub(super) fn delete_input(no_wait: bool) -> DeleteLoadBalancerInput {
    DeleteLoadBalancerInput {
        load_balancer_id: "lb-1".into(),
        no_wait,
    }
}

pub(super) fn lb_status(status: &str) -> Response {
    response(
        "200 OK",
        format!(r#"{{"data":{{"uuid":"lb-1","progressStatus":"{status}"}}}}"#),
    )
}

#[tokio::test]
async fn load_balancer_delete_skips_an_in_progress_delete_and_obeys_no_wait() {
    for (status, methods) in [("DELETING", &[][..]), ("ERROR", &["DELETE"][..])] {
        let mut replies = vec![lb_status(status)];
        replies.extend(methods.iter().map(|_| response("202 Accepted", "")));
        let server = delete_fixture::server(replies);
        let client = delete_fixture::client(&server, CANARY);
        let (ctx, _) = RequestContext::new();
        client
            .delete_load_balancer(&ctx, delete_input(true))
            .await
            .unwrap();
        delete_fixture::assert_parent_requests(&server, !methods.is_empty(), false);
    }
}

#[tokio::test]
async fn load_balancer_delete_cannot_confirm_an_oversized_404() {
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", ""),
        Server::oversized("404 Not Found"),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&ctx, delete_input(false))
        .await;
    let failure = result.unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_some());
    assert_eq!(
        failure.error().http_status(),
        Some(http::StatusCode::NOT_FOUND)
    );
    delete_fixture::assert_parent_requests(&server, true, true);
}

#[tokio::test]
async fn load_balancer_delete_retries_the_delete_before_polling() {
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("502 Bad Gateway", "{}"),
        response("202 Accepted", ""),
        response(
            "404 Not Found",
            r#"{"message":"The load balancer lb-1 was not found in the requested project inventory"}"#,
        ),
    ]);
    let client = delete_fixture::client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    client
        .delete_load_balancer(&ctx, delete_input(false))
        .await
        .unwrap();
    delete_fixture::assert_parent_retry_requests(&server);
}

#[tokio::test]
async fn waiting_for_an_existing_delete_preserves_this_calls_dispatch_state() {
    let server =
        delete_fixture::server(vec![lb_status("DELETING"), response("403 Forbidden", "{}")]);
    let client = delete_fixture::client(&server, CANARY);
    let (ctx, _) = RequestContext::new();
    let error = client
        .delete_load_balancer(&ctx, delete_input(false))
        .await
        .unwrap_err();
    assert!(error.error().has_class(ErrorClass::NotSettled));
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_parent_requests(&server, false, true);
}
