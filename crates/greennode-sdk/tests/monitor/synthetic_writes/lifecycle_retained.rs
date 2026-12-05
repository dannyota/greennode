use super::*;
use greennode_sdk::ErrorClass;
use greennode_sdk::monitor::{DeleteSyntheticQuotaInput, SetSyntheticQuotaAutoRenewInput};

#[tokio::test]
async fn renewal_with_matching_expiry_reconciles_delete_then_rejects_changed_intent() {
    let server = crate::quota_writes::delete_fixture::server(vec![
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("503 Service Unavailable", "{}"),
        response("404 Not Found", ABSENT),
    ]);
    let client = crate::quota_writes::delete_fixture::client(&server);
    let (ctx, _) = RequestContext::new();
    assert!(
        client
            .delete_synthetic_quota(&ctx, DeleteSyntheticQuotaInput::new("quota-1"))
            .await
            .is_err()
    );
    let failure = client
        .renew_synthetic_quota(&ctx, RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z"))
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::InvalidInput));
    assert_ne!(
        failure.error().detail::<ErrorDetail>(),
        Some(&ErrorDetail::QuotaChanged)
    );
    crate::quota_writes::delete_fixture::assert_trace(
        &server,
        "synthetic",
        &['C', 'Q', 'D', 'Q', 'D', 'C', 'X', 'Q'],
    );
}

