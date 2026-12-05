mod locked_delete;

use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::value::RawValue;

use crate::monitor::CreateNotificationQuotaInput;
use crate::testing::{Product, Response, Server, with_write_loopback};
use crate::wire::product::evidence::SentCredentials;
use crate::{Config, ConfigOptions, CredentialsProvider, Secret, Token};

use super::*;

struct SwitchBearer(AtomicUsize, &'static str, usize);
impl CredentialsProvider for SwitchBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let index = self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Token::new(
                Secret::new(if index == self.2 {
                    self.1
                } else {
                    "fixture-retained-0"
                }),
                None,
            ))
        })
    }
    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn refused_confirmation_keeps_guidance_when_refused_credentials_fit_the_matcher() {
    let server = Server::start(vec![]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("fixture-new-bearer"));
    let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
    let client = Client::new(&config);
    let mut evidence = Evidence::new();
    evidence.absorb(&SentCredentials::for_test(vec![
        Secret::new("fixture-retained-0"),
        Secret::new("fixture-retained-1"),
    ]));
    let attempt = Attempt::new(
        "monitor.CreateNotificationQuota",
        Kind::Email,
        Goal::Notification {
            package: "emailfree".into(),
        },
        evidence,
    );
    client.quota_ledger.put(&attempt).unwrap();
    let (ctx, _) = RequestContext::new();
    let failure = crate::wire::product::exit::credential_limit_fixture(
        0,
        client.create_notification_quota(&ctx, CreateNotificationQuotaInput::new("Email")),
    )
    .await
    .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.error().is_credential_exhaustion());
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "monitor.CreateNotificationQuota: quota attempt remains unresolved; reconcile reads and inspect billing before another write"
        )
    );
    assert_eq!(server.requests(), 0);
    assert!(client.quota_ledger.get(Kind::Email).unwrap().is_some());
}

#[tokio::test]
async fn refused_confirmation_bearer_preserves_the_notification_attempt_for_a_clean_read() {
    let body =
        include_bytes!("../../../../../tests/fixtures/monitor/notification_quota_email.json");
    let response = || Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.to_vec(),
    };
    let server = Server::start(vec![
        response(),
        response(),
        Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
        },
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(SwitchBearer(
            AtomicUsize::new(0),
            "fixture-unretained",
            0,
        )));
    let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
    let client = Client::new(&config);
    let mut evidence = Evidence::new();
    evidence.absorb(&SentCredentials::for_test(
        (0..256)
            .map(|index| Secret::new(format!("fixture-retained-{index}")))
            .collect(),
    ));
    let attempt = Attempt::new(
        "monitor.CreateNotificationQuota",
        Kind::Email,
        Goal::Notification {
            package: "emailfree".into(),
        },
        evidence,
    );
    client.quota_ledger.put(&attempt).unwrap();
    let (ctx, _) = RequestContext::new();
    let input = CreateNotificationQuotaInput::new("Email");
    let failure = client
        .create_notification_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert!(failure.error().is_credential_exhaustion());
    assert!(failure.error().detail::<String>().is_none());
    assert_eq!(server.requests(), 0);
    {
        let pending = client.quota_ledger.pending.lock().unwrap();
        let retained = pending.get(&Kind::Email).unwrap();
        assert_eq!(retained.evidence.credentials().values().len(), 256);
        assert!(matches!(retained.order_id, OrderReference::Missing));
    }
    let result = client.create_notification_quota(&ctx, input).await.unwrap();
    assert!(result.quota.is_some());
    assert_eq!(server.requests(), 1);
    assert!(server.heads().iter().all(|head| head.starts_with(b"GET ")));
    assert!(client.quota_ledger.get(Kind::Email).unwrap().is_none());
}

