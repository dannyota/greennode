use super::super::quota_writes::{DispatchBearer, with_dispatch_bearer};
use super::*;

#[tokio::test]
async fn later_bearer_rechecks_unselected_class_rows_before_package_and_price_requests() {
    let mut classes: serde_json::Value = serde_json::from_str(CLASSES).unwrap();
    classes[1]["description"] = serde_json::json!("fixture-later-class-bearer");
    for (rotate_at, expected) in [(2, 2), (5, 5)] {
        let server = Server::start(vec![
            response("404 Not Found", ABSENT),
            response("200 OK", &classes.to_string()),
            response("200 OK", UNITS),
            response("200 OK", "[]"),
            response("200 OK", SETTINGS),
            response("200 OK", FREE),
        ]);
        let client = with_dispatch_bearer(
            &server,
            std::sync::Arc::new(DispatchBearer::changing_at(
                rotate_at,
                "fixture-later-class-bearer",
            )),
        );
        let (ctx, _) = RequestContext::new();
        let input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
        let failure = client
            .create_synthetic_quota(&ctx, input)
            .await
            .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), expected);
    }
}

#[tokio::test]
async fn synthetic_order_accepts_reordered_catalogue_month_periods() {
    let mut settings: serde_json::Value = serde_json::from_str(SETTINGS).unwrap();
    settings["monthPeriods"].as_array_mut().unwrap().reverse();
    let mut replies = vec![response("404 Not Found", ABSENT)];
    replies.extend(catalog(SETTINGS));
    replies.push(response("200 OK", FREE));
    replies.extend(catalog(&settings.to_string()));
    replies.extend([response("404 Not Found", ABSENT), response("200 OK", ACK)]);
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
    input.no_wait = true;
    let output = client(&server)
        .create_synthetic_quota(&ctx, input)
        .await
        .unwrap();
    assert_eq!(output.outcome.stage, "accepted");
    assert_eq!(server.requests(), 12);
}

#[tokio::test]
async fn synthetic_order_preserves_opaque_order_reference() {
    let mut replies = vec![response("404 Not Found", ABSENT)];
    replies.extend(catalog(SETTINGS));
    replies.push(response("200 OK", FREE));
    replies.extend(catalog(SETTINGS));
    replies.extend([
        response("404 Not Found", ABSENT),
        response("200 OK", r#"{"orderId":"4001.0","paymentUrl":""}"#),
    ]);
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
    input.no_wait = true;
    let accepted = client(&server)
        .create_synthetic_quota(&ctx, input)
        .await
        .unwrap();
    assert_eq!(accepted.order_id, "4001.0");
    assert_eq!(accepted.outcome.stage, "accepted");
    assert_eq!(server.requests(), 12);
}
