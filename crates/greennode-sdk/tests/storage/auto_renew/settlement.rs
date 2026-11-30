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
        assert_eq!(api.operation(), "billingresources.GetAccount");
        assert_eq!(api.code(), "InvalidResponse");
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
