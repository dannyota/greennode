#[path = "buckets/terminal.rs"]
mod terminal;

use super::*;
use greennode_sdk::storage::*;
use greennode_sdk::testing::with_clock;
use greennode_sdk::{Clock, RecoveryAdvice, WriteDispatch, confirms_absence};
use std::{sync::Arc, time::Duration};

const EMPTY: &str = r#"{"code":200,"success":true,"data":{"name":"box.a_1","count":0,"size":null,"usedCapacity":null}}"#;
const OK: &str = r#"{"code":200,"success":true}"#;
const MISSING: &str = include_str!("../fixtures/storage/error_envelope_not_found.json");
const POLICY: &str = r#"{"Statement":[{"Effect":"Allow","Principal":"local-user","Action":"s3:GetObject","Resource":"arn:aws:s3:::box.a_1/*"}]}"#;

fn target() -> String {
    "box.a_1".into()
}
fn project() -> String {
    "project-1".into()
}

struct AdvanceOnSleep(greennode_sdk::TestClock, Duration);

impl greennode_sdk::Clock for AdvanceOnSleep {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.0.utc_now()
    }
    fn monotonic_now(&self) -> tokio::time::Instant {
        self.0.monotonic_now()
    }
    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let remaining = deadline.saturating_duration_since(self.monotonic_now());
            if remaining <= Duration::from_secs(2) {
                self.0.advance(remaining.max(self.1));
            }
            self.0.sleep_until(deadline).await;
        })
    }
}

fn clock_client(server: &Server, clock: Arc<dyn greennode_sdk::Clock>) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-storage-token"))
        .with_endpoint_overrides(EndpointOverrides {
            storage: Some(server.origin.clone()),
            ..Default::default()
        });
    let options = with_clock(
        with_product_loopback(Product::Storage, options, server),
        clock,
    );
    Client::new(&Config::new(options).unwrap())
}

