use super::{cache::provider_client, policy_writes::catalog, response};
use crate::iam::{
    Api, CreateGroupInput, CreateUserInput, DeleteGroupInput, DeleteUserInput, DisableUserMfaInput,
    EnableUserMfaInput, OBJECT_CAP, ResetUserPasswordInput, UpdateGroupInput, WriteError,
    read_operation, user_writes::user_write,
};
use crate::testing::flow_check_scope;
use crate::wire::product::{
    evidence::Evidence, exit, guard::Guarded, operation::RefusedGuard, redirect::Retry,
};
use crate::wire::test_server::Server;
use crate::{RecoveryAdvice, RequestContext, Secret, WriteDispatch};
use http::{Method, StatusCode};
use serde_json::{Value, json};

const EARLY: &str = "toy-early-iam-source-bearer";
const LATE: &str = "toy-late-iam-source-bearer";

fn dirty_evidence() -> Evidence {
    let mut evidence = Evidence::for_write();
    let dirty = format!(r#"{{"note":"{LATE}"}}"#);
    assert!(evidence.keep_guard_for_test("test.unrelated", dirty.as_bytes()));
    Guarded::latest((), &evidence)
        .unwrap()
        .retain_carried(&mut evidence)
        .unwrap();
    evidence
}

#[tokio::test]
async fn unrelated_dirty_receipt_does_not_block_independent_iam_requests() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"userId":"caller-1","userType":"iam-user","username":"alice"}"#,
        ),
        response("200 OK", br#"{"id":"group-1","name":"team"}"#),
        response("201 Created", br#"{"id":"user-1"}"#),
    ]);
    let client = provider_client(&server, vec![LATE, LATE, LATE]);
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let mut read_evidence = dirty_evidence();
        let caller: crate::iam::GetCallerIdentityOutput = client
            .fetch::<_, ()>(
                &ctx,
                Api::Accounts,
                &read_operation(
                    "iam.GetCallerIdentity",
                    "accounts-api/v1/auth/userinfo",
                    OBJECT_CAP,
                    false,
                ),
                &[],
                &[],
                &mut read_evidence,
            )
            .await
            .unwrap();
        assert_eq!(caller.user_id, "caller-1");

        let mut group_evidence = dirty_evidence();
        let group = client
            .fetch_group::<()>(&ctx, "group-1", false, &mut group_evidence)
            .await
            .unwrap();
        assert_eq!(group.id, "group-1");

        let mut write_evidence = dirty_evidence();
        let op = user_write(
            "iam.CreateUser",
            Method::POST,
            "accounts-api/v1/iam-users",
            Retry::Once,
            &[StatusCode::CREATED],
        );
        let password = Secret::new("Toy-pass9@word");
        let _: Value = client
            .write_user_password::<Value, ()>(
                &ctx,
                &op,
                &[],
                (Some("worker"), &password),
                &crate::wire::product::guard::SourceSet::default(),
                &mut write_evidence,
            )
            .await
            .unwrap();
    })
    .await;
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn create_group_confirmation_rechecks_acknowledgement_receipt() {
    for rotated in [true, false] {
        let ack = json!({"id": "group-1", "note": LATE}).to_string();
        let server = Server::start(vec![
            response("201 Created", ack.as_bytes()),
            response("200 OK", br#"{"id":"group-1","name":"team"}"#),
        ]);
        let tokens = if rotated {
            vec![EARLY, LATE]
        } else {
            vec![EARLY, EARLY]
        };
        let sdk = provider_client(&server, tokens);
        let (ctx, _) = RequestContext::new();
        let result = flow_check_scope("IAM create group ack source", &[], None, async {
            sdk.create_group(&ctx, CreateGroupInput::new("team")).await
        })
        .await;
        if rotated {
            let err = result.unwrap_err();
            assert_eq!(err.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(err.partial().is_none());
            assert_eq!(server.requests(), 1);
        } else {
            assert_eq!(result.unwrap().group.id, "group-1");
            assert_eq!(server.requests(), 2);
        }
    }
}

#[tokio::test]
async fn update_group_rechecks_preflight_on_write_and_confirms_without_preflight() {
    for (rotate_at, expected_requests, expect_ok) in [(1, 1, false), (2, 3, true), (99, 3, true)] {
        let preflight = json!({"id": "GROUP-1", "name": "team", "description": LATE}).to_string();
        let confirmed = json!({"id": "group-1", "name": "team", "description": "new"}).to_string();
        let server = Server::start(vec![
            response("200 OK", preflight.as_bytes()),
            response("204 No Content", b""),
            response("200 OK", confirmed.as_bytes()),
        ]);
        let mut tokens = vec![EARLY; 3];
        if rotate_at < tokens.len() {
            tokens[rotate_at..].fill(LATE);
        }
        let sdk = provider_client(&server, tokens);
        let (ctx, _) = RequestContext::new();
        let mut input = UpdateGroupInput::new("group-1");
        input.description = Some("new".into());
        let result = flow_check_scope("IAM update group preflight source", &[], None, async {
            sdk.update_group(&ctx, input).await
        })
        .await;
        assert_eq!(
            server.requests(),
            expected_requests,
            "rotate_at {rotate_at}"
        );
        if expect_ok {
            assert_eq!(result.unwrap().group.description, "new");
            assert!(server.heads()[2].starts_with(b"GET /iam/policies-api/v1/groups/group-1 "));
        } else {
            assert_eq!(result.unwrap_err().write_dispatch(), WriteDispatch::NotSent);
        }
    }
}

#[tokio::test]
async fn delete_group_rechecks_caller_and_group_receipts_independently() {
    for (dirty_producer, rotate_at) in [(0, 1), (0, 2), (1, 2)] {
        for rotated in [true, false] {
            let caller = json!({
                "userId": "caller-1",
                "userType": "iam-user",
                "username": if dirty_producer == 0 { LATE } else { "alice" }
            })
            .to_string();
            let group = json!({
                "id": "group-1",
                "mode": "iam",
                "iamUsers": [],
                "policies": [],
                "description": if dirty_producer == 1 { LATE } else { "ordinary" }
            })
            .to_string();
            let server = Server::start(vec![
                response("200 OK", caller.as_bytes()),
                response("200 OK", group.as_bytes()),
                response("204 No Content", b""),
            ]);
            let mut tokens = vec![EARLY; 3];
            if rotated {
                tokens[rotate_at..].fill(LATE);
            }
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("IAM delete group sources", &[], None, async {
                sdk.delete_group(&ctx, DeleteGroupInput::new("group-1"))
                    .await
            })
            .await;
            if rotated {
                assert_eq!(
                    result.unwrap_err().write_dispatch(),
                    WriteDispatch::NotSent,
                    "producer {dirty_producer} rotate {rotate_at}"
                );
                assert_eq!(
                    server.requests(),
                    rotate_at,
                    "producer {dirty_producer} rotate {rotate_at}"
                );
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), 3);
            }
        }
    }
}

