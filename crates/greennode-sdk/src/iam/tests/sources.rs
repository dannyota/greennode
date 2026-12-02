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
                        .write::<_, ()>(&ctx, Api::Accounts, &create, &[], None, &mut evidence)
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