#[tokio::test]
async fn over_budget_bearer_cannot_echo_retained_status_or_fixed_output() {
    for first in ["200", "unconfirmed"] {
        let response = || Response::Http {
            status: "403 Forbidden".into(),
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
        };
        let server = Server::start(vec![response(), response()]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(SwitchBearer(AtomicUsize::new(0), first, 0)));
        let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
        let client = Client::new(&config);
        let mut evidence = Evidence::new();
        evidence.absorb(&SentCredentials::for_test(
            (0..256)
                .map(|index| Secret::new(format!("fixture-retained-{index}")))
                .collect(),
        ));
        let mut attempt = Attempt::new(
            "monitor.CreateSyntheticQuota",
            Kind::Synthetic,
            Goal::SyntheticCreate {
                class_id: "class-1".into(),
                package: "unit_1".into(),
                quantity: 10,
                location: 1,
                sent_at: QuotaTimestamp(OffsetDateTime::UNIX_EPOCH),
            },
            evidence,
        );
        attempt.observed_status = 200;
        client.quota_ledger.put(&attempt).unwrap();
        let (ctx, _) = RequestContext::new();
        let input = crate::monitor::CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
        let failure = client
            .create_synthetic_quota(&ctx, input)
            .await
            .unwrap_err();
        assert!(failure.error().has_class(ErrorClass::NotSettled));
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.partial().is_none());
        assert!(failure.error().is_credential_exhaustion());
        assert_eq!(server.requests(), 0);
        assert!(client.quota_ledger.get(Kind::Synthetic).unwrap().is_some());
    }
}

#[tokio::test]
async fn rejected_quota_bearer_does_not_poison_the_next_confirmation_read() {
    const ACTIVE: &str =
        include_str!("../../../../../tests/fixtures/monitor/synthetic_quote_renewal.json");
    let active = ACTIVE.replace("2000-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
    let response = |status: &str, body: &str| Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response("403 Forbidden", "{}"),
        response("200 OK", &active),
        response(
            "200 OK",
            include_str!("../../../../../tests/fixtures/monitor/quota_quota_detail.json"),
        ),
    ]);
    let client = pending_create(&server, "quota-1", 0);
    let (ctx, _) = RequestContext::new();
    let input = crate::monitor::CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
    let refused = client
        .create_synthetic_quota(&ctx, input.clone())
        .await
        .unwrap_err();
    assert!(refused.error().has_class(ErrorClass::NotSettled));
    assert!(refused.error().is_credential_exhaustion());
    assert!(refused.partial().is_none());
    assert_eq!(server.requests(), 0);
    let next = client.create_synthetic_quota(&ctx, input).await;
    assert_eq!(server.requests(), 1);
    let failure = next.unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(client.quota_ledger.get(Kind::Synthetic).unwrap().is_some());
}

fn pending_create(server: &Server, new_bearer: &'static str, index: usize) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(SwitchBearer(
            AtomicUsize::new(0),
            new_bearer,
            index,
        )));
    let config = Config::new(with_write_loopback(Product::Monitor, options, server)).unwrap();
    let client = Client::new(&config);
    let mut evidence = Evidence::new();
    evidence.absorb(&SentCredentials::for_test(
        (0..256)
            .map(|index| Secret::new(format!("fixture-retained-{index}")))
            .collect(),
    ));
    let mut attempt = Attempt::new(
        "monitor.CreateSyntheticQuota",
        Kind::Synthetic,
        Goal::SyntheticCreate {
            class_id: "class-1".into(),
            package: "unit_1".into(),
            quantity: 10,
            location: 1,
            sent_at: QuotaTimestamp(OffsetDateTime::UNIX_EPOCH),
        },
        evidence,
    );
    attempt.observed_status = 200;
    client.quota_ledger.put(&attempt).unwrap();
    client
}