#[tokio::test]
async fn create_user_rechecks_acknowledgement_and_lookup_page_before_confirmation() {
    for (empty_ack, expected_refused_requests, expected_clean_requests) in
        [(false, 1, 2), (true, 2, 3)]
    {
        for rotated in [true, false] {
            let mut replies = Vec::new();
            if empty_ack {
                replies.push(response("201 Created", b""));
                let page = json!({
                    "data": [{"id": "user-1", "username": "worker", "createdAt": LATE}],
                    "pageNumber": 0,
                    "pageSize": 1,
                    "totalItems": 1,
                    "totalPages": 1
                })
                .to_string();
                replies.push(response("200 OK", page.as_bytes()));
            } else {
                let ack = json!({"id": "user-1", "note": LATE}).to_string();
                replies.push(response("201 Created", ack.as_bytes()));
            }
            replies.push(response(
                "200 OK",
                br#"{"id":"user-1","username":"worker","from":"iam"}"#,
            ));
            let mut tokens = vec![EARLY; expected_clean_requests];
            if rotated {
                tokens[expected_refused_requests..].fill(LATE);
            }
            let server = Server::start(replies);
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let mut input = CreateUserInput::new("worker");
            input.password = Some(Secret::new("Toy-pass9@word"));
            let result =
                flow_check_scope("IAM create user confirmation sources", &[], None, async {
                    sdk.create_user(&ctx, input).await
                })
                .await;
            if rotated {
                let err = result.unwrap_err();
                assert_eq!(err.write_dispatch(), WriteDispatch::MayHaveBeenSent);
                assert_eq!(
                    server.requests(),
                    expected_refused_requests,
                    "empty_ack {empty_ack}"
                );
                if empty_ack {
                    assert_eq!(
                        err.error().detail::<WriteError>(),
                        Some(&WriteError::UserCreateUncertain)
                    );
                    assert!(err.partial().unwrap().candidate_id.is_empty());
                } else {
                    assert_eq!(
                        err.error().detail::<WriteError>(),
                        Some(&WriteError::CreateUnconfirmed)
                    );
                    assert!(err.partial().unwrap().created_id.is_empty());
                }
            } else {
                assert_eq!(server.requests(), expected_clean_requests);
                if empty_ack {
                    let err = result.unwrap_err();
                    assert_eq!(err.partial().unwrap().candidate_id, "user-1");
                } else {
                    assert_eq!(result.unwrap().created_id, "user-1");
                }
            }
        }
    }
}

