use super::*;
use crate::ErrorClass;
use crate::wire::product::{evidence::Evidence, exit};
use std::time::Duration;

const CREATED_KEY: &str = r#"{"success":true,"data":{"userKeyId":"key-1","accessKey":"toy-access","secretKey":"toy-issued-secret"}}"#;
const PROJECT: &str = r#"{"projectId":"project-1","projectName":"backups","regionId":"region-id-2","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"purchaseTypeId":4,"enableAutoRenew":false}"#;

fn project_input() -> CreateProjectInput {
    let mut input = CreateProjectInput::new("Gold", 30);
    input.name = "backups".into();
    input.max_price = 30_000.0;
    input
}

fn project_replies(tail: impl IntoIterator<Item = Response>) -> Server {
    Server::start(
        [REGIONS, TYPES, PURCHASES]
            .into_iter()
            .chain(CONFIG)
            .chain([PROJECTS, QUOTE])
            .map(|body| response("200 OK", body))
            .chain(tail)
            .collect(),
    )
}

#[tokio::test]
async fn revoked_key_delivery_refuses_before_fetching_another_token() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        response("201 Created", CREATED_KEY),
    ]);
    let provider = Arc::new(Rotate(0.into(), usize::MAX));
    let client = configured_client(
        &server,
        ConfigOptions::default().with_credentials_provider(provider.clone()),
    );
    let (ctx, _) = RequestContext::new();
    let mut key = client
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap();
    exit::scope(async {
        let filler = Evidence::new();
        let mut kept = Vec::new();
        while let Some(receipt) = filler.retain_test_receipt("test.occupy", b"{}") {
            kept.push(receipt);
        }
        assert!(key.acknowledged.recheck(&filler).is_err());
        drop(kept);
    })
    .await;
    assert!(key.attach_for_delivery(&ctx, "account-1").await.is_err());
    assert!(!key.discard_after_delivery_failure().await);
    assert_eq!(server.requests(), 2);
    assert_eq!(provider.0.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn clean_key_delivery_imports_its_sources_across_scopes() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        response("201 Created", CREATED_KEY),
        response("200 OK", r#"{"success":true}"#),
        response("204 No Content", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut key = crate::testing::flow_check_scope(
        "create key",
        None,
        client(&server, usize::MAX).create_s3_key(&ctx, CreateS3KeyInput::new("project-1")),
    )
    .await
    .unwrap();
    crate::testing::flow_check_scope(
        "attach created key",
        None,
        key.attach_for_delivery(&ctx, "account-1"),
    )
    .await
    .unwrap();
    assert!(
        crate::testing::flow_check_scope(
            "clean up created key",
            None,
            key.discard_after_delivery_failure()
        )
        .await
    );
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn project_timeout_does_not_release_a_superseded_poll_project() {
    let pending = PROJECT.replace(r#""status":1"#, r#""status":0"#);
    let pending = format!(
        r#"{{"success":true,"datas":[{}]}}"#,
        pending.replacen('{', &format!(r#"{{"trace":"{LATER}","#), 1)
    );
    let order = format!(r#"{{"success":true,"data":{PROJECT}}}"#);
    let (stalled, reached) = tokio::sync::oneshot::channel();
    let server = project_replies([
        response("200 OK", &order),
        response("200 OK", &pending),
        response("200 OK", PROJECTS),
        Response::StallBeforeHead(stalled),
    ]);
    let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let client = configured_client(
        &server,
        ConfigOptions::default()
            .with_clock(Arc::new(crate::testing::clock_advancing_on_sleep(
                clock.clone(),
                Duration::from_secs(2),
            )))
            .with_credentials_provider(Arc::new(Rotate(0.into(), 12))),
    );
    let (ctx, _) = RequestContext::new();
    let (result, ()) = tokio::join!(client.create_project(&ctx, project_input()), async {
        reached.await.unwrap();
        clock.advance(Duration::from_secs(121));
    });
    let failure = result.unwrap_err();
    assert_eq!(server.requests(), 13);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotSettled));
    assert!(
        failure
            .partial()
            .is_none_or(|output| output.project.is_none())
    );
}

#[tokio::test]
async fn renewal_confirmation_stays_in_the_original_region_after_cache_refresh() {
    let (ready, received) = tokio::sync::oneshot::channel();
    let (release, proceed) = tokio::sync::oneshot::channel();
    let accepted = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{ACCEPTED}",
        ACCEPTED.len()
    );
    let replacement = r#"{"success":true,"datas":[{"regionId":"replacement","regionName":"HCM04"},{"regionId":"new-region","regionName":"NEW"}]}"#;
    let manual = ACTIVE.replace(
        r#""enableAutoRenew":true,"autoRenewPeriod":1"#,
        r#""enableAutoRenew":false,"autoRenewPeriod":0"#,
    );
    let manual_billing = AUTO
        .replace("AUTO-RENEW", "MANUAL")
        .replace(r#""renewPeriod":1"#, r#""renewPeriod":null"#);
    let server = Server::start(
        [REGIONS, ACTIVE, AUTO, ACCOUNT]
            .into_iter()
            .map(|body| response("200 OK", body))
            .chain([Response::Gated {
                ready,
                proceed,
                response: accepted.into_bytes(),
            }])
            .chain(
                [replacement, PROJECTS, &manual, &manual_billing]
                    .into_iter()
                    .map(|body| response("200 OK", body)),
            )
            .collect(),
    );
    let client = client(&server, usize::MAX);
    let refresh = client.clone();
    let (ctx, _) = RequestContext::new();
    let (result, ()) = tokio::join!(
        client.put_project_auto_renew(&ctx, disable_renewal()),
        async {
            received.await.unwrap();
            refresh
                .list_projects(
                    &ctx,
                    ListProjectsInput {
                        region: "NEW".into(),
                    },
                )
                .await
                .unwrap();
            release.send(()).unwrap();
        }
    );
    assert_eq!(server.requests(), 9);
    assert!(
        server.heads()[7]
            .windows(b"region: region-id-2".len())
            .any(|line| line == b"region: region-id-2")
    );
    assert!(result.unwrap().changed);
}

#[tokio::test]
async fn bucket_delete_does_not_continue_after_a_mis_cased_success_field() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        response(
            "200 OK",
            r#"{"success":true,"data":{"name":"bucket-a","count":0}}"#,
        ),
        response("204 No Content", ""),
        response("200 OK", r#"{"Success":true,"data":{"name":"bucket-a"}}"#),
        response("404 Not Found", "{}"),
    ]);
    let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let client = configured_client(
        &server,
        ConfigOptions::default()
            .with_static_token(Secret::new("toy-storage-token"))
            .with_clock(Arc::new(crate::testing::clock_advancing_on_sleep(
                clock,
                Duration::from_secs(1),
            ))),
    );
    let (ctx, _) = RequestContext::new();
    let result = client
        .delete_bucket(
            &ctx,
            DeleteBucketInput {
                project_id: "project-1".into(),
                bucket: "bucket-a".into(),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(server.requests(), 4);
    let failure = result.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn standalone_bucket_setting_stops_at_the_first_redirect() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        Response::Raw(
            b"HTTP/1.1 302 Found\r\nLocation: /settings\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ),
        response("200 OK", r#"{"success":true,"data":{"rules":[]}}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server, usize::MAX)
        .get_bucket_cors(
            &ctx,
            GetBucketCORSInput {
                project_id: "project-1".into(),
                bucket: "bucket-a".into(),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(server.requests(), 2);
    let failure = result.unwrap_err();
    let error = failure.error();
    assert!(crate::wire::product::operation::TerminalGuardRedirect::is_in(error));
    assert_eq!(error.http_status(), Some(http::StatusCode::FOUND));
    let api = error.api_error().unwrap();
    assert_eq!(api.status(), None);
    assert!(!api.retryable());
}

#[tokio::test]
async fn storage_renewal_truncated_write_reconciles_and_keeps_terminal_error() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        response("200 OK", ACTIVE),
        response("200 OK", AUTO),
        response("200 OK", ACCOUNT),
        Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
        response("200 OK", ACTIVE),
        response("200 OK", AUTO),
    ]);
    let failure = client(&server, usize::MAX)
        .put_project_auto_renew(&RequestContext::new().0, disable_renewal())
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 7);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().receipt_refused());
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(
        failure.partial().unwrap().state.as_ref().unwrap().enabled,
        Some(true)
    );
}

#[tokio::test]
async fn storage_renewal_truncated_confirmation_stops_polling() {
    let server = Server::start(vec![
        response("200 OK", REGIONS),
        response("200 OK", ACTIVE),
        response("200 OK", AUTO),
        response("200 OK", ACCOUNT),
        response("200 OK", ACCEPTED),
        Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let failure = client(&server, usize::MAX)
        .put_project_auto_renew(&RequestContext::new().0, disable_renewal())
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 6);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.error().receipt_refused());
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn storage_renewal_uses_private_rejection_even_when_its_code_is_screened() {
    for (fill, requests, class) in [(0, 7, ErrorClass::Api), (508, 5, ErrorClass::NotSettled)] {
        let server = Server::start(
            [REGIONS, ACTIVE, AUTO, ACCOUNT, REJECTED, ACTIVE, AUTO]
                .into_iter()
                .map(|body| response("200 OK", body))
                .collect(),
        );
        let client = configured_client(
            &server,
            ConfigOptions::default().with_static_token(Secret::new("AutoRenewRejected")),
        );
        let (ctx, _) = RequestContext::new();
        let failure = exit::scope(async {
            let filler = Evidence::new();
            let _kept: Vec<_> = (0..fill)
                .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
                .collect();
            client
                .put_project_auto_renew(&ctx, disable_renewal())
                .await
                .unwrap_err()
        })
        .await;
        assert_eq!(server.requests(), requests);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(failure.error().class(), class);
        assert!(
            !failure
                .error()
                .api_error()
                .unwrap()
                .code()
                .contains("AutoRenewRejected")
        );
    }
}

#[tokio::test]
async fn project_echo_and_http_refusal_decode_under_their_response_budgets() {
    let order = format!(r#"{{"success":true,"data":{PROJECT}}}"#);
    let settled = format!(r#"{{"success":true,"datas":[{PROJECT}]}}"#);
    let (ctx, _) = RequestContext::new();
    WRITE_DECODE_BUDGETS
        .scope(Default::default(), async {
            let rejected =
                project_replies([response("403 Forbidden", r#"{"success":false,"code":403}"#)]);
            let failure = client(&rejected, usize::MAX)
                .create_project(&ctx, project_input())
                .await
                .unwrap_err();
            assert_eq!(rejected.requests(), 10);
            assert_eq!(failure.error().api_error().unwrap().code(), "403");
            let accepted =
                project_replies([response("200 OK", &order), response("200 OK", &settled)]);
            let output = client(&accepted, usize::MAX)
                .create_project(&ctx, project_input())
                .await
                .unwrap();
            assert_eq!(accepted.requests(), 11);
            assert_eq!(output.project.unwrap().id, "project-1");
            WRITE_DECODE_BUDGETS
                .with(|budgets| assert_eq!(budgets.borrow().as_slice(), &[true, true]));
        })
        .await;
}

#[tokio::test]
async fn bucket_setting_write_rejects_mis_cased_ack_without_probing_the_bucket() {
    let (ctx, _) = RequestContext::new();
    let mis_cased = Server::start(vec![
        response("200 OK", REGIONS),
        response("200 OK", r#"{"Success":true}"#),
        response("404 Not Found", "{}"),
    ]);
    let failure = client(&mis_cased, usize::MAX)
        .put_bucket_versioning(
            &ctx,
            PutBucketVersioningInput {
                project_id: "project-1".into(),
                bucket: "bucket-a".into(),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(mis_cased.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert!(!failure.error().has_class(ErrorClass::NotFound));

    let empty = Server::start(vec![
        response("200 OK", REGIONS),
        response("200 OK", ""),
        response("404 Not Found", "{}"),
    ]);
    let failure = client(&empty, usize::MAX)
        .put_bucket_versioning(
            &ctx,
            PutBucketVersioningInput {
                project_id: "project-1".into(),
                bucket: "bucket-a".into(),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(empty.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_class(ErrorClass::NotFound));
}

#[tokio::test]
async fn http_200_project_refusal_decodes_code_once_under_budget() {
    let (ctx, _) = RequestContext::new();
    ACK_CODE_DECODE_BUDGETS
        .scope(Default::default(), async {
            let refused =
                project_replies([response("200 OK", r#"{"success":false,"code":"403"}"#)]);
            let failure = client(&refused, usize::MAX)
                .create_project(&ctx, project_input())
                .await
                .unwrap_err();
            assert_eq!(refused.requests(), 10);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(
                failure
                    .error()
                    .detail::<crate::storage::write_wire::ProjectWriteRefused>()
                    .is_some()
            );
            assert!(!failure.error().has_identity(ErrorClass::NotSettled));
            assert_eq!(failure.error().api_error().unwrap().code(), "403");
            ACK_CODE_DECODE_BUDGETS
                .with(|budgets| assert_eq!(budgets.borrow().as_slice(), &[true]));
        })
        .await;
}

#[tokio::test]
async fn http_200_key_cleanup_decodes_code_once_under_budget() {
    let (ctx, _) = RequestContext::new();
    for (code, expected_deleted) in [("114", true), ("112", false)] {
        ACK_CODE_DECODE_BUDGETS
            .scope(Default::default(), async {
                let server = Server::start(vec![
                    response("200 OK", REGIONS),
                    response("201 Created", CREATED_KEY),
                    response("200 OK", &format!(r#"{{"success":false,"code":"{code}"}}"#)),
                ]);
                let mut key = client(&server, usize::MAX)
                    .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
                    .await
                    .unwrap();
                assert_eq!(key.discard_after_delivery_failure().await, expected_deleted);
                assert_eq!(server.requests(), 3);
                ACK_CODE_DECODE_BUDGETS
                    .with(|budgets| assert_eq!(budgets.borrow().as_slice(), &[true]));
            })
            .await;
    }
}
