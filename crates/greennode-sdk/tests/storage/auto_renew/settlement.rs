use super::*;

#[tokio::test]
async fn joins_the_sanitized_baseline_fixtures() {
    let resources_fixture = include_str!("../../../src/billing/fixtures/ListResources.json");
    for (index, project) in [
        include_str!("../../fixtures/storage/project_auto_renew_manual.json"),
        include_str!("../../fixtures/storage/project_auto_renew_enabled.json"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut billing: serde_json::Value = serde_json::from_str(resources_fixture).unwrap();
        let mut resource = billing["data"]["data"][index].clone();
        resource["artifactId"] = "new-1".into();
        billing["data"]["data"] = serde_json::Value::Array(vec![resource]);
        let server = Server::start(
            [
                response(REGIONS),
                response(project),
                response(&billing.to_string()),
            ]
            .into_iter()
            .chain(quote(GOLD_QUOTE))
            .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let out = renewal_client(&server)
            .get_project_auto_renew(&ctx, GetProjectAutoRenewInput::new("new-1"))
            .await
            .unwrap();
        let state = out.state.unwrap();
        assert_eq!(state.enabled, Some(index != 0));
        assert_eq!(state.monthly_price, Some(30000.0));
        assert_eq!(state.end_billing_time, 1890000000000);
    }
}

#[tokio::test]
async fn cancellation_after_dispatch_keeps_the_uncertain_write() {
    let (received, waiting) = tokio::sync::oneshot::channel();
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([response(ACCOUNT), Response::StallBeforeHead(received)])
            .collect(),
    );
    let (ctx, cancel) = RequestContext::new();
    let client = renewal_client(&server);
    let (result, ()) = tokio::join!(
        client.put_project_auto_renew(&ctx, put(false, None, 0.0)),
        async {
            waiting.await.unwrap();
            cancel.cancel();
        }
    );
    let failure = result.unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(failure.error().has_identity(ErrorClass::Cancelled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!failure.partial().unwrap().changed);
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn malformed_account_identity_stops_before_put() {
    for body in [
        r#"{"code":200,"data":{"accountId":12580,"userId":46000}}"#,
        r#"{"code":200,"data":{"accountId":null,"userId":12580}}"#,
        r#"{"code":200,"data":{"accountId":12580,"userId":1.5}}"#,
        r#"{"code":200,"data":{"accountId":46000,"accountId":12580}}"#,
        r#"{"code":200,"data":{}}"#,
    ] {
        let server = Server::start(
            [response(REGIONS)]
                .into_iter()
                .chain(observation(Some(1)))
                .chain([response(body)])
                .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(false, None, 0.0))
            .await
            .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert!(
            api.operation() == "billingresources.GetAccount",
            "unexpected operation for account lookup failure"
        );
        assert!(
            api.code() == "InvalidResponse",
            "unexpected account lookup API code"
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 4);
    }
}

#[tokio::test]
async fn ambiguous_put_responses_reconcile_once_without_following_a_redirect() {
    for reply in [
        status_response("500 Internal Server Error", "{}"),
        status_response("503 Service Unavailable", "{}"),
        Response::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /unexpected\r\nContent-Length: 0\r\n\r\n".to_vec()),
        response(r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":null}}"#),
        response(r#"{"code":200,"data":{"successAll":false,"successAll":true,"errorAutoRenewResources":[]}}"#),
    ] {
        let server = Server::start([response(REGIONS)].into_iter().chain(observation(Some(1)))
            .chain([response(ACCOUNT), reply]).chain(observation(None)).collect());
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server).put_project_auto_renew(&ctx, put(false, None, 0.0)).await.unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
        let out = failure.partial().unwrap();
        assert!(!out.changed);
        assert_eq!(out.state.as_ref().unwrap().enabled, Some(false));
        assert_eq!(server.requests(), 7);
    }
}

#[tokio::test]
async fn billing_override_keeps_account_diagnostics_and_token_private() {
    let [projects, resource] = observation(Some(1));
    let storage = Server::start(vec![response(REGIONS), projects]);
    let token = "toy-renewal-private-token";
    let id = "12580";
    let reply = format!(r#"{{"code":"{id} {token}","message":"{id} {token}"}}"#);
    let billing = Server::start(vec![
        resource,
        response(ACCOUNT),
        status_response("403 Forbidden", &reply),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(token));
    let options = with_product_loopback(Product::Storage, options, &storage);
    let options = with_product_loopback(Product::Billing, options, &billing);
    let client = Client::new(&Config::new(with_clock(options, retry_clock())).unwrap());
    let (ctx, _) = RequestContext::new();
    let failure = client
        .put_project_auto_renew(&ctx, put(false, None, 0.0))
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::PermissionDenied));
    let diagnostics = format!("{} {failure:?}", failure.error());
    for canary in [token, id, "portal-user-id"] {
        assert!(!diagnostics.contains(canary));
    }
    assert_eq!(storage.requests(), 2);
    assert_eq!(billing.requests(), 3);
}

fn refreshing_client(server: &Server) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
    let options = with_product_loopback(Product::Storage, options, server);
    let options = with_product_loopback(Product::Billing, options, server);
    Client::new(&Config::new(with_clock(options, retry_clock())).unwrap())
}

#[tokio::test]
async fn refreshed_bearer_in_rejection_keeps_the_outcome_unsettled() {
    let rejected = REJECTED.replace("{\"code\":", "{\"trace\":\"abc\",\"code\":");
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([
                response(ACCOUNT),
                response(&rejected),
                status_response("401 Unauthorized", "{}"),
            ])
            .chain(observation(Some(1)))
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let failure = refreshing_client(&server)
        .put_project_auto_renew(&ctx, put(false, None, 0.0))
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn refresh_rechecks_continuation_receipts_until_an_observation_supersedes_them() {
    for (disagrees, superseded) in [(false, false), (true, false), (false, true)] {
        let [_, resource] = observation(if disagrees { None } else { Some(1) });
        let active = PROJECT.replace(
            r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
            r#""enableAutoRenew":true,"autoRenewPeriod":1,"trace":"abc""#,
        );
        let mut replies = [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([
                response(ACCOUNT),
                response(ACCEPTED),
                projects(&active),
                resource,
            ])
            .collect::<Vec<_>>();
        if superseded {
            replies.extend(observation(Some(1)));
        }
        replies.push(status_response("401 Unauthorized", "{}"));
        let attempted = replies.len();
        replies.extend(observation(None));
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let result = refreshing_client(&server)
            .put_project_auto_renew(&ctx, put(false, None, 0.0))
            .await;
        if superseded {
            assert!(result.unwrap().changed);
            assert_eq!(server.requests(), attempted + 2);
        } else {
            let failure = result.expect_err("reconciliation relied on a revoked prior inventory");
            assert!(failure.error().has_identity(ErrorClass::NotSettled));
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(server.requests(), attempted);
        }
    }
}

#[tokio::test]
async fn caller_deadline_during_confirmation_pause_keeps_its_identity() {
    use greennode_sdk::{Clock, testing::ResponseBodyClock};
    use std::time::Duration;

    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([response(ACCOUNT), response(ACCEPTED)])
            .chain(observation(Some(1)))
            .collect(),
    );
    let clock = Arc::new(ResponseBodyClock::new());
    let client = renewal_client_with_clock(&server, clock.clone());
    let (ctx, _) = RequestContext::new();
    let deadline = Duration::from_millis(2500);
    let ctx = ctx.child_with_deadline(clock.monotonic_now() + deadline);
    let (result, ()) = tokio::join!(
        client.put_project_auto_renew(&ctx, put(false, None, 0.0)),
        async {
            clock.wait_for_sleep(Duration::from_secs(2)).await;
            clock.advance(deadline);
        }
    );
    let failure = result.unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(failure.error().has_identity(ErrorClass::DeadlineExceeded));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn project_pricing_guard_refusal_is_a_quote_failure() {
    let catalogue = PROJECT_TYPES.replacen('{', r#"{"trace":"abc","#, 1);
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(None))
            .chain([
                response(&catalogue),
                status_response("401 Unauthorized", "{}"),
            ])
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let output = refreshing_client(&server)
        .get_project_auto_renew(&ctx, GetProjectAutoRenewInput::new("project-1"))
        .await
        .unwrap();
    assert!(
        output.state.unwrap().price_error_code == "QuoteFailed",
        "unexpected price error code for a refused quote guard"
    );
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn renewal_ignores_metadata_that_does_not_make_the_list_incomplete() {
    let project = format!(r#"{{"success":true,"datas":[{PROJECT}],"isNext":null,"page":1}}"#);
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([
                response(ACCOUNT),
                response(ACCEPTED),
                response(&project),
                resources(RESOURCE),
            ])
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let result = renewal_client(&server)
        .put_project_auto_renew(&ctx, put(false, None, 0.0))
        .await;
    assert!(result.is_ok_and(|output| output.changed));
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn read_deadline_reports_confirmation_or_reconciliation_timeout() {
    use greennode_sdk::testing::ResponseBodyClock;
    use std::time::Duration;

    for (reply, expected) in [
        (ACCEPTED, "auto-renew confirmation timed out after 30s"),
        (REJECTED, "auto-renew reconciliation timed out"),
    ] {
        let (received, waiting) = tokio::sync::oneshot::channel();
        let server = Server::start(
            [response(REGIONS)]
                .into_iter()
                .chain(observation(Some(1)))
                .chain([
                    response(ACCOUNT),
                    response(reply),
                    Response::StallBeforeHead(received),
                ])
                .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let clock = Arc::new(ResponseBodyClock::new());
        let client = renewal_client_with_clock(&server, clock.clone());
        let (result, ()) = tokio::join!(
            client.put_project_auto_renew(&ctx, put(false, None, 0.0)),
            async {
                waiting.await.unwrap();
                clock.advance(Duration::from_secs(30));
            }
        );
        let failure = result.unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
        assert!(failure.error().has_identity(ErrorClass::DeadlineExceeded));
        assert!(
            failure
                .error()
                .detail::<greennode_sdk::RecoveryAdvice>()
                .unwrap()
                .message()
                .contains(expected)
        );
        assert_eq!(server.requests(), 6);
    }
}
