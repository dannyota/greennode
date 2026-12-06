#[path = "quota_writes/delete_fixture.rs"]
pub(crate) mod delete_fixture;

use super::{channel_writes::client, response, target};
use greennode_sdk::monitor::{
    CreateNotificationQuotaInput, DeleteNotificationQuotaInput, DeleteSyntheticQuotaInput,
    SetNotificationQuotaAutoRenewInput, SetSyntheticQuotaAutoRenewInput,
};
use greennode_sdk::testing::{Response, Server};
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};

const EMAIL: &str = include_str!("../fixtures/monitor/notification_quota_email.json");
const ABSENT: &str = include_str!("../fixtures/monitor/notification_quote_absent.json");
const PACKAGES: &str = include_str!("../fixtures/monitor/notification_quote_packages.json");
const SYNTH: &str = include_str!("../fixtures/monitor/synthetic_quote_renewal.json");
const DETAIL: &str = include_str!("../fixtures/monitor/quota_quota_detail.json");
const SYNTH_ABSENT: &str = include_str!("../fixtures/monitor/synthetic_quote_absent.json");
const FREE: &str = r#"{"optimumPrice":0}"#;

#[tokio::test]
async fn no_wait_notification_order_reconciles_without_resending_when_called_again() {
    let server = Server::start(vec![
        response("404 Not Found", ABSENT),
        response("200 OK", PACKAGES),
        response("200 OK", FREE),
        response("404 Not Found", ABSENT),
        response("200 OK", r#"{"orderId":"order-1","paymentUrl":null}"#),
        response("200 OK", EMAIL),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let mut input = CreateNotificationQuotaInput::new("Email");
    input.no_wait = true;
    let accepted = client
        .create_notification_quota(&ctx, input.clone())
        .await
        .unwrap();
    assert!(accepted.quota.is_none());
    assert_eq!(accepted.order_id, "order-1");
    let confirmed = client.create_notification_quota(&ctx, input).await.unwrap();
    assert_eq!(confirmed.quota.unwrap().id, "quota-email");
    assert_eq!(server.requests(), 6);
    assert!(server.heads()[4].starts_with(b"POST /billing-api/v1/email/quota "));
}

#[tokio::test]
async fn pending_notification_order_rechecks_its_selected_package_on_confirmation() {
    const LATE: &str = "fixture-late-package-bearer";
    let packages = PACKAGES.replacen('{', &format!(r#"{{"ignored":"{LATE}","#), 1);
    let (ctx, _) = RequestContext::new();
    for no_wait in [false, true] {
        let server = Server::start(vec![
            response("404 Not Found", ABSENT),
            response("200 OK", &packages),
            response("200 OK", FREE),
            response("404 Not Found", ABSENT),
            response("200 OK", r#"{"orderId":"order-1","paymentUrl":null}"#),
            response("200 OK", EMAIL),
        ]);
        let client = with_dispatch_bearer(
            &server,
            std::sync::Arc::new(DispatchBearer::changing_at(5, LATE)),
        );
        let mut input = CreateNotificationQuotaInput::new("Email");
        input.no_wait = no_wait;
        if no_wait {
            assert!(
                client
                    .create_notification_quota(&ctx, input.clone())
                    .await
                    .unwrap()
                    .quota
                    .is_none()
            );
        }
        let result = client.create_notification_quota(&ctx, input.clone()).await;
        assert_eq!(server.requests(), 5);
        let failure = result.unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_class(ErrorClass::NotSettled));
        let confirmed = client.create_notification_quota(&ctx, input).await.unwrap();
        assert!(confirmed.quota.is_some());
        assert_eq!(server.requests(), 6);
    }
}

#[tokio::test]
async fn resumed_notification_order_rechecks_the_previous_poll() {
    const LATE: &str = "fixture-late-poll-bearer";
    let pending =
        EMAIL
            .replace("ACTIVE", "CREATING")
            .replacen('{', &format!(r#"{{"ignored":"{LATE}","#), 1);
    let server = Server::start(vec![
        response("404 Not Found", ABSENT),
        response("200 OK", PACKAGES),
        response("200 OK", FREE),
        response("404 Not Found", ABSENT),
        response("200 OK", r#"{"orderId":"order-1","paymentUrl":null}"#),
        response("200 OK", &pending),
        response("200 OK", EMAIL),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(6, LATE)),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = CreateNotificationQuotaInput::new("Email");
    input.no_wait = true;
    assert!(
        client
            .create_notification_quota(&ctx, input.clone())
            .await
            .unwrap()
            .quota
            .is_none()
    );
    for _ in 0..2 {
        let failure = client
            .create_notification_quota(&ctx, input.clone())
            .await
            .unwrap_err();
        assert!(failure.error().has_class(ErrorClass::NotSettled));
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 6);
    }
    assert!(
        client
            .create_notification_quota(&ctx, input)
            .await
            .unwrap()
            .quota
            .is_some()
    );
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn get_synthetic_quota_follows_a_same_origin_detail_redirect() {
    use greennode_sdk::monitor::GetSyntheticQuotaInput;
    let server = Server::start(vec![
        response("200 OK", SYNTH),
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                (
                    "Location".into(),
                    "/billing-api/v2/synthetic/quota-1/detail".into(),
                ),
                ("Content-Length".into(), "0".into()),
            ],
            body: vec![],
        },
        response("200 OK", DETAIL),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = super::client(&server)
        .get_synthetic_quota(&ctx, GetSyntheticQuotaInput)
        .await;
    assert_eq!(server.requests(), 3);
    assert_eq!(result.unwrap().quota.id, "quota-1");
}

#[tokio::test]
async fn quota_delete_preflight_requires_the_exact_missing_quota_reply() {
    let (ctx, _) = RequestContext::new();
    for (body, expected) in [
        (ABSENT, ErrorClass::NotFound),
        (r#"{"message":"unrelated"}"#, ErrorClass::Api),
    ] {
        let server = delete_fixture::server(vec![response("404 Not Found", body)]);
        let failure = delete_fixture::client(&server)
            .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), expected);
        if expected == ErrorClass::Api {
            assert_eq!(
                failure.error().api_error().map(|api| api.code()),
                Some("InvalidResponse")
            );
        }
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        delete_fixture::assert_trace(&server, "email", &['C', 'Q']);
    }
}

#[tokio::test]
async fn quota_delete_refuses_redirected_mutation() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                ("Location".into(), "/billing-api/v1/email/quota".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: vec![],
        },
        response("204 No Content", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X']);
}

#[tokio::test]
async fn quota_delete_refuses_redirected_preflight() {
    let server = delete_fixture::server(vec![
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![
                ("Location".into(), "/billing-api/v1/email/quota".into()),
                ("Content-Length".into(), "0".into()),
            ],
            body: vec![],
        },
        response("200 OK", EMAIL),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q']);
}

#[tokio::test]
async fn quota_delete_404_retains_attempt_until_exact_absence() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("404 Not Found", ABSENT),
        response("404 Not Found", ABSENT),
    ]);
    let client = delete_fixture::client(&server);
    let (ctx, _) = RequestContext::new();
    let input = DeleteNotificationQuotaInput::new("Email");
    let failure = client
        .delete_notification_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X']);
    let result = client.delete_notification_quota(&ctx, input).await.unwrap();
    assert_eq!(result.stage, "settled");
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn notification_delete_rejects_unproven_confirmation_404() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("204 No Content", ""),
        response("404 Not Found", r#"{"message":"unrelated"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn notification_delete_refuses_changed_terms_and_confirms_through_the_source_404() {
    let (ctx, _) = RequestContext::new();
    let changed = EMAIL.replace("emailfree", "emailplus");
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", &changed),
    ]);
    let mut input = DeleteNotificationQuotaInput::new("Email");
    input.expected_quota_id = "quota-email".into();
    let error = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(error.error().class(), ErrorClass::InvalidInput);
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q']);
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("204 No Content", ""),
        response("404 Not Found", ABSENT),
    ]);
    let output = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, input)
        .await
        .unwrap();
    assert_eq!(output.stage, "settled");
    assert_eq!(output.quota.unwrap().id, "quota-email");
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn notification_disable_keeps_the_frozen_quota_in_settled_output() {
    let enabled = EMAIL.replace("\"autoRenew\": 0", "\"autoRenew\": 1");
    let disabled = EMAIL.replace("\"autoRenewPeriod\": 1", "\"autoRenewPeriod\": 0");
    let server = Server::start(vec![
        response("200 OK", &enabled),
        response("200 OK", &enabled),
        response("200 OK", ""),
        response("200 OK", &disabled),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .set_notification_quota_auto_renew(
            &ctx,
            SetNotificationQuotaAutoRenewInput::new("email", false),
        )
        .await
        .unwrap();
    assert!(output.changed);
    assert_eq!(output.stage, "settled");
    assert_eq!(
        target(&server.heads()[2]).path(),
        "/billing-api/v1/email/quota/quota-email/update-auto-renew"
    );
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[2]).unwrap();
    assert!(body == serde_json::json!({"resourceId":"quota-email","enabled":false,"period":1}));
}

#[tokio::test]
async fn synthetic_auto_renew_enable_prices_and_freezes_the_free_quota() {
    let enabled = SYNTH.replace("\"autoRenew\": 0", "\"autoRenew\": 1");
    let server = Server::start(vec![
        response("200 OK", SYNTH),
        response("200 OK", DETAIL),
        response("200 OK", FREE),
        response("200 OK", SYNTH),
        response("200 OK", DETAIL),
        response("200 OK", ""),
        response("200 OK", &enabled),
        response("200 OK", DETAIL),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .set_synthetic_quota_auto_renew(&ctx, SetSyntheticQuotaAutoRenewInput::new(true))
        .await
        .unwrap();
    assert!(output.changed);
    assert_eq!(output.stage, "settled");
    assert!(server.heads()[2].starts_with(b"POST /billing-api/v2/synthetic/prices/created-price "));
    assert!(
        server.heads()[5]
            .starts_with(b"POST /billing-api/v1/synthetic/quota/quota-1/update-auto-renew ")
    );
}

#[tokio::test]
async fn synthetic_delete_requires_an_unexpired_snapshot_and_exact_absence() {
    let server = delete_fixture::server(vec![
        response("200 OK", SYNTH),
        response("200 OK", DETAIL),
        response("200 OK", SYNTH),
        response("200 OK", DETAIL),
        response("204 No Content", ""),
        response("404 Not Found", SYNTH_ABSENT),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = delete_fixture::client(&server)
        .delete_synthetic_quota(&ctx, DeleteSyntheticQuotaInput::new("quota-1"))
        .await
        .unwrap();
    assert_eq!(output.stage, "settled");
    assert_eq!(output.quota.unwrap().id, "quota-1");
    delete_fixture::assert_trace(
        &server,
        "synthetic",
        &['C', 'Q', 'D', 'Q', 'D', 'C', 'X', 'Q'],
    );
}

#[tokio::test]
async fn delete_never_uses_a_status_that_reflects_a_bearer() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("204 No Content", ""),
        response("404 Not Found", ABSENT),
    ]);
    let options = greennode_sdk::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(greennode_sdk::Secret::new("ACTIVE"));
    let options = greennode_sdk::testing::with_write_loopback(
        greennode_sdk::testing::Product::Monitor,
        options,
        &server,
    );
    let options = greennode_sdk::testing::with_write_loopback(
        greennode_sdk::testing::Product::Dashboard,
        options,
        &server,
    );
    let config = greennode_sdk::Config::new(options).unwrap();
    let client = greennode_sdk::monitor::Client::new(&config);
    let (ctx, _) = RequestContext::new();
    let failure = client
        .delete_notification_quota(
            &ctx,
            greennode_sdk::monitor::DeleteNotificationQuotaInput::new("Email"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q']);
}

pub(super) struct DispatchBearer {
    calls: std::sync::atomic::AtomicUsize,
    at: usize,
    third: &'static str,
    wait: Option<tokio::sync::Notify>,
}

impl DispatchBearer {
    pub(super) fn changing_at(at: usize, token: &'static str) -> Self {
        Self {
            calls: Default::default(),
            at,
            third: token,
            wait: None,
        }
    }
}

impl greennode_sdk::CredentialsProvider for DispatchBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<greennode_sdk::Token, greennode_sdk::Error>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let third = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == self.at;
            if third && let Some(wait) = &self.wait {
                wait.notify_one();
                std::future::pending::<()>().await;
            }
            if third && self.third.is_empty() {
                return Err(greennode_sdk::Error::provider_failed());
            }
            Ok(greennode_sdk::Token::new(
                greennode_sdk::Secret::new(if third {
                    self.third
                } else {
                    "fixture-first-bearer"
                }),
                None,
            ))
        })
    }
    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a greennode_sdk::Secret,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), greennode_sdk::Error>> + Send + 'a>,
    > {
        Box::pin(async { Ok(()) })
    }
}

pub(super) fn with_dispatch_bearer(
    server: &Server,
    provider: std::sync::Arc<DispatchBearer>,
) -> greennode_sdk::monitor::Client {
    let options = greennode_sdk::ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(provider);
    let options = greennode_sdk::testing::with_write_loopback(
        greennode_sdk::testing::Product::Monitor,
        options,
        server,
    );
    greennode_sdk::monitor::Client::new(&greennode_sdk::Config::new(options).unwrap())
}

#[tokio::test]
async fn dropping_a_dispatched_delete_preserves_the_pending_attempt() {
    let (received, receipt) = tokio::sync::oneshot::channel();
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        Response::StallBeforeHead(received),
        response("404 Not Found", ABSENT),
    ]);
    let client = delete_fixture::client(&server);
    let (ctx, _) = RequestContext::new();
    {
        let mut attempt = std::pin::pin!(
            client.delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        );
        tokio::select! {
            result = receipt => result.unwrap(),
            _ = &mut attempt => panic!("quota write completed before the fixture held its response"),
        }
    }
    let result = client
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap();
    assert_eq!(result.stage, "settled");
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn notification_delete_retains_a_truncated_four_xx_attempt() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        Response::RawClose(b"HTTP/1.1 409 Conflict\r\nContent-Length: 20\r\n\r\n{".to_vec()),
        response("404 Not Found", ABSENT),
    ]);
    let client = delete_fixture::client(&server);
    let (ctx, _) = RequestContext::new();
    let input = DeleteNotificationQuotaInput::new("Email");
    let failure = client
        .delete_notification_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .has_class(greennode_sdk::ErrorClass::NotSettled)
    );
    let result = client.delete_notification_quota(&ctx, input).await.unwrap();
    assert_eq!(result.stage, "settled");
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn completed_quota_throttle_preserves_its_retry_hint() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("429 Too Many Requests", r#"{"message":"server throttle"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(429));
    assert!(api.retryable());
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X']);
}

