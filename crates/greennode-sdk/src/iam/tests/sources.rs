use super::{
    cache::provider_client,
    policy_writes::{catalog, input},
    response,
};
use crate::iam::{CreateServiceAccountInput, UpdatePolicyInput};
use crate::testing::flow_check_scope;
use crate::wire::test_server::Server;
use crate::{RequestContext, WriteDispatch};
use serde_json::json;

const LATE: &str = "toy-late-attachment-bearer";
const EARLY: &str = "toy-first-attachment-bearer";

#[tokio::test]
async fn policy_lookups_recheck_each_attachment_source() {
    for (producer, dependent) in [(3, 6), (6, 7), (7, 8), (8, 9)] {
        for rotated in [true, false] {
            let policy = json!({"id":"target-policy", "name":"reader", "description":"old", "manager":"user", "statements":[{"effect":"deny", "actions":["iam:CreatePolicy"], "resources":["*"]}]});
            let mut bodies = vec![
                policy.clone(),
                json!([{"id":"attached-group", "description":if producer == 3 { LATE } else { "ordinary" }}]),
                json!([]),
                json!([]),
                json!({"id":"attached-group", "mode":"iam", "policies":[], "iamUsers":["group-member"], "description":if producer == 6 { LATE } else { "ordinary" }}),
                json!({"data":[], "totalItems":0}),
            ];
            if producer == 7 {
                bodies[5] =
                    json!({"data":[{"id":"attached-policy", "description":LATE}], "totalItems":1});
            } else if producer == 8 {
                bodies.push(json!([{"id":"member-group", "policies":["attached-policy"], "description":LATE}]));
            } else {
                bodies.push(json!([]));
            }
            if producer >= 7 {
                bodies.push(json!({"id":"attached-policy", "statements":[{"effect":"deny"}]}));
                if producer == 7 {
                    bodies.push(json!([]));
                }
            }
            let mut replies = vec![response(
                "200 OK",
                br#"{"userId":"test-caller", "userType":"iam-user"}"#,
            )];
            replies.push(response("200 OK", bodies[0].to_string().as_bytes()));
            replies.push(catalog());
            replies.extend(
                bodies[1..]
                    .iter()
                    .map(|body| response("200 OK", body.to_string().as_bytes())),
            );
            replies.push(response("204 No Content", b""));
            replies.push(response("200 OK", policy.to_string().as_bytes()));
            let clean_count = replies.len();
            let server = Server::start(replies);
            let mut bearers = vec![EARLY; clean_count];
            if rotated {
                bearers[dependent..].fill(LATE);
            }
            let sdk = provider_client(&server, bearers);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("IAM attachment source chain", &[], None, async {
                sdk.update_policy(&ctx, UpdatePolicyInput::new("target-policy"))
                    .await
            })
            .await;
            if rotated {
                assert_eq!(result.unwrap_err().write_dispatch(), WriteDispatch::NotSent);
                assert_eq!(server.requests(), dependent, "source response {producer}");
            } else {
                assert!(
                    result.is_ok(),
                    "clean source response {producer}: {:?}",
                    result.err()
                );
                assert_eq!(server.requests(), clean_count);
            }
        }
    }
}