#[tokio::test]
async fn bucket_reads_validate_paths_and_report_http_and_envelope_identities() {
    let (ctx, _) = RequestContext::new();
    let server = Server::start(Vec::new());
    let api = client(&server);
    for bucket in ["", "bad/name", "..", ".bad", "bad%2Fname"] {
        let failure = api
            .get_bucket(
                &ctx,
                GetBucketInput {
                    project_id: project(),
                    bucket: bucket.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    }
    assert_eq!(server.requests(), 0);

    for (status, body, expected, class) in [
        (
            "400 Bad Request",
            r#"{"message":"refused"}"#,
            400,
            ErrorClass::Api,
        ),
        (
            "401 Unauthorized",
            r#"{"message":"refused"}"#,
            401,
            ErrorClass::Auth,
        ),
        (
            "403 Forbidden",
            r#"{"message":"refused"}"#,
            403,
            ErrorClass::PermissionDenied,
        ),
        (
            "404 Not Found",
            r#"{"message":"refused"}"#,
            404,
            ErrorClass::NotFound,
        ),
        (
            "500 Internal Server Error",
            r#"{"message":"refused"}"#,
            500,
            ErrorClass::Api,
        ),
        ("200 OK", MISSING, 200, ErrorClass::NotFound),
    ] {
        let server = Server::start(vec![response(REGIONS), status_response(status, body)]);
        let failure = client(&server)
            .get_bucket(
                &ctx,
                GetBucketInput {
                    project_id: project(),
                    bucket: target(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(failure.error().has_class(class));
        assert_eq!(
            failure
                .error()
                .api_error()
                .and_then(greennode_sdk::ApiError::response_status),
            Some(expected)
        );
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
        assert_eq!(
            confirms_absence(
                failure.error(),
                "storage.GetBucket",
                "GET",
                "internal/v1/ceph/projects/{}/{}/details"
            ),
            expected == 404
        );
        assert!(
            server.heads()[1]
                .starts_with(b"GET /internal/v1/ceph/projects/project-1/box.a_1/details ")
        );
    }

    let server = Server::start(vec![
        response(REGIONS),
        response(include_str!("../fixtures/storage/list_buckets_next.json")),
    ]);
    let failure = client(&server)
        .list_buckets(
            &ctx,
            ListBucketsInput {
                project_id: project(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|error| error.message().contains("isNext"))
    );
}

#[tokio::test]
async fn bucket_delete_polls_until_clean_absence_without_resending() {
    let server = Server::start(vec![
        response(REGIONS),
        response(EMPTY),
        status_response("204 No Content", ""),
        response(r#"{"success":false,"code":-1}"#),
        response(""),
        response(MISSING),
    ]);
    let clock = AdvanceOnSleep(
        greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::ZERO,
    );
    let clock = Arc::new(clock);
    let started = clock.monotonic_now();
    let api = clock_client(&server, clock.clone());
    let (ctx, _) = RequestContext::new();
    api.delete_bucket(
        &ctx,
        DeleteBucketInput {
            project_id: project(),
            bucket: target(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 6);
    assert_eq!(clock.monotonic_now() - started, Duration::from_secs(2));
    assert_eq!(
        server
            .heads()
            .iter()
            .filter(|head| head.starts_with(b"DELETE "))
            .count(),
        1
    );
}

#[tokio::test]
async fn bucket_delete_never_treats_a_reflected_404_as_gone() {
    let token = "toy-reflection-on-absence";
    let reflection = format!("{{\"message\":\"{token}\"}}");
    let server = Server::start(vec![
        response(REGIONS),
        response(EMPTY),
        response(OK),
        status_response("404 Not Found", &reflection),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client_with_token(&server, token)
        .delete_bucket(
            &ctx,
            DeleteBucketInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!format!("{failure:?}").contains(token));
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.code() == "InvalidResponse")
    );
    assert!(
        failure
            .error()
            .detail::<RecoveryAdvice>()
            .is_some_and(|advice| advice.message().contains("do not send DELETE again"))
    );
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn bucket_create_does_not_retry_a_502_or_read_after_ambiguous_create() {
    let server = Server::start(vec![
        response(REGIONS),
        status_response("502 Bad Gateway", "{}"),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_bucket(
            &ctx,
            CreateBucketInput {
                project_id: project(),
                bucket: target(),
                encryption: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(
        failure
            .error()
            .detail::<greennode_sdk::RecoveryAdvice>()
            .is_some_and(|note| note.message().contains("GetBucket"))
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn bucket_encryption_is_single_send_and_versioning_keeps_retries() {
    let (ctx, _) = RequestContext::new();
    for status in [
        "401 Unauthorized",
        "429 Too Many Requests",
        "502 Bad Gateway",
        "307 Temporary Redirect",
    ] {
        let server = Server::start(vec![response(REGIONS), status_response(status, "{}")]);
        let failure = client(&server)
            .put_bucket_encryption(
                &ctx,
                PutBucketEncryptionInput {
                    project_id: project(),
                    bucket_name: target(),
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 2);
    }
    let server = Server::start(vec![
        response(REGIONS),
        status_response("502 Bad Gateway", "{}"),
        response(OK),
    ]);
    let clock = AdvanceOnSleep(
        greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::ZERO,
    );
    let api = clock_client(&server, Arc::new(clock));
    api.put_bucket_versioning(
        &ctx,
        PutBucketVersioningInput {
            project_id: project(),
            bucket: target(),
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 3);
    assert!(
        server
            .bodies()
            .iter()
            .skip(1)
            .all(|body| body == br#"{"enable":false}"#)
    );
}

#[tokio::test]
async fn bucket_policy_and_cors_refusals_do_not_probe_the_bucket() {
    let (ctx, _) = RequestContext::new();
    for (body, code) in [
        (
            include_str!("../fixtures/storage/error_policy_parser.json"),
            "400",
        ),
        (
            include_str!("../fixtures/storage/error_policy_empty.json"),
            "114",
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let failure = client(&server)
            .put_bucket_policy(
                &ctx,
                PutBucketPolicyInput {
                    project_id: project(),
                    bucket: target(),
                    policy: POLICY.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            failure
                .error()
                .api_error()
                .is_some_and(|error| error.code() == code)
        );
        assert_eq!(server.requests(), 2);
    }
    let rules = vec![CORSRule {
        allowed_origins: Some(vec!["https://app.example.com".into()]),
        allowed_methods: Some(vec!["GET".into()]),
        ..Default::default()
    }];
    for (body, code) in [
        (
            include_str!("../fixtures/storage/error_cors_method.json"),
            "114",
        ),
        (
            include_str!("../fixtures/storage/error_cors_malformed.json"),
            "400",
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(body)]);
        let failure = client(&server)
            .put_bucket_cors(
                &ctx,
                PutBucketCORSInput {
                    project_id: project(),
                    bucket: target(),
                    rules: rules.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            failure
                .error()
                .api_error()
                .is_some_and(|error| error.code() == code)
        );
        assert_eq!(server.requests(), 2);
    }
}

#[tokio::test]
async fn bucket_read_settings_preserve_empty_and_unknown_states() {
    let server = Server::start(vec![
        response(REGIONS),
        response(include_str!(
            "../fixtures/storage/get_bucket_cors_none.json"
        )),
        response(include_str!(
            "../fixtures/storage/get_bucket_policy_none.json"
        )),
        response(include_str!(
            "../fixtures/storage/get_bucket_versioning_off.json"
        )),
        response(include_str!(
            "../fixtures/storage/get_bucket_versioning_suspended.json"
        )),
        response(r#"{"success":true,"data":{"versioning":true,"versioningStatus":"Future"}}"#),
        response(r#"{"success":true,"data":{"encryption":null}}"#),
        response(r#"{"success":true,"data":{"encryption":"true"}}"#),
        response(r#"{"success":true,"data":{}}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let api = client(&server);
    let cors = api
        .get_bucket_cors(
            &ctx,
            GetBucketCORSInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(cors.rules.is_empty());
    let policy = api
        .get_bucket_policy(
            &ctx,
            GetBucketPolicyInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(policy.policy.is_empty());
    for (enabled, status) in [(false, "Off"), (false, "Suspended"), (true, "Future")] {
        let result = api
            .get_bucket_versioning(
                &ctx,
                GetBucketVersioningInput {
                    project_id: project(),
                    bucket: target(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!((result.enabled, result.status.as_str()), (enabled, status));
    }
    for _ in 0..3 {
        let failure = api
            .get_bucket_encryption(
                &ctx,
                GetBucketEncryptionInput {
                    project_id: project(),
                    bucket_name: target(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            failure
                .error()
                .api_error()
                .is_some_and(|error| error.code() == "InvalidResponse")
        );
    }
    assert_eq!(server.requests(), 9);
}

#[tokio::test]
async fn bucket_create_preserves_invalid_name_refusal_without_readback() {
    let server = Server::start(vec![
        response(REGIONS),
        response(include_str!(
            "../fixtures/storage/error_envelope_invalid_name.json"
        )),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_bucket(
            &ctx,
            CreateBucketInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(failure.error().has_identity(ErrorClass::InvalidInput));
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|error| error.code() == "112")
    );
    assert!(
        failure
            .error()
            .detail::<greennode_sdk::RecoveryAdvice>()
            .is_none()
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn bucket_delete_retains_a_caller_deadline_during_the_poll_pause() {
    let server = Server::start(vec![
        response(REGIONS),
        response(EMPTY),
        response(OK),
        response(EMPTY),
    ]);
    let clock = Arc::new(AdvanceOnSleep(
        greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(3),
    ));
    let api = clock_client(&server, clock.clone());
    let (ctx, _) = RequestContext::new();
    let ctx = ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(3));
    let failure = api
        .delete_bucket(
            &ctx,
            DeleteBucketInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::DeadlineExceeded));
    assert!(!failure.error().has_identity(ErrorClass::NotSettled));
}

#[tokio::test]
async fn bucket_delete_settlement_deadline_reports_an_unconfirmed_write() {
    let server = Server::start(vec![
        response(REGIONS),
        response(EMPTY),
        response(OK),
        response(EMPTY),
    ]);
    let clock = Arc::new(AdvanceOnSleep(
        greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        Duration::from_secs(30),
    ));
    let api = clock_client(&server, clock);
    let (ctx, _) = RequestContext::new();
    let failure = api
        .delete_bucket(
            &ctx,
            DeleteBucketInput {
                project_id: project(),
                bucket: target(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(!failure.error().has_identity(ErrorClass::DeadlineExceeded));
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.message().contains("after 30s"))
    );
}

#[tokio::test]
async fn bucket_policy_accepts_unpaired_surrogates_and_sends_original_policy() {
    let policy = POLICY.replace("arn:aws:s3:::box.a_1/*", r"\uD800");
    let server = Server::start(vec![response(REGIONS), response(OK)]);
    let (ctx, _) = RequestContext::new();
    assert!(
        client(&server)
            .put_bucket_policy(
                &ctx,
                PutBucketPolicyInput {
                    project_id: project(),
                    bucket: target(),
                    policy: policy.clone(),
                    ..Default::default()
                }
            )
            .await
            .is_ok()
    );
    let bodies = server.bodies();
    let payload: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert!(payload["policy"].as_str() == Some(&policy));
}

#[test]
fn bucket_policy_diagnostic_names_only_the_required_spelling() {
    let error = policy_has_public_principal(r#"{"ſtatement":[]}"#).unwrap_err();
    assert_eq!(error.class(), ErrorClass::InvalidInput);
    assert!(!format!("{error}").contains("ſtatement"));
    assert!(!format!("{error:?}").contains("ſtatement"));
    assert!(error.api_error().is_some_and(|api| {
        api.message()
            .contains(r#"it has a member that must be spelled "Statement""#)
    }));
}

#[tokio::test]
async fn bucket_policy_rejects_reserved_key_before_requests() {
    let policy = POLICY.replacen(
        '{',
        r#"{"ordinary":1,"$serde_json::private::RawValue":0,"#,
        1,
    );
    assert_eq!(
        policy_has_public_principal(&policy).unwrap_err().class(),
        ErrorClass::InvalidInput
    );
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .put_bucket_policy(
            &ctx,
            PutBucketPolicyInput {
                project_id: project(),
                bucket: target(),
                policy,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let ordinary = POLICY.replacen('{', r#"{"ordinary":"$serde_json::private::RawValue","#, 1);
    assert!(policy_has_public_principal(&ordinary).is_ok());
    let server = Server::start(vec![response(REGIONS), response(OK)]);
    assert!(
        client(&server)
            .put_bucket_policy(
                &ctx,
                PutBucketPolicyInput {
                    project_id: project(),
                    bucket: target(),
                    policy: ordinary,
                    ..Default::default()
                }
            )
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 2);
}