#[tokio::test]
async fn delete_user_rechecks_caller_and_target_independently() {
    for (dirty_producer, rotate_at) in [(0, 1), (0, 2), (1, 2)] {
        for rotated in [true, false] {
            let caller = json!({
                "userId": "caller-1",
                "userType": "iam-user",
                "username": if dirty_producer == 0 { LATE } else { "alice" }
            })
            .to_string();
            let target = json!({
                "id": "user-1",
                "username": "worker",
                "from": "iam",
                "note": if dirty_producer == 1 { LATE } else { "ordinary" }
            })
            .to_string();
            let server = Server::start(vec![
                response("200 OK", caller.as_bytes()),
                response("200 OK", target.as_bytes()),
                response("204 No Content", b""),
            ]);
            let mut tokens = vec![EARLY; 3];
            if rotated {
                tokens[rotate_at..].fill(LATE);
            }
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("IAM delete user sources", &[], None, async {
                sdk.delete_user(&ctx, DeleteUserInput::new("user-1")).await
            })
            .await;
            if rotated {
                let err = result.unwrap_err();
                assert_eq!(err.write_dispatch(), WriteDispatch::NotSent);
                assert_ne!(
                    err.error().detail::<WriteError>(),
                    Some(&WriteError::OriginNotIam)
                );
                if dirty_producer == 0 {
                    assert_eq!(
                        err.error()
                            .detail::<RecoveryAdvice>()
                            .map(|advice| advice.message()),
                        Some("iam: iam.GetCallerIdentity: unsafe cached guard response")
                    );
                } else {
                    assert!(err.error().detail::<RefusedGuard>().is_some());
                }
                assert_eq!(
                    server.requests(),
                    rotate_at,
                    "producer {dirty_producer} rotate {rotate_at}"
                );
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), 3);
            }
        }
    }
}