#[tokio::test]
async fn warm_policy_write_rechecks_the_entire_cached_caller_receipt() {
    let creation = || response("201 Created", br#"{"id":"created-policy"}"#);
    let confirmation = || response("200 OK", br#"{"id":"created-policy"}"#);
    let server = Server::start(vec![
        response("200 OK", br#"{"userId":"test-caller","userType":"iam-user","extra":"toy-late-attachment-bearer"}"#),
        catalog(),
        creation(),
        confirmation(),
        creation(),
        confirmation(),
    ]);
    let client = provider_client(&server, vec![EARLY, EARLY, EARLY, EARLY, LATE, LATE]);
    let (ctx, _) = RequestContext::new();
    assert!(client.create_policy(&ctx, input()).await.is_ok());
    let failed = flow_check_scope("IAM warm caller receipt", &[], None, async {
        client.create_policy(&ctx, input()).await.unwrap_err()
    })
    .await;
    assert_eq!(failed.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn service_account_cleanup_uses_acknowledgement_in_fresh_scope() {
    for rotated in [false, true] {
        let acknowledgement =
            json!({"id":"created-account", "clientSecret":"toy-issued-key", "description":LATE});
        let server = Server::start(vec![
            response("201 Created", acknowledgement.to_string().as_bytes()),
            response("200 OK", br#"{"id":"created-account"}"#),
            response(
                "200 OK",
                br#"{"userId":"test-caller","userType":"iam-user"}"#,
            ),
            catalog(),
            response("200 OK", br#"{"data":[],"totalItems":0}"#),
            response("404 Not Found", b"{}"),
        ]);
        let final_bearer = if rotated { LATE } else { EARLY };
        let client = provider_client(
            &server,
            vec![EARLY, EARLY, EARLY, EARLY, EARLY, final_bearer],
        );
        let (ctx, _) = RequestContext::new();
        let created =
            flow_check_scope("IAM cleanup acknowledgement production", &[], None, async {
                client
                    .create_service_account(&ctx, CreateServiceAccountInput::new("worker"))
                    .await
                    .unwrap()
            })
            .await;
        let cleanup = created.cleanup_input().unwrap();
        let (cleanup_ctx, _) = RequestContext::new();
        let failed = flow_check_scope(
            "IAM cleanup with an earlier acknowledgement",
            &[],
            None,
            async {
                client
                    .delete_service_account(&cleanup_ctx, cleanup)
                    .await
                    .unwrap_err()
            },
        )
        .await;
        if rotated {
            assert_eq!(failed.write_dispatch(), WriteDispatch::NotSent);
            assert_eq!(server.requests(), 5);
        } else {
            assert_eq!(failed.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(crate::confirms_absence(
                failed.error(),
                "iam.DeleteServiceAccount",
                "DELETE",
                "accounts-api/v1/service-accounts/{}"
            ));
            assert_eq!(server.requests(), 6);
            assert!(server.heads().last().unwrap().starts_with(b"DELETE "));
        }
    }
}

#[tokio::test]
async fn declared_delete_refuses_acknowledgement_revoked_after_ownership_check() {
    use super::client;
    use crate::Secret;
    use crate::iam::{Api, groups::CreatedId, writes::write_operation};
    use crate::wire::product::{
        evidence::Evidence, exit::isolated_scope, guard::decide_with_sources, options::Sources,
        redirect::Retry,
    };
    use http::{Method, StatusCode};

    let mut observed = Vec::new();
    for already_screened in [false, true] {
        for revoked in [true, false] {
            let acknowledgement = json!({"id":"created-account", "description":LATE});
            let create_peer = Server::start(vec![response(
                "201 Created",
                acknowledgement.to_string().as_bytes(),
            )]);
            let delete_peer = Server::start(vec![response("204 No Content", b"")]);
            let creator = client(&create_peer, EARLY);
            let cleaner = client(&delete_peer, EARLY);
            let (ctx, _) = RequestContext::new();
            flow_check_scope(
                "IAM cleanup acknowledgement revocation",
                &[],
                None,
                RequestContext::with_response_screening(async {
                    let mut evidence = Evidence::for_write();
                    let create = write_operation(
                        "iam.CreateServiceAccount",
                        Method::POST,
                        "accounts-api/v1/service-accounts",
                        Retry::Once,
                        &[StatusCode::CREATED],
                    );
                    let created: CreatedId = creator
                        .write_with_sources::<_, ()>(
                            &ctx,
                            Api::Accounts,
                            &create,
                            &[],
                            (
                                None,
                                Sources::Declared(
                                    &crate::wire::product::guard::SourceSet::default(),
                                ),
                            ),
                            &mut evidence,
                        )
                        .await
                        .unwrap();
                    let acknowledgement = created.acknowledged.unwrap();
                    let sibling = acknowledgement.clone();
                    let id = acknowledgement.recheck(&evidence).unwrap();
                    let sources = acknowledgement.sources();
                    if already_screened {
                        decide_with_sources(&evidence, &sources, |_| ()).unwrap();
                    }
                    if revoked {
                        isolated_scope(async {
                            let mut sibling_evidence = Evidence::new();
                            sibling_evidence.add_secret(&Secret::new(LATE));
                            assert!(sibling.recheck(&sibling_evidence).is_err());
                        })
                        .await;
                    }
                    let delete = write_operation(
                        "iam.DeleteServiceAccount",
                        Method::DELETE,
                        "accounts-api/v1/service-accounts/{}",
                        Retry::Repeatable,
                        &[StatusCode::NO_CONTENT],
                    );
                    let result = cleaner
                        .write_with_sources::<serde_json::Value, ()>(
                            &ctx,
                            Api::Accounts,
                            &delete,
                            &[id],
                            (None, Sources::Declared(&sources)),
                            &mut evidence,
                        )
                        .await;
                    observed.push((
                        already_screened,
                        revoked,
                        delete_peer.requests(),
                        result.err().map(|failure| failure.write_dispatch()),
                    ));
                    assert_eq!(create_peer.requests(), 1);
                }),
            )
            .await;
        }
    }
    assert_eq!(
        observed,
        [
            (false, true, 0, Some(WriteDispatch::NotSent)),
            (false, false, 1, None),
            (true, true, 0, Some(WriteDispatch::NotSent)),
            (true, false, 1, None),
        ]
    );
}

#[tokio::test]
async fn policy_create_rechecks_normalized_actions_at_dispatch() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"userId":"test-caller","userType":"iam-user"}"#,
        ),
        catalog(),
        response("201 Created", br#"{"id":"created-policy"}"#),
        response("200 OK", br#"{"id":"created-policy"}"#),
    ]);
    let client = provider_client(&server, vec![EARLY, EARLY, "iam:createpolicy", EARLY]);
    let (ctx, _) = RequestContext::new();
    let result = client.create_policy(&ctx, input()).await;
    assert_eq!(server.requests(), 2);
    assert_eq!(result.unwrap_err().write_dispatch(), WriteDispatch::NotSent);
}

#[tokio::test]
async fn warm_policy_write_reports_cached_guard_refusals_at_dispatch() {
    for (bearer, op) in [
        ("test-caller", "iam.GetCallerIdentity"),
        ("toy-catalogue-note", "iam.ListActions"),
    ] {
        let creation = || response("201 Created", br#"{"id":"created-policy"}"#);
        let confirmation = || response("200 OK", br#"{"id":"created-policy"}"#);
        let server = Server::start(vec![
            response(
                "200 OK",
                br#"{"userId":"test-caller","userType":"iam-user"}"#,
            ),
            response(
                "200 OK",
                br#"[{"action":"CreatePolicy","label":"Write","note":"toy-catalogue-note"}]"#,
            ),
            creation(),
            confirmation(),
            creation(),
            confirmation(),
        ]);
        let client = provider_client(&server, vec![EARLY, EARLY, EARLY, EARLY, bearer, EARLY]);
        let (ctx, _) = RequestContext::new();
        assert!(client.create_policy(&ctx, input()).await.is_ok());
        let failure = client.create_policy(&ctx, input()).await.unwrap_err();
        assert_eq!(server.requests(), 4);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        let advice = failure
            .error()
            .detail::<crate::RecoveryAdvice>()
            .map(|advice| advice.message());
        assert_eq!(
            advice,
            Some(format!("iam: {op}: unsafe cached guard response").as_str())
        );
    }
}

#[tokio::test]
async fn accepted_account_update_confirms_without_write_only_sources() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"userId":"test-caller","userType":"iam-user","username":"toy-caller-name"}"#,
        ),
        catalog(),
        response("200 OK", br#"{"data":[],"totalItems":0}"#),
        response("200 OK", b""),
        response(
            "200 OK",
            br#"{"id":"updated-account","description":"updated"}"#,
        ),
    ]);
    let client = provider_client(&server, vec![EARLY, EARLY, EARLY, EARLY, "toy-caller-name"]);
    let (ctx, _) = RequestContext::new();
    let mut input = crate::iam::UpdateServiceAccountInput::new("updated-account");
    input.description = Some("updated".into());
    let result = client.update_service_account(&ctx, input).await;
    assert_eq!(server.requests(), 5);
    assert_eq!(result.unwrap().service_account.description, "updated");
}

#[tokio::test]
async fn declared_delete_rechecks_revocation_at_handoff() {
    use super::client;
    use crate::iam::{Api, groups::CreatedId, wire::Body, writes::write_operation};
    use crate::wire::product::{
        evidence::{Evidence, SentCredentials},
        operation,
        options::{AttemptCheck, Options, Sources},
        redirect::Retry,
    };
    use http::{Method, StatusCode};

    for revoked in [false, true] {
        let ack = json!({"id":"created-account", "description":LATE});
        let create_peer = Server::start(vec![response("201 Created", ack.to_string().as_bytes())]);
        let delete_peer = Server::start(vec![response("204 No Content", b"")]);
        let creator = client(&create_peer, EARLY);
        let cleaner = client(&delete_peer, EARLY);
        let (ctx, _) = RequestContext::new();
        RequestContext::with_response_screening(async {
            let mut evidence = Evidence::for_write();
            let create = write_operation(
                "iam.CreateServiceAccount",
                Method::POST,
                "accounts-api/v1/service-accounts",
                Retry::Once,
                &[StatusCode::CREATED],
            );
            let created: CreatedId = creator
                .write_with_sources::<_, ()>(
                    &ctx,
                    Api::Accounts,
                    &create,
                    &[],
                    (
                        None,
                        Sources::Declared(&crate::wire::product::guard::SourceSet::default()),
                    ),
                    &mut evidence,
                )
                .await
                .unwrap();
            let acknowledgement = created.acknowledged.unwrap();
            let sibling = acknowledgement.clone();
            let id = acknowledgement.recheck(&evidence).unwrap();
            let sources = acknowledgement.sources();
            let check = |_: &SentCredentials| {
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            let mut sibling_evidence = Evidence::new();
                            sibling_evidence.add_secret(&crate::Secret::new(if revoked {
                                LATE
                            } else {
                                EARLY
                            }));
                            assert_eq!(sibling.recheck(&sibling_evidence).is_err(), revoked);
                        })
                        .join()
                        .unwrap();
                });
                None
            };
            let delete = write_operation(
                "iam.DeleteServiceAccount",
                Method::DELETE,
                "accounts-api/v1/service-accounts/{}",
                Retry::Repeatable,
                &[StatusCode::NO_CONTENT],
            );
            let mut jitter = || cleaner.session.retry_jitter();
            let result = operation::execute_with_evidence::<Body<serde_json::Value>>(
                cleaner.session.runtime(&ctx, &mut jitter).unwrap(),
                cleaner.session.endpoints().dashboard.as_ref().unwrap(),
                &delete,
                &Options {
                    sources: Sources::Declared(&sources),
                    attempt_check: Some(AttemptCheck(&check)),
                    ..Options::DEFAULT
                },
                &[id],
                &[],
                cleaner.session.bearer_source(),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await;
            assert_eq!(delete_peer.requests(), usize::from(!revoked));
            if revoked {
                assert_eq!(
                    result.err().unwrap().write_dispatch(),
                    WriteDispatch::NotSent
                );
            } else {
                assert!(result.is_ok());
            }
        })
        .await;
    }
}

