mod guards;

use super::*;

use greennode_sdk::WriteDispatch;
use greennode_sdk::storage::{
    AttachS3KeyInput, CreateProjectInput, CreateS3KeyInput, DeleteProjectInput, DeleteS3KeyInput,
    DetachS3KeyInput, EnsureServiceAccountPrincipalInput, ProjectNotEmpty,
};

const EMPTY: &str = r#"{"success":true,"datas":[]}"#;
const ACCEPTED: &str = r#"{"success":true}"#;
const PROJECT: &str = r#"{"projectId":"project-1","projectName":"backups","regionId":"region-id-2","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"projectTypeName":"Gold","purchaseTypeId":4,"purchaseTypeName":"Pay monthly","enableAutoRenew":false,"autoRenewPeriod":0}"#;
const CREATED_KEY: &str = r#"{"success":true,"data":{"userKeyId":"key-1","accessKey":"toy-access","secretKey":"toy-issued-secret"}}"#;
const PRINCIPAL: &str = r#"{"success":true,"data":{"subUserId":"sample:sa-account"}}"#;

fn project_list() -> String {
    format!(r#"{{"success":true,"datas":[{PROJECT}]}}"#)
}

#[tokio::test]
async fn create_project_quotes_once_then_matches_a_complete_regional_read() {
    let order = format!(r#"{{"success":true,"data":{PROJECT}}}"#);
    let after = project_list();
    let server = Server::start(catalog_replies(&[EMPTY, GOLD_QUOTE, &order, &after]));
    let (ctx, _) = RequestContext::new();
    let mut input = CreateProjectInput::new("Gold", 30);
    input.name = "backups".into();
    input.max_price = 30000.0;
    let result = client(&server).create_project(&ctx, input).await.unwrap();
    assert_eq!(result.project.unwrap().id, "project-1");
    assert_eq!(result.total_price, 30000.0);
    let heads = server.heads();
    assert!(heads[8].starts_with(b"POST /billing-api/v2/price?region_id=region-id-2 "));
    assert!(heads[9].starts_with(b"POST /internal/v2/orders?region_id=region-id-2 "));
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[9]).unwrap();
    assert_eq!(body["resourceInfo"]["enableAutoRenew"], false);
    assert_eq!(body["resourceInfo"]["projectName"], "backups");
    assert_eq!(server.requests(), 11);
}

#[tokio::test]
async fn delete_project_refuses_incomplete_or_nonempty_buckets_before_sending() {
    let projects = project_list();
    for (buckets, nonempty) in [
        (r#"{"success":true,"isNext":true,"datas":[]}"#, false),
        (r#"{"success":true,"datas":[{"name":"test-bucket"}]}"#, true),
    ] {
        let server = Server::start(
            [REGIONS, &projects, buckets]
                .into_iter()
                .map(response)
                .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = client(&server)
            .delete_project(&ctx, DeleteProjectInput::new("project-1"))
            .await
            .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(
            failure.error().detail::<ProjectNotEmpty>().is_some(),
            nonempty
        );
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn delete_project_sends_once_after_empty_bucket_check_and_confirms_absence() {
    let projects = project_list();
    let server = Server::start(
        [REGIONS, &projects, EMPTY, ACCEPTED, EMPTY]
            .into_iter()
            .map(response)
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    client(&server)
        .delete_project(&ctx, DeleteProjectInput::new("project-1"))
        .await
        .unwrap();
    let heads = server.heads();
    assert!(heads[2].starts_with(b"GET /internal/v1/ceph/projects/project-1?limit=1000 "));
    assert!(heads[3].starts_with(b"DELETE /internal/v1/projects/project-1?region_id=region-id-2 "));
    assert!(
        server.bodies()[3] == b"{}",
        "unexpected project DELETE body"
    );
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn key_mutations_and_principal_send_the_documented_targets() {
    let server = Server::start(vec![
        response(REGIONS),
        status_response("201 Created", CREATED_KEY),
        response(ACCEPTED),
        response(ACCEPTED),
        status_response("204 No Content", ""),
        response(PRINCIPAL),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let made = client
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap();
    assert!(made.secret_key().expose_secret() == "toy-issued-secret");
    assert!(
        !serde_json::to_string(&made)
            .unwrap()
            .contains("toy-issued-secret")
    );
    client
        .attach_s3_key(
            &ctx,
            AttachS3KeyInput::new("project-1", "key-1", "account-1"),
        )
        .await
        .unwrap();
    client
        .detach_s3_key(&ctx, DetachS3KeyInput::new("project-1", "key-1"))
        .await
        .unwrap();
    client
        .delete_s3_key(&ctx, DeleteS3KeyInput::new("project-1", "key-1"))
        .await
        .unwrap();
    let principal = client
        .ensure_service_account_principal(
            &ctx,
            EnsureServiceAccountPrincipalInput::new("project-1", "account-1"),
        )
        .await
        .unwrap();
    assert_eq!(
        principal.principal_arn,
        "arn:aws:iam:::user/sample:sa-account"
    );
    for (head, target) in server.heads().iter().skip(1).zip([
        "POST /internal/v1/users/s3_keys ", "PUT /internal/v1/users/s3_keys/key-1/attach ",
        "PUT /internal/v1/users/s3_keys/key-1/detach ", "DELETE /internal/v1/users/s3_keys/key-1 ",
        "GET /internal/v1/users/details?generated=true&iam_account_id=sa-account-1&project_id=project-1 ",
    ]) { assert!(head.starts_with(target.as_bytes())); }
    assert_eq!(server.requests(), 6);
}

#[tokio::test]
async fn key_creation_is_sent_once_and_ambiguous_reply_has_no_key_for_cleanup() {
    let server = Server::start(vec![
        response(REGIONS),
        status_response("500 Internal Server Error", CREATED_KEY),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
    assert!(
        !failure
            .error()
            .api_error()
            .unwrap()
            .message()
            .contains("toy-issued-secret")
    );
}

#[tokio::test]
async fn key_creation_refuses_an_issued_secret_that_is_the_transport_token() {
    let body = CREATED_KEY.replace("toy-issued-secret", "toy-storage-token");
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn key_delete_and_principal_retry_503_but_key_attachment_does_not() {
    let (ctx, _) = RequestContext::new();
    let deletion = Server::start(vec![
        response(REGIONS),
        status_response("503 Service Unavailable", "{}"),
        response(ACCEPTED),
    ]);
    client(&deletion)
        .delete_s3_key(&ctx, DeleteS3KeyInput::new("project-1", "key-1"))
        .await
        .unwrap();
    assert_eq!(deletion.requests(), 3);
    assert!(
        deletion
            .heads()
            .iter()
            .skip(1)
            .all(|head| head.starts_with(b"DELETE /internal/v1/users/s3_keys/key-1 "))
    );

    let registration = Server::start(vec![
        response(REGIONS),
        status_response("503 Service Unavailable", "{}"),
        response(PRINCIPAL),
    ]);
    client(&registration)
        .ensure_service_account_principal(
            &ctx,
            EnsureServiceAccountPrincipalInput::new("project-1", "account-1"),
        )
        .await
        .unwrap();
    assert_eq!(registration.requests(), 3);
    assert!(
        registration
            .heads()
            .iter()
            .skip(1)
            .all(|head| head.starts_with(b"GET /internal/v1/users/details?"))
    );

    let attachment = Server::start(vec![
        response(REGIONS),
        status_response("503 Service Unavailable", "{}"),
        response(ACCEPTED),
    ]);
    let error = client(&attachment)
        .attach_s3_key(
            &ctx,
            AttachS3KeyInput::new("project-1", "key-1", "account-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(attachment.requests(), 2);
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn principal_does_not_retry_http_500() {
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![
        response(REGIONS),
        status_response("500 Internal Server Error", "{}"),
        response(PRINCIPAL),
    ]);
    let failure = client(&server)
        .ensure_service_account_principal(
            &ctx,
            EnsureServiceAccountPrincipalInput::new("project-1", "account-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().status(), Some(500));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn principal_refreshes_a_rejected_token_and_resends_once() {
    let server = Server::start(vec![
        response(REGIONS),
        status_response("401 Unauthorized", "{}"),
        response(PRINCIPAL),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    client
        .ensure_service_account_principal(
            &ctx,
            EnsureServiceAccountPrincipalInput::new("project-1", "account-1"),
        )
        .await
        .unwrap();
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn key_creation_delivers_only_the_issued_secret_from_an_unclean_acknowledgement() {
    let body = CREATED_KEY.replace(
        "\"accessKey\":",
        "\"unknown\":\"toy-storage-token\",\"accessKey\":",
    );
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    let private = greennode_sdk::storage::issued_s3_key_secret(&failure).unwrap();
    assert!(private.expose_secret() == "toy-issued-secret");
    assert!(!format!("{failure:?}").contains("toy-issued-secret"));
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn key_creation_withholds_an_issued_secret_when_admission_fails() {
    let issued = "k".repeat(131_073);
    let body = CREATED_KEY.replace("toy-issued-secret", &issued);
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert!(greennode_sdk::storage::issued_s3_key_secret(&failure).is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn project_delete_refuses_a_reflected_bucket_guard() {
    let projects = project_list();
    let buckets = r#"{"success":true,"datas":[],"unknown":"toy-storage-token"}"#;
    let server = Server::start(
        [REGIONS, &projects, buckets]
            .into_iter()
            .map(response)
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .delete_project(&ctx, DeleteProjectInput::new("project-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn project_quote_screens_go_number_spelling_and_field_order() {
    let server = Server::start(catalog_replies(&[GOLD_QUOTE]));
    let (ctx, _) = RequestContext::new();
    let failure = client_with_token(&server, r#"30000,"OriginalPrice":"#)
        .quote_create_project(&ctx, CreateProjectInput::new("Gold", 30))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 8);
}

#[tokio::test]
async fn storage_prices_recheck_the_full_catalogue_receipt_before_retry() {
    use greennode_sdk::storage::ListStoragePricesInput;

    for (marker, expected_requests) in [("abc", 2), ("clean", 9)] {
        let regions = format!(
            r#"{{"success":true,"datas":[{{"regionId":"region-id-2","regionName":"HCM04","description":"{marker}"}}]}}"#
        );
        let mut replies = catalog_replies(&[GOLD_QUOTE]);
        replies[0] = response(&regions);
        replies.insert(1, status_response("401 Unauthorized", "{}"));
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
        let client = Client::new(
            &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
        );
        let (ctx, _) = RequestContext::new();
        let result = client
            .list_storage_prices(
                &ctx,
                ListStoragePricesInput {
                    type_name: "Gold".into(),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(result.is_ok(), expected_requests == 9);
        assert_eq!(server.requests(), expected_requests);
    }
}

#[tokio::test]
async fn storage_project_confirmation_rechecks_acknowledgement_before_resend() {
    let order = format!(r#"{{"success":true,"data":{PROJECT},"unknown":"abc"}}"#);
    let mut replies = catalog_replies(&[EMPTY, GOLD_QUOTE, &order]);
    replies.extend([
        status_response("401 Unauthorized", "{}"),
        response(&project_list()),
    ]);
    let server = Server::start(replies);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = CreateProjectInput::new("Gold", 30);
    input.name = "backups".into();
    input.max_price = 30000.0;
    let failure = client.create_project(&ctx, input).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(
        failure
            .partial()
            .is_none_or(|partial| partial.project.is_none())
    );
    assert_eq!(server.requests(), 11);
}

#[tokio::test]
async fn key_cleanup_requires_a_clean_absence_response() {
    let gone = r#"{"success":false,"code":114}"#;
    for (reply, deleted) in [
        (status_response("500 Internal Server Error", gone), false),
        (
            status_response(
                "500 Internal Server Error",
                r#"{"success":false,"code":114,"message":"toy-storage-token"}"#,
            ),
            false,
        ),
        (response(gone), true),
        (status_response("404 Not Found", "{}"), false),
        (
            status_response("404 Not Found", r#"{"message":"toy-storage-token"}"#),
            false,
        ),
    ] {
        let server = Server::start(vec![response(REGIONS), response(CREATED_KEY), reply]);
        let (ctx, _) = RequestContext::new();
        let mut issued = client(&server)
            .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
            .await
            .unwrap();
        assert_eq!(issued.discard_after_delivery_failure().await, deleted);
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn rejected_key_create_withholds_the_ambiguous_issued_value() {
    let marker = "toy-ambiguous-credential";
    let body = format!(
        r#"{{"success":false,"code":112,"errorMsg":"{marker}","data":{{"SecretKey":"{marker}"}}}}"#
    );
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .api_error()
            .is_none_or(|api| !api.message().contains(marker)),
        "issued value appeared in SDK diagnostics"
    );
    assert!(failure.partial().is_none());
    assert!(greennode_sdk::storage::issued_s3_key_secret(&failure).is_none());
}

#[tokio::test]
async fn key_create_screens_the_peer_project_id_before_replacing_it() {
    let body = CREATED_KEY.replace(
        "\"accessKey\":",
        "\"projectId\":\"toy-issued-secret\",\"accessKey\":",
    );
    let server = Server::start(vec![response(REGIONS), response(&body)]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await;
    let Err(failure) = result else {
        panic!("reflected project ID was accepted");
    };
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.partial().is_none());
}

#[tokio::test]
async fn unexpected_key_success_has_operation_specific_recovery() {
    let (ctx, _) = RequestContext::new();
    let create = Server::start(vec![
        response(REGIONS),
        status_response("204 No Content", ""),
    ]);
    let failure = client(&create)
        .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<greennode_sdk::RecoveryAdvice>()
            .is_some()
    );
    let attach = Server::start(vec![
        response(REGIONS),
        status_response("201 Created", ACCEPTED),
    ]);
    let failure = client(&attach)
        .attach_s3_key(&ctx, AttachS3KeyInput::new("project-1", "key-1", "sa-1"))
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<greennode_sdk::RecoveryAdvice>()
            .is_some()
    );
}

#[tokio::test]
async fn storage_prices_stop_on_rate_limits_and_wrapped_auth_errors() {
    use greennode_sdk::storage::ListStoragePricesInput;
    for first in [
        response(r#"{"success":false,"code":429}"#),
        response(r#"{"success":false,"code":401}"#),
    ] {
        let mut replies = catalog_replies(&[GOLD_QUOTE, ARCHIVE_QUOTE]);
        replies[7] = first;
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let result = client(&server)
            .list_storage_prices(
                &ctx,
                ListStoragePricesInput {
                    allow_partial: true,
                    ..Default::default()
                },
            )
            .await;
        assert!(result.is_err());
        assert_eq!(server.requests(), 8);
    }
}

#[tokio::test]
async fn storage_prices_reuse_a_management_region_receipt() {
    use greennode_sdk::storage::ListStoragePricesInput;
    let mut replies = vec![response(REGIONS), response(PROJECTS)];
    replies.extend(catalog_replies(&[GOLD_QUOTE]).into_iter().skip(1));
    let server = Server::start(replies);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    let output = client
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                max_requests: 7,
                type_name: "Gold".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(output.metadata.requests, 7);
    assert_eq!(server.requests(), 9);

    let mut replies = catalog_replies(&[GOLD_QUOTE]);
    replies.push(response(PROJECTS));
    let server = Server::start(replies);
    let client = super::client(&server);
    let output = client
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                max_requests: 8,
                type_name: "Gold".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(output.metadata.requests, 8);
    client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    assert_eq!(server.requests(), 9);
}

#[tokio::test]
async fn conflicting_project_catalogue_identity_fails_before_config_reads() {
    for (at, fixture) in [(1, PROJECT_TYPES), (2, PURCHASE_TYPES)] {
        let mut value: serde_json::Value = serde_json::from_str(fixture).unwrap();
        let rows = value["datas"].as_array_mut().unwrap();
        let mut conflicting = rows[0].clone();
        conflicting["title"] = "Conflicting title".into();
        rows.push(conflicting);
        let mut replies = catalog_replies(&[GOLD_QUOTE]);
        replies[at] = response(&value.to_string());
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let failure = client(&server)
            .quote_create_project(&ctx, CreateProjectInput::new("Gold", 30))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
        assert_eq!(server.requests(), at + 1);
    }
}

#[tokio::test]
async fn project_writes_report_expiration_during_inventory_reads() {
    use greennode_sdk::testing::ResponseBodyClock;
    use std::time::Duration;

    for (create, seconds, expected) in [
        (true, 120, "project readiness timed out after 120s"),
        (false, 60, "project still present after 60s"),
    ] {
        let order = format!(r#"{{"success":true,"data":{PROJECT}}}"#);
        let mut replies = if create {
            catalog_replies(&[EMPTY, GOLD_QUOTE, &order])
        } else {
            [REGIONS, &project_list(), EMPTY, ACCEPTED]
                .into_iter()
                .map(response)
                .collect()
        };
        let (received, waiting) = tokio::sync::oneshot::channel();
        replies.push(Response::StallBeforeHead(received));
        let count = replies.len();
        let server = Server::start(replies);
        let clock = Arc::new(ResponseBodyClock::new());
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-storage-token"));
        let options = with_product_loopback(Product::Storage, options, &server);
        let client = Client::new(
            &Config::new(greennode_sdk::testing::with_clock(options, clock.clone())).unwrap(),
        );
        let (ctx, _) = RequestContext::new();
        let (error, ()) = tokio::join!(
            async {
                if create {
                    let mut input = CreateProjectInput::new("Gold", 30);
                    input.name = "backups".into();
                    input.max_price = 30000.0;
                    client
                        .create_project(&ctx, input)
                        .await
                        .unwrap_err()
                        .into_parts()
                        .0
                } else {
                    client
                        .delete_project(&ctx, DeleteProjectInput::new("project-1"))
                        .await
                        .unwrap_err()
                        .into_parts()
                        .0
                }
            },
            async {
                waiting.await.unwrap();
                clock.advance(Duration::from_secs(seconds));
            }
        );
        assert!(error.has_identity(ErrorClass::NotSettled));
        assert!(error.has_identity(ErrorClass::DeadlineExceeded));
        assert!(
            error
                .detail::<greennode_sdk::RecoveryAdvice>()
                .unwrap()
                .message()
                .contains(expected)
        );
        assert_eq!(server.requests(), count);
    }
}

#[path = "writes/price_cap.rs"]
mod price_cap;