#[tokio::test]
async fn reset_user_password_rechecks_each_guard_source_independently() {
    for (producer, dependent) in [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 4),
        (4, 5),
        (5, 6),
        (6, 7),
        (0, 7),
        (1, 7),
        (2, 7),
        (3, 7),
        (4, 7),
        (5, 7),
    ] {
        for rotated in [true, false] {
            let caller = json!({
                "userId": "caller-1",
                "userType": "iam-user",
                "username": if producer == 0 { LATE } else { "alice" }
            })
            .to_string();
            let target = json!({
                "id": "user-1",
                "username": "worker",
                "from": "iam",
                "note": if producer == 1 { LATE } else { "ordinary" }
            })
            .to_string();
            let actions = json!([{
                "action": "CreatePolicy",
                "label": "Write",
                "note": if producer == 2 { LATE } else { "ordinary" }
            }])
            .to_string();
            let direct = json!({
                "data": [{"id": "pol-1", "name": if producer == 3 { LATE } else { "reader" }}],
                "totalItems": 1
            })
            .to_string();
            let pol1 = json!({
                "id": "pol-1",
                "description": if producer == 4 { LATE } else { "ordinary" },
                "statements": [{"effect": "deny", "actions": ["iam:CreatePolicy"]}]
            })
            .to_string();
            let groups = json!([{
                "id": "grp-1",
                "policies": ["pol-2"],
                "note": if producer == 5 { LATE } else { "ordinary" }
            }])
            .to_string();
            let pol2 = json!({
                "id": "pol-2",
                "description": if producer == 6 { LATE } else { "ordinary" },
                "statements": [{"effect": "deny", "actions": ["iam:CreatePolicy"]}]
            })
            .to_string();
            let server = Server::start(vec![
                response("200 OK", caller.as_bytes()),
                response("200 OK", target.as_bytes()),
                response("200 OK", actions.as_bytes()),
                response("200 OK", direct.as_bytes()),
                response("200 OK", pol1.as_bytes()),
                response("200 OK", groups.as_bytes()),
                response("200 OK", pol2.as_bytes()),
                response("204 No Content", b""),
            ]);
            let mut tokens = vec![EARLY; 8];
            if rotated {
                tokens[dependent..].fill(LATE);
            }
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let mut input = ResetUserPasswordInput::new("user-1");
            input.password = Some(Secret::new("Toy-pass9@word"));
            let result = flow_check_scope("IAM reset password sources", &[], None, async {
                sdk.reset_user_password(&ctx, input).await
            })
            .await;
            if rotated {
                assert_eq!(
                    result.unwrap_err().write_dispatch(),
                    WriteDispatch::NotSent,
                    "producer {producer} dependent {dependent}"
                );
                assert_eq!(
                    server.requests(),
                    dependent,
                    "producer {producer} dependent {dependent}"
                );
            } else {
                assert!(
                    result.is_ok(),
                    "clean producer {producer} dependent {dependent}"
                );
                assert_eq!(server.requests(), 8);
            }
        }
    }
}

