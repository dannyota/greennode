mod moved;

use super::*;
use crate::monitor::{DeleteNotificationQuotaInput, DeleteSyntheticQuotaInput};

const CALLER: &str = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
const EMAIL: &str =
    include_str!("../../../../../../tests/fixtures/monitor/notification_quota_email.json");
const SYNTHETIC: &str =
    include_str!("../../../../../../tests/fixtures/monitor/synthetic_quote_renewal.json");
const DETAIL: &str =
    include_str!("../../../../../../tests/fixtures/monitor/quota_quota_detail.json");

fn reply(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn quota(kind: &str) -> String {
    match kind {
        "email" => EMAIL.into(),
        "sms" => EMAIL
            .replace("quota-email", "quota-sms")
            .replace("Email quota", "SMS quota")
            .replace("EMAIL", "SMS")
            .replace("emailfree", "smsfree"),
        _ => SYNTHETIC.into(),
    }
}

fn client(server: &Server, change_at: Option<usize>, invalid_override: bool) -> Client {
    let options = ConfigOptions::default().with_region("hcm-3".into());
    let options = if let Some(at) = change_at {
        options.with_credentials_provider(Arc::new(SwitchBearer(
            AtomicUsize::new(0),
            "fixture-other-bearer",
            at,
        )))
    } else {
        options.with_static_token(Secret::new("fixture-bearer"))
    };
    let options = if invalid_override {
        options.with_endpoint_overrides(crate::EndpointOverrides {
            portal: Some("https://example.invalid/".into()),
            ..Default::default()
        })
    } else {
        options
    };
    let options = with_write_loopback(Product::Monitor, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

async fn delete(client: &Client, kind: &str) -> Result<(), Box<(Error, WriteDispatch)>> {
    let ctx = RequestContext::new().0;
    if kind == "synthetic" {
        client
            .delete_synthetic_quota(&ctx, DeleteSyntheticQuotaInput::new("quota-1"))
            .await
            .map(drop)
            .map_err(|failure| {
                let (error, _, dispatch) = failure.into_parts();
                Box::new((error, dispatch))
            })
    } else {
        client
            .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new(kind))
            .await
            .map(drop)
            .map_err(|failure| {
                let (error, _, dispatch) = failure.into_parts();
                Box::new((error, dispatch))
            })
    }
}

fn ready_replies(kind: &str) -> Vec<Response> {
    let quota = quota(kind);
    let mut replies = vec![reply("200 OK", CALLER), reply("200 OK", &quota)];
    if kind == "synthetic" {
        replies.push(reply("200 OK", DETAIL));
    }
    replies.push(reply("200 OK", &quota));
    if kind == "synthetic" {
        replies.push(reply("200 OK", DETAIL));
    }
    replies
}

fn assert_trace(server: &Server, kind: &str, route: &[char]) {
    let quota_path = format!("/billing-api/v1/{kind}/quota");
    let mut expected = Vec::new();
    for part in route {
        expected.push(match part {
            'C' => "GET /accounts-api/v1/auth/userinfo ".to_owned(),
            'Q' => format!("GET {quota_path} "),
            'D' => "GET /billing-api/v2/synthetic/quota-1/quota-detail ".to_owned(),
            'X' => format!("DELETE {quota_path} "),
            _ => panic!("invalid fixture route"),
        });
    }
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, expected) in heads.iter().zip(expected) {
        assert!(head.starts_with(expected.as_bytes()));
    }
}

macro_rules! tests {
    ($module:ident, $kind:literal, $before_delete:ident) => {
        mod $module {
            use super::*;
            #[tokio::test]
            async fn invalid_caller_stops_before_quota() {
                let server = Server::start(vec![reply(
                    "200 OK",
                    r#"{"userId":" ","accountId":0,"userType":"iam-user"}"#,
                )]);
                let failure = delete(&client(&server, None, false), $kind)
                    .await
                    .unwrap_err();
                assert_eq!(failure.1, WriteDispatch::NotSent);
                assert_eq!(
                    failure.0.api_error().map(crate::ApiError::code),
                    Some("InvalidResponse")
                );
                assert_trace(&server, $kind, &['C']);
            }
            #[tokio::test]
            async fn $before_delete() {
                let server = Server::start(ready_replies($kind));
                let at = if $kind == "synthetic" { 5 } else { 3 };
                let failure = delete(&client(&server, Some(at), false), $kind)
                    .await
                    .unwrap_err();
                assert_eq!(failure.1, WriteDispatch::NotSent);
                assert_eq!(
                    failure.0.api_error().map(crate::ApiError::code),
                    Some("InvalidResponse")
                );
                assert_trace(
                    &server,
                    $kind,
                    if $kind == "synthetic" {
                        &['C', 'Q', 'D', 'Q', 'D']
                    } else {
                        &['C', 'Q', 'Q']
                    },
                );
            }
            #[tokio::test]
            async fn changed_bearer_before_confirmation_is_unsettled() {
                let mut replies = ready_replies($kind);
                replies.extend([reply("200 OK", CALLER), reply("204 No Content", "")]);
                let server = Server::start(replies);
                let at = if $kind == "synthetic" { 7 } else { 5 };
                let failure = delete(&client(&server, Some(at), false), $kind)
                    .await
                    .unwrap_err();
                assert_eq!(failure.1, WriteDispatch::MayHaveBeenSent);
                assert!(failure.0.has_class(ErrorClass::NotSettled));
                assert_trace(
                    &server,
                    $kind,
                    if $kind == "synthetic" {
                        &['C', 'Q', 'D', 'Q', 'D', 'C', 'X']
                    } else {
                        &['C', 'Q', 'Q', 'C', 'X']
                    },
                );
            }
            #[tokio::test]
            async fn endpoint_override_stops_before_requests() {
                let server = Server::start(vec![]);
                let failure = delete(&client(&server, None, true), $kind)
                    .await
                    .unwrap_err();
                assert_eq!(failure.1, WriteDispatch::NotSent);
                assert!(failure.0.has_class(ErrorClass::InvalidConfig));
                assert_eq!(server.requests(), 0);
                assert!(server.heads().is_empty());
            }
            #[tokio::test]
            async fn delete_confirms_with_go_request_order() {
                let mut replies = ready_replies($kind);
                let absent = format!("{{\"message\":\"Not found {} quota\"}}", $kind);
                replies.extend([
                    reply("200 OK", CALLER),
                    reply("204 No Content", ""),
                    reply("404 Not Found", &absent),
                ]);
                let server = Server::start(replies);
                assert!(delete(&client(&server, None, false), $kind).await.is_ok());
                assert_trace(
                    &server,
                    $kind,
                    if $kind == "synthetic" {
                        &['C', 'Q', 'D', 'Q', 'D', 'C', 'X', 'Q']
                    } else {
                        &['C', 'Q', 'Q', 'C', 'X', 'Q']
                    },
                );
            }
        }
    };
}

tests!(
    email,
    "email",
    notification_delete_refuses_changed_bearer_before_mutation
);
tests!(sms, "sms", changed_bearer_before_delete_is_not_sent);
tests!(
    synthetic,
    "synthetic",
    changed_bearer_before_delete_is_not_sent
);