#[tokio::test]
async fn policy_identity_mismatch_reports_write_not_sent() {
    use super::client;
    use crate::iam::DeletePolicyInput;

    let policy = br#"{"id":"other-policy","name":"reader","description":"old","manager":"user","statements":[{"effect":"deny","actions":["iam:CreatePolicy"],"resources":["*"]}]}"#;
    let mut dispatches = Vec::new();
    for update in [false, true] {
        let server = Server::start(vec![
            response(
                "200 OK",
                br#"{"userId":"test-caller","userType":"iam-user"}"#,
            ),
            response("200 OK", policy),
            response("204 No Content", b""),
        ]);
        let client = client(&server, EARLY);
        let (ctx, _) = RequestContext::new();
        let dispatch = if update {
            client
                .update_policy(&ctx, UpdatePolicyInput::new("target-policy"))
                .await
                .unwrap_err()
                .write_dispatch()
        } else {
            client
                .delete_policy(&ctx, DeletePolicyInput::new("target-policy"))
                .await
                .unwrap_err()
                .write_dispatch()
        };
        let requests = server.heads();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|request| request.starts_with(b"GET ")));
        dispatches.push(dispatch);
    }
    assert_eq!(dispatches, [WriteDispatch::NotSent; 2]);
}

#[tokio::test]
async fn warm_policy_update_reports_cached_caller_refusal_at_read_admission() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"userId":"test-caller","userType":"iam-user"}"#,
        ),
        catalog(),
        response("201 Created", br#"{"id":"created-policy"}"#),
        response("200 OK", br#"{"id":"created-policy"}"#),
        response("200 OK", br#"{"id":"target-policy"}"#),
    ]);
    let client = provider_client(&server, vec![EARLY, EARLY, EARLY, EARLY, "test-caller"]);
    let (ctx, _) = RequestContext::new();
    assert!(client.create_policy(&ctx, input()).await.is_ok());
    let failure = client
        .update_policy(&ctx, UpdatePolicyInput::new("target-policy"))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(
        failure
            .error()
            .detail::<crate::RecoveryAdvice>()
            .map(|advice| advice.message()),
        Some("iam: iam.GetCallerIdentity: unsafe cached guard response")
    );
}