#[tokio::test]
async fn user_mfa_rechecks_guard_sources_and_confirms_without_write_only_sources() {
    for enable in [true, false] {
        let before = json!({
            "id": "USER-1",
            "from": "iam",
            "twoFactorAuth": {"googleAuthenticator": {"verified": true, "enabled": !enable}},
            "note": LATE
        })
        .to_string();
        let after = json!({
            "id": "user-1",
            "from": "iam",
            "twoFactorAuth": {"googleAuthenticator": {"verified": true, "enabled": enable}}
        })
        .to_string();
        for (rotate_at, expected_requests, expect_ok) in [(5, 5, false), (6, 7, true)] {
            let server = Server::start(vec![
                response(
                    "200 OK",
                    br#"{"userId":"caller-1","userType":"iam-user","username":"alice"}"#,
                ),
                response("200 OK", before.as_bytes()),
                catalog(),
                response("200 OK", br#"{"data":[],"totalItems":0}"#),
                response("200 OK", b"[]"),
                response("204 No Content", b""),
                response("200 OK", after.as_bytes()),
            ]);
            let mut tokens = vec![EARLY; 7];
            tokens[rotate_at..].fill(LATE);
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("IAM user MFA sources", &[], None, async {
                if enable {
                    sdk.enable_user_mfa(&ctx, EnableUserMfaInput::new("user-1", "google"))
                        .await
                } else {
                    sdk.disable_user_mfa(&ctx, DisableUserMfaInput::new("user-1", "google"))
                        .await
                }
            })
            .await;
            assert_eq!(
                server.requests(),
                expected_requests,
                "enable {enable} rotate_at {rotate_at}"
            );
            if expect_ok {
                let output = result.unwrap();
                assert!(output.changed);
                assert_eq!(output.enabled, Some(enable));
                assert!(
                    server.heads()[6]
                        .starts_with(b"GET /dashboard/accounts-api/v1/iam-users/user-1 ")
                );
            } else {
                assert_eq!(result.unwrap_err().write_dispatch(), WriteDispatch::NotSent);
            }
        }
    }
}

#[tokio::test]
async fn user_guard_target_decode_and_screen_refusals_keep_origin_not_iam() {
    let reflected = json!({"id": "user-1", "from": "iam", "username": EARLY}).to_string();
    for (label, body) in [
        ("malformed", b"{".as_slice()),
        (
            "case_variant",
            br#"{"id":"user-1","From":"iam"}"#.as_slice(),
        ),
        ("reflected", reflected.as_bytes()),
    ] {
        let server = Server::start(vec![
            response(
                "200 OK",
                br#"{"userId":"caller-1","userType":"iam-user","username":"alice"}"#,
            ),
            response("200 OK", body),
        ]);
        let sdk = provider_client(&server, vec![EARLY, EARLY]);
        let (ctx, _) = RequestContext::new();
        let err = sdk
            .delete_user(&ctx, DeleteUserInput::new("user-1"))
            .await
            .unwrap_err();
        assert_eq!(err.write_dispatch(), WriteDispatch::NotSent, "{label}");
        assert_eq!(server.requests(), 2, "{label}");
        assert_eq!(
            err.error().detail::<WriteError>(),
            Some(&WriteError::OriginNotIam),
            "{label}"
        );
    }
}

#[tokio::test]
async fn create_user_empty_id_json_ack_rechecks_receipt_on_lookup_and_confirmation() {
    let page = json!({
        "data": [{"id": "user-1", "username": "worker", "createdAt": "2025-01-01T00:00:00Z"}],
        "pageNumber": 0,
        "pageSize": 1,
        "totalItems": 1,
        "totalPages": 1
    })
    .to_string();
    for ack_body in [
        json!({"note": LATE}).to_string(),
        json!({"id": "", "note": LATE}).to_string(),
    ] {
        for (rotate_at, expected_requests, expected_candidate) in
            [(Some(1), 1, ""), (Some(2), 2, ""), (None, 3, "user-1")]
        {
            let server = Server::start(vec![
                response("201 Created", ack_body.as_bytes()),
                response("200 OK", page.as_bytes()),
                response(
                    "200 OK",
                    br#"{"id":"user-1","username":"worker","from":"iam"}"#,
                ),
            ]);
            let mut tokens = vec![EARLY; 3];
            if let Some(at) = rotate_at {
                tokens[at..].fill(LATE);
            }
            let sdk = provider_client(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let mut input = CreateUserInput::new("worker");
            input.password = Some(Secret::new("Toy-pass9@word"));
            let err = flow_check_scope("IAM create user empty-id ack receipt", &[], None, async {
                sdk.create_user(&ctx, input).await.unwrap_err()
            })
            .await;
            assert_eq!(err.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert_eq!(
                err.error().detail::<WriteError>(),
                Some(&WriteError::UserCreateUncertain)
            );
            assert_eq!(
                server.requests(),
                expected_requests,
                "ack {ack_body} rotate {rotate_at:?}"
            );
            assert_eq!(
                err.partial().unwrap().candidate_id,
                expected_candidate,
                "ack {ack_body} rotate {rotate_at:?}"
            );
        }
    }
}

#[tokio::test]
async fn screened_unsafe_cached_caller_still_classifies_as_pre_send_refusal() {
    let mut evidence = Evidence::for_write();
    let password = Secret::new("unsafe cached");
    evidence.add_operation_password(&password);
    let screened = evidence.screen_error(crate::iam::writes::unsafe_cached_error(
        "iam.GetCallerIdentity",
    ));
    assert!(
        screened
            .detail::<RecoveryAdvice>()
            .is_none_or(|advice| advice.message().is_empty())
    );
    assert!(crate::iam::user_guard::pre_send_source_refusal(
        "iam.ResetUserPassword",
        &screened
    ));

    let caller = json!({
        "userId": "caller-1",
        "userType": "iam-user",
        "username": LATE
    })
    .to_string();
    let server = Server::start(vec![
        response("200 OK", caller.as_bytes()),
        response(
            "200 OK",
            br#"{"id":"user-1","username":"worker","from":"iam"}"#,
        ),
    ]);
    let sdk = provider_client(&server, vec![EARLY, LATE]);
    let (ctx, _) = RequestContext::new();
    let mut input = ResetUserPasswordInput::new("user-1");
    input.password = Some(password);
    let err = flow_check_scope("IAM screened cached caller refusal", &[], None, async {
        sdk.reset_user_password(&ctx, input).await.unwrap_err()
    })
    .await;
    assert_eq!(err.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    assert!(
        err.error()
            .detail::<RecoveryAdvice>()
            .is_none_or(|advice| advice.message().is_empty())
    );
    assert_eq!(err.error().detail::<WriteError>(), None);
    assert!(err.error().detail::<RefusedGuard>().is_some());
}