#[tokio::test]
async fn notification_order_refuses_a_selected_redacted_package_before_pricing() {
    let rejected = PACKAGES.replace("emailfree", "package-[redacted]");
    let server = Server::start(vec![
        response("404 Not Found", ABSENT),
        response("200 OK", &rejected),
        response("200 OK", FREE),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_notification_quota(&ctx, CreateNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn synthetic_lifecycle_compares_detail_quantity_with_the_quota_terms() {
    let final_detail = DETAIL
        .replace("class-1", "class-2")
        .replace("\"location\": 1", "\"location\": 2")
        .replace("\"price\": 0", "\"price\": 1");
    let server = delete_fixture::server(vec![
        response("200 OK", SYNTH),
        response("200 OK", DETAIL),
        response("200 OK", SYNTH),
        response("200 OK", &final_detail),
        response("204 No Content", ""),
        response("404 Not Found", SYNTH_ABSENT),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = delete_fixture::client(&server)
        .delete_synthetic_quota(&ctx, DeleteSyntheticQuotaInput::new("quota-1"))
        .await
        .unwrap();
    assert_eq!(output.stage, "settled");
    delete_fixture::assert_trace(
        &server,
        "synthetic",
        &['C', 'Q', 'D', 'Q', 'D', 'C', 'X', 'Q'],
    );
}

#[tokio::test]
async fn notification_order_preserves_opaque_order_reference() {
    let server = Server::start(vec![
        response("404 Not Found", ABSENT),
        response("200 OK", PACKAGES),
        response("200 OK", FREE),
        response("404 Not Found", ABSENT),
        response("200 OK", r#"{"orderId":"4001.0","paymentUrl":""}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateNotificationQuotaInput::new("Email");
    input.no_wait = true;
    let accepted = client(&server)
        .create_notification_quota(&ctx, input)
        .await
        .unwrap();
    assert_eq!(accepted.order_id, "4001.0");
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn refused_notification_quota_preflight_keeps_withheld_diagnostic() {
    let server = delete_fixture::server(vec![response(
        "404 Not Found",
        r#"{"code":"InvalidResponse","message":"provider detail"}"#,
    )]);
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(
            &RequestContext::new().0,
            DeleteNotificationQuotaInput::new("Email"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.message(), "quota response withheld");
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q']);
}

#[tokio::test]
async fn truncated_notification_delete_confirmation_stays_unsettled() {
    let server = delete_fixture::server(vec![
        response("200 OK", EMAIL),
        response("200 OK", EMAIL),
        response("204 No Content", ""),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(
            &RequestContext::new().0,
            DeleteNotificationQuotaInput::new("Email"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    delete_fixture::assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X', 'Q']);
}

#[tokio::test]
async fn reflected_quota_delete_404_keeps_baseline_invalid_response() {
    let server = delete_fixture::server(vec![response(
        "404 Not Found",
        r#"{"message":"toy-management"}"#,
    )]);
    let failure = delete_fixture::client(&server)
        .delete_notification_quota(
            &RequestContext::new().0,
            DeleteNotificationQuotaInput::new("Email"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(failure.error().class(), ErrorClass::Api);
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.status(), None);
    assert_eq!(api.message(), "quota response withheld");
    delete_fixture::assert_trace(&server, "email", &['C', 'Q']);
}