#[tokio::test]
async fn renewal_keeps_previous_expiry_when_auto_renew_settlement_fails() {
    let server = Server::start(vec![
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("200 OK", FREE),
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("503 Service Unavailable", "{}"),
        response("403 Forbidden", "{}"),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    assert!(
        client
            .set_synthetic_quota_auto_renew(&ctx, SetSyntheticQuotaAutoRenewInput::new(true))
            .await
            .is_err()
    );
    let failure = client
        .renew_synthetic_quota(&ctx, RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z"))
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    let output = failure.partial().unwrap();
    let previous = output.previous_end_time.as_ref().unwrap();
    assert_eq!(
        serde_json::to_value(previous).unwrap(),
        "2099-02-01T07:00:00+07:00"
    );
    assert_ne!(
        failure.error().detail::<ErrorDetail>(),
        Some(&ErrorDetail::QuotaChanged)
    );
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn auto_renew_to_renew_matches_the_complete_go_partial() {
    let server = Server::start(vec![
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("200 OK", FREE),
        response("200 OK", ACTIVE),
        response("200 OK", DETAIL),
        response("503 Service Unavailable", "{}"),
        response("403 Forbidden", "{}"),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    assert!(
        client
            .set_synthetic_quota_auto_renew(&ctx, SetSyntheticQuotaAutoRenewInput::new(true))
            .await
            .is_err()
    );
    let failure = client
        .renew_synthetic_quota(&ctx, RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z"))
        .await
        .unwrap_err();
    let got = serde_json::to_value(failure.partial().unwrap()).unwrap();
    let expected: serde_json::Value = serde_json::from_str(include_str!(
        "../../fixtures/monitor/renew-after-auto-renew.json"
    ))
    .unwrap();
    assert!(got == expected);
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn standalone_order_to_ensure_matches_the_complete_go_partials() {
    let trash = ACTIVE
        .replace("ACTIVE", "IN-TRASH")
        .replace("2099-", "2000-");
    for (recover, present, fixture) in [
        (
            false,
            ACTIVE,
            include_str!("../../fixtures/monitor/ensure-after-renew.json"),
        ),
        (
            true,
            trash.as_str(),
            include_str!("../../fixtures/monitor/ensure-after-recover.json"),
        ),
    ] {
        let mut replies = change_plan(present, present, SETTINGS);
        replies.extend([response("200 OK", ACK), response("403 Forbidden", "{}")]);
        let server = Server::start(replies);
        let client = client(&server);
        let (ctx, _) = RequestContext::new();
        if recover {
            let mut input = RecoverSyntheticQuotaInput::new("quota-1");
            input.no_wait = true;
            client.recover_synthetic_quota(&ctx, input).await.unwrap();
        } else {
            let mut input = RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z");
            input.no_wait = true;
            client.renew_synthetic_quota(&ctx, input).await.unwrap();
        }
        let input = EnsureSyntheticQuotaInput {
            expected_quota_id: "quota-1".into(),
            ..Default::default()
        };
        let failure = client
            .ensure_synthetic_quota(&ctx, input)
            .await
            .unwrap_err();
        let got = serde_json::to_value(failure.partial().unwrap()).unwrap();
        let expected: serde_json::Value = serde_json::from_str(fixture).unwrap();
        assert!(got == expected);
        assert_eq!(server.requests(), 15);
    }
}

#[tokio::test]
async fn pending_create_to_ensure_matches_the_complete_go_partial() {
    let mut replies = vec![response("404 Not Found", ABSENT)];
    replies.extend(catalog(SETTINGS));
    replies.push(response("200 OK", FREE));
    replies.extend(catalog(SETTINGS));
    replies.extend([
        response("404 Not Found", ABSENT),
        response("200 OK", ACK),
        response("403 Forbidden", "{}"),
    ]);
    let server = Server::start(replies);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
    input.no_wait = true;
    client.create_synthetic_quota(&ctx, input).await.unwrap();
    let failure = client
        .ensure_synthetic_quota(&ctx, EnsureSyntheticQuotaInput::default())
        .await
        .unwrap_err();
    let actual = serde_json::to_value(failure.partial().unwrap()).unwrap();
    let expected: serde_json::Value = serde_json::from_str(include_str!(
        "../../fixtures/monitor/ensure-after-create.json"
    ))
    .unwrap();
    assert!(actual == expected);
    assert_eq!(server.requests(), 13);
}

#[tokio::test]
async fn dropped_order_with_definitive_head_allows_a_new_attempt() {
    use greennode_sdk::testing::{Product, ResponseBodyClock, with_clock, with_write_loopback};
    use greennode_sdk::{Config, ConfigOptions, Secret};
    use std::sync::Arc;
    let (sent, _received) = tokio::sync::oneshot::channel();
    let (eof, _closed) = tokio::sync::oneshot::channel();
    let mut replies = change_plan(ACTIVE, ACTIVE, SETTINGS);
    replies.push(Response::ObserveStall {
        head: b"HTTP/1.1 403 Forbidden\r\nContent-Length: 20\r\n\r\n".to_vec(),
        sent,
        eof,
    });
    replies.extend(change_plan(ACTIVE, ACTIVE, SETTINGS));
    replies.push(response("200 OK", ACK));
    let server = Server::start(replies);
    let clock = Arc::new(ResponseBodyClock::new());
    let options = with_clock(
        with_write_loopback(
            Product::Monitor,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("fixture-bearer")),
            &server,
        ),
        clock.clone(),
    );
    let client = greennode_sdk::monitor::Client::new(&Config::new(options).unwrap());
    let (ctx, _) = RequestContext::new();
    let mut input = RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z");
    input.no_wait = true;
    {
        let mut order = std::pin::pin!(client.renew_synthetic_quota(&ctx, input.clone()));
        tokio::select! {
            () = clock.wait_for_body(14) => (),
            _ = &mut order => panic!("order completed before the response body stalled"),
        }
    }
    let (cancelled, cancel) = RequestContext::new();
    cancel.cancel();
    let failure = client
        .renew_synthetic_quota(&cancelled, input.clone())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let output = client.renew_synthetic_quota(&ctx, input).await.unwrap();
    assert_eq!(output.outcome.stage, "accepted");
    assert_eq!(server.requests(), 28);
}

#[tokio::test]
async fn reflected_order_acknowledgement_keeps_the_attempt_pending_without_payment_evidence() {
    let mut replies = change_plan(ACTIVE, ACTIVE, SETTINGS);
    replies.push(response(
        "200 OK",
        r#"{"orderId":"toy-management","paymentUrl":"https://billing.example.test/pay"}"#,
    ));
    let confirmed = ACTIVE.replace("2099-02-01", "2099-03-01");
    replies.extend([response("200 OK", &confirmed), response("200 OK", DETAIL)]);
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let mut input = RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z");
    input.no_wait = true;
    let failure = client
        .renew_synthetic_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    let partial = failure.partial().unwrap();
    assert!(!partial.payment_pending);
    assert!(
        partial.order_id.is_empty(),
        "unclean acknowledgement released an order ID"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 14);
    let confirmed = client.renew_synthetic_quota(&ctx, input).await.unwrap();
    assert!(confirmed.renewed);
    assert_eq!(server.requests(), 16);
    assert_eq!(
        server
            .heads()
            .iter()
            .filter(|head| head.starts_with(b"POST /billing-api/v2/synthetic/quota"))
            .count(),
        1
    );
}
