use super::*;

#[tokio::test]
async fn delete_settlement_distinguishes_cancellation_poll_failure_and_bound() {
    let (arrived, poll_started) = tokio::sync::oneshot::channel();
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", ""),
        Response::StallBeforeHead(arrived),
    ]);
    let (ctx, cancel) = RequestContext::new();
    let service = delete_fixture::client(&server, CANARY);
    let (result, ()) = tokio::join!(
        service.delete_load_balancer(&ctx, delete_input(false)),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), poll_started)
                .await
                .expect("confirmation request did not reach the fixture")
                .unwrap();
            cancel.cancel();
        }
    );
    let cancelled = result.unwrap_err();
    delete_fixture::assert_parent_requests(&server, true, true);

    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", ""),
        response("403 Forbidden", r#"{"message":"poll denied"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let refused = delete_fixture::client(&server, CANARY)
        .delete_load_balancer(&ctx, delete_input(false))
        .await
        .unwrap_err();
    delete_fixture::assert_parent_requests(&server, true, true);

    let (arrived, poll_started) = tokio::sync::oneshot::channel();
    let server = delete_fixture::server(vec![
        lb_status("CREATED"),
        response("202 Accepted", ""),
        Response::StallBeforeHead(arrived),
    ]);
    let service = delete_fixture::client(&server, CANARY);
    let (result, ()) = tokio::join!(
        service.delete_load_balancer(&ctx, delete_input(false)),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), poll_started)
                .await
                .expect("confirmation request did not reach the fixture")
                .unwrap();
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(15 * 60)).await;
        }
    );
    let expired = result.unwrap_err();
    delete_fixture::assert_parent_requests(&server, true, true);

    for (error, message) in [
        (&cancelled, "cancelled"),
        (&refused, "poll denied"),
        (&expired, "did not reach 404 within 15m0s"),
    ] {
        assert!(error.error().has_class(ErrorClass::NotSettled));
        assert!(
            error
                .error()
                .detail::<crate::RecoveryAdvice>()
                .unwrap()
                .message()
                .contains(message),
            "missing settlement reason {message}"
        );
    }
    assert!(cancelled.error().has_class(ErrorClass::Cancelled));
    assert_eq!(refused.error().api_error().unwrap().status(), Some(403));
    assert!(expired.error().has_class(ErrorClass::DeadlineExceeded));
}