#[tokio::test]
async fn quota_detail_lookup_refuses_if_its_final_bearer_exceeds_the_limit() {
    const CURRENT: &str =
        include_str!("../../../../../tests/fixtures/monitor/synthetic_quote_renewal.json");
    let active = CURRENT.replace("2000-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
    let response = |body: &str| Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    };
    let server = Server::start(vec![
        response(&active),
        response(include_str!(
            "../../../../../tests/fixtures/monitor/quota_quota_detail.json"
        )),
    ]);
    let client = pending_create(&server, "fixture-new-detail-bearer", 1);
    let (ctx, _) = RequestContext::new();
    let input = crate::monitor::CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
    let failure = client
        .create_synthetic_quota(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(failure.partial().is_none());
    assert!(failure.error().is_credential_exhaustion());
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn overfull_delete_evidence_cannot_settle_a_pending_attempt() {
    use super::super::super::status::decode_quota;
    const CURRENT: &str =
        include_str!("../../../../../tests/fixtures/monitor/synthetic_quote_renewal.json");
    let raw = RawValue::from_string(CURRENT.into()).unwrap();
    let before = Snapshot {
        quota: decode_quota(&raw).unwrap().to_model(),
        details: None,
    };
    let body = include_bytes!("../../../../../tests/fixtures/monitor/synthetic_quote_absent.json");
    let server = Server::start(vec![Response::Http {
        status: "404 Not Found".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.to_vec(),
    }]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("fixture-retained-0"));
    let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
    let client = Client::new(&config);
    let mut evidence = Evidence::new();
    evidence.absorb(&SentCredentials::for_test(
        (0..257)
            .map(|index| Secret::new(format!("fixture-retained-{index}")))
            .collect(),
    ));
    let attempt = Attempt::new(
        "monitor.DeleteSyntheticQuota",
        Kind::Synthetic,
        Goal::Delete { before },
        evidence,
    );
    client.quota_ledger.put(&attempt).unwrap();
    let (ctx, _) = RequestContext::new();
    let input = crate::monitor::DeleteSyntheticQuotaInput::new("different-quota");
    let failure = client
        .delete_synthetic_quota(&ctx, input)
        .await
        .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert!(failure.error().is_credential_exhaustion());
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 0);
    assert!(client.quota_ledger.get(Kind::Synthetic).unwrap().is_some());
}

#[tokio::test]
async fn refused_poll_route_does_not_record_the_bearer_in_the_ledger() {
    let server = Server::start(vec![]);
    let client = pending_create(&server, "billing-api", 0);
    {
        let mut pending = client.quota_ledger.pending.lock().unwrap();
        pending.get_mut(&Kind::Synthetic).unwrap().evidence = Evidence::new();
    }
    let (ctx, _) = RequestContext::new();
    let result = client
        .create_synthetic_quota(
            &ctx,
            crate::monitor::CreateSyntheticQuotaInput::new("class-1", "unit_1", 10),
        )
        .await;
    let failure = result.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 0);
    let retained = client.quota_ledger.get(Kind::Synthetic).unwrap().unwrap();
    assert!(
        !retained
            .evidence
            .credentials()
            .contains_exact("billing-api", false)
    );
    assert!(retained.evidence.can_retain_partial());
}

#[tokio::test]
async fn full_receipt_pool_refuses_null_and_empty_order_acknowledgements() {
    use crate::wire::product::{exit, operation::RefusedGuard, redirect::Retry};

    for body in [b"" as &[u8], b"null"] {
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("fixture-pool-bearer"));
        let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        exit::scope(async {
            let mut evidence = Evidence::for_write();
            let op = Mutation {
                retry: Retry::NonIdempotent,
                ..Mutation::standard(
                    "monitor.CreateSyntheticQuota",
                    "billing-api/v2/synthetic/quota",
                    &Method::POST,
                )
            };
            let body = serde_json::json!({"packageId": "unit_1"});
            let reply = client
                .mutate::<()>(&ctx, &op, &[], Some(&body), &mut evidence)
                .await
                .unwrap();
            let _held: Vec<_> = (0..512)
                .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
                .collect();
            let error = decode_order(&reply, &op, &evidence, NOTIFICATION_REDIRECT, true)
                .err()
                .expect("full receipt pool must refuse empty and null order acknowledgements");
            assert!(error.has_class(ErrorClass::InvalidInput));
            assert!(error.detail::<RefusedGuard>().is_some());
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn quota_delete_refuses_endpoint_override_before_requests() {
    let body =
        include_bytes!("../../../../../tests/fixtures/monitor/notification_quota_email.json");
    let server = Server::start(vec![Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.to_vec(),
    }]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("fixture-bearer"))
        .with_endpoint_overrides(crate::EndpointOverrides {
            billing: Some("https://example.test/".into()),
            ..Default::default()
        });
    let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
    let (ctx, _) = RequestContext::new();
    let result = Client::new(&config)
        .delete_notification_quota(
            &ctx,
            crate::monitor::DeleteNotificationQuotaInput::new("Email"),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 0);
}
