use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::oneshot;

struct Provider {
    rotated: AtomicBool,
    later: &'static str,
}

impl crate::CredentialsProvider for Provider {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<crate::Token, crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            let token = if self.rotated.load(Ordering::SeqCst) {
                self.later
            } else {
                "initial-bearer"
            };
            Ok(crate::Token::new(Secret::new(token), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn gate(status: &str, body: &str) -> (Response, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (ready_tx, ready_rx) = oneshot::channel();
    let (proceed_tx, proceed_rx) = oneshot::channel();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes();
    (
        Response::Gated {
            ready: ready_tx,
            proceed: proceed_rx,
            response,
        },
        ready_rx,
        proceed_tx,
    )
}

fn base(wait: Response) -> Vec<Response> {
    let caller = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
    let projects = r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#;
    vec![
        response(caller),
        response(projects),
        response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
        response(r#"[{"uuid":"vol-a"},{"uuid":"vol-b"}]"#),
        response(caller),
        response(projects),
        http("202 Accepted", ""),
        wait,
    ]
}

fn missing_server() -> &'static str {
    r#"{"message":"The server server-1 was not found in the requested project inventory"}"#
}
fn missing_volume() -> &'static str {
    r#"{"message":"The volume vol-a was not found in the requested project inventory"}"#
}
fn caller(user: &str) -> Response {
    response(&format!(
        r#"{{"userId":"{user}","accountId":1,"userType":"iam-user"}}"#
    ))
}
fn projects() -> Response {
    response(r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#)
}
fn input() -> DeleteServerInput {
    DeleteServerInput {
        server_id: "server-1".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn rotated_bearer_rechecks_caller_before_volume() {
    for changed in [false, true] {
        let (wait, ready, proceed) = gate("404 Not Found", missing_server());
        let mut replies = base(wait);
        replies.extend([
            caller(if changed { "user-2" } else { "user-1" }),
            projects(),
            http("404 Not Found", missing_volume()),
            response("{}"),
        ]);
        let server = TestServer::start(replies);
        let provider = Arc::new(Provider {
            rotated: AtomicBool::new(false),
            later: "later-bearer",
        });
        let client = delete_absence::client_with_options(
            &server,
            ConfigOptions::default().with_credentials_provider(provider.clone()),
        );
        let mut task = tokio::spawn(async move {
            client
                .delete_server(&RequestContext::new().0, input())
                .await
        });
        tokio::select! {
            result = ready => result.unwrap(),
            _ = &mut task => panic!("operation ended before the gated response"),
        }
        provider.rotated.store(true, Ordering::SeqCst);
        proceed.send(()).unwrap();
        let result = task.await.unwrap();
        let heads = server.heads();
        if changed {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert!(failure.partial().is_none());
            assert_eq!(heads.len(), 9);
        } else {
            let output = result.unwrap();
            assert_eq!(output.kept_volume_ids, ["vol-b"]);
            assert_eq!(heads.len(), 12);
        }
        assert!(heads[8].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    }
}

#[tokio::test]
async fn kept_volume_failures_need_clean_response_proofs() {
    for (status, body, expected) in [
        ("403 Forbidden", r#"{"message":"forbidden"}"#, vec!["vol-a"]),
        (
            "500 Internal Server Error",
            r#"{"code":"InvalidResponse"}"#,
            vec!["vol-a"],
        ),
        ("404 Not Found", "{}", vec!["vol-a"]),
        ("404 Not Found", missing_volume(), vec![]),
    ] {
        let mut replies = base(http("404 Not Found", missing_server()));
        replies.extend([
            caller("user-1"),
            projects(),
            http(status, body),
            http("404 Not Found", r#"{"message":"The volume vol-b was not found in the requested project inventory"}"#),
        ]);
        let server = TestServer::start(replies);
        let output = delete_absence::client(&server)
            .delete_server(&RequestContext::new().0, input())
            .await
            .unwrap_or_else(|_| panic!("kept volume case {status} was refused"));
        assert_eq!(output.kept_volume_ids, expected);
        let heads = server.heads();
        assert_eq!(heads.len(), 12);
        assert!(heads[10].starts_with(b"GET /v2/project-1/volumes/vol-a "));
        assert!(heads[11].starts_with(b"GET /v2/project-1/volumes/vol-b "));
    }
}

#[tokio::test]
async fn kept_failure_receipts_recheck_new_credentials_before_later_volume() {
    for origin in ["caller", "project", "resource"] {
        let (failure, ready, proceed) = gate("403 Forbidden", r#"{"note":"late-bearer"}"#);
        let mut replies = base(http("404 Not Found", missing_server()));
        match origin {
            "caller" => replies.extend([failure, caller("user-1"), projects(), response("{}")]),
            "project" => replies.extend([
                caller("user-1"),
                failure,
                caller("user-1"),
                projects(),
                response("{}"),
            ]),
            _ => replies.extend([
                caller("user-1"),
                projects(),
                failure,
                caller("user-1"),
                projects(),
                response("{}"),
            ]),
        }
        let server = TestServer::start(replies);
        let provider = Arc::new(Provider {
            rotated: AtomicBool::new(false),
            later: "late-bearer",
        });
        let client = delete_absence::client_with_options(
            &server,
            ConfigOptions::default().with_credentials_provider(provider.clone()),
        );
        let mut task = tokio::spawn(async move {
            client
                .delete_server(&RequestContext::new().0, input())
                .await
        });
        tokio::select! {
            result = ready => result.unwrap(),
            _ = &mut task => panic!("operation ended before the gated response"),
        }
        provider.rotated.store(true, Ordering::SeqCst);
        proceed.send(()).unwrap();
        let failure = task.await.unwrap().unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(
            failure
                .partial()
                .is_none_or(|partial| partial.kept_volume_ids.is_empty())
        );
        assert!(
            !server
                .heads()
                .iter()
                .any(|head| { head.starts_with(b"GET /v2/project-1/volumes/vol-b ") })
        );
    }
}

#[tokio::test]
async fn project_probe_failure_keeps_the_caller_receipt() {
    let (success, ready, proceed) = gate(
        "200 OK",
        r#"{"userId":"user-1","accountId":1,"userType":"iam-user","note":"late-bearer"}"#,
    );
    let mut replies = base(http("404 Not Found", missing_server()));
    replies.extend([
        success,
        http("403 Forbidden", "{}"),
        caller("user-1"),
        projects(),
        response("{}"),
    ]);
    let server = TestServer::start(replies);
    let provider = Arc::new(Provider {
        rotated: AtomicBool::new(false),
        later: "late-bearer",
    });
    let client = delete_absence::client_with_options(
        &server,
        ConfigOptions::default().with_credentials_provider(provider.clone()),
    );
    let mut task = tokio::spawn(async move {
        client
            .delete_server(&RequestContext::new().0, input())
            .await
    });
    tokio::select! {
        result = ready => result.unwrap(),
        _ = &mut task => panic!("operation ended before the gated response"),
    }
    provider.rotated.store(true, Ordering::SeqCst);
    proceed.send(()).unwrap();
    let failure = task.await.unwrap().unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(
        failure
            .partial()
            .is_none_or(|partial| partial.kept_volume_ids.is_empty())
    );
    assert!(
        !server
            .heads()
            .iter()
            .any(|head| { head.starts_with(b"GET /v2/project-1/volumes/vol-b ") })
    );
}

#[tokio::test]
async fn no_response_can_continue_but_interrupted_body_cannot() {
    for truncated in [false, true] {
        let mut replies = base(http("404 Not Found", missing_server()));
        replies.extend([caller("user-1"), projects()]);
        if truncated {
            replies.push(Response::RawClose(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
            ));
        } else {
            replies.extend([
                Response::Close,
                Response::Close,
                Response::Close,
                Response::Close,
            ]);
        }
        replies.push(http(
            "404 Not Found",
            r#"{"message":"The volume vol-b was not found in the requested project inventory"}"#,
        ));
        let server = TestServer::start(replies);
        let options = ConfigOptions::default()
            .with_static_token(Secret::new(CANARY))
            .with_clock(crate::testing::retry_clock());
        let result = delete_absence::client_with_options(&server, options)
            .delete_server(&RequestContext::new().0, input())
            .await;
        let heads = server.heads();
        if truncated {
            let failure = result.unwrap_err();
            assert_eq!(failure.error().class(), ErrorClass::NotSettled);
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(
                !heads
                    .iter()
                    .any(|head| head.starts_with(b"GET /v2/project-1/volumes/vol-b "))
            );
        } else {
            assert_eq!(result.unwrap().kept_volume_ids, ["vol-a"]);
            assert!(
                heads
                    .last()
                    .unwrap()
                    .starts_with(b"GET /v2/project-1/volumes/vol-b ")
            );
        }
    }
}

#[tokio::test]
async fn failed_volume_probe_keeps_id_and_checks_later_volume() {
    let mut replies = base(http("404 Not Found", missing_server()));
    replies.extend([
        http("403 Forbidden", "{}"),
        caller("user-1"),
        projects(),
        http(
            "404 Not Found",
            r#"{"message":"The volume vol-b was not found in the requested project inventory"}"#,
        ),
    ]);
    let server = TestServer::start(replies);
    let output = delete_absence::client(&server)
        .delete_server(&RequestContext::new().0, input())
        .await
        .unwrap();
    assert_eq!(output.kept_volume_ids, ["vol-a"]);
    let heads = server.heads();
    assert_eq!(heads.len(), 12);
    assert!(heads[8].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[9].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[10].starts_with(b"GET /v1/projects "));
    assert!(heads[11].starts_with(b"GET /v2/project-1/volumes/vol-b "));
}

#[tokio::test]
async fn project_probe_403_keeps_the_id_only_when_the_response_is_clean() {
    let reflected = format!(r#"{{"message":"{}"}}"#, CANARY);
    let mut replies = base(http("404 Not Found", missing_server()));
    replies.extend([
        caller("user-1"),
        http("403 Forbidden", &reflected),
        caller("user-1"),
        projects(),
        http("404 Not Found", missing_volume()),
    ]);
    let server = TestServer::start(replies);
    let failure = delete_absence::client(&server)
        .delete_server(&RequestContext::new().0, input())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert!(failure.partial().is_none());
    let heads = server.heads();
    assert_eq!(heads.len(), 10);
    assert!(heads[9].starts_with(b"GET /v1/projects "));

    let mut replies = base(http("404 Not Found", missing_server()));
    replies.extend([
        caller("user-1"),
        http("403 Forbidden", "{}"),
        caller("user-1"),
        projects(),
        http(
            "404 Not Found",
            r#"{"message":"The volume vol-b was not found in the requested project inventory"}"#,
        ),
    ]);
    let server = TestServer::start(replies);
    let output = delete_absence::client(&server)
        .delete_server(&RequestContext::new().0, input())
        .await
        .unwrap();
    assert_eq!(output.kept_volume_ids, ["vol-a"]);
}

#[tokio::test]
async fn two_volumes_share_one_decision_identity() {
    let mut replies = base(http("404 Not Found", missing_server()));
    replies.extend([
        caller("user-1"),
        projects(),
        http("404 Not Found", missing_volume()),
        response("{}"),
    ]);
    let server = TestServer::start(replies);
    let output = delete_absence::client(&server)
        .delete_server(&RequestContext::new().0, input())
        .await
        .unwrap();
    assert_eq!(output.kept_volume_ids, ["vol-b"]);
    let heads = server.heads();
    assert_eq!(heads.len(), 12);
    assert!(heads[8].starts_with(b"GET /accounts-api/v1/auth/userinfo "));
    assert!(heads[9].starts_with(b"GET /v1/projects "));
    assert!(heads[10].starts_with(b"GET /v2/project-1/volumes/vol-a "));
    assert!(heads[11].starts_with(b"GET /v2/project-1/volumes/vol-b "));
}

#[tokio::test]
async fn no_wait_and_delete_volumes_skip_retained_volume_probes() {
    for (no_wait, delete_volumes) in [(true, false), (false, true)] {
        let mut replies = vec![
            response(r#"{"data":{"uuid":"server-1","bootVolumeId":"vol-boot"}}"#),
            response(r#"[{"uuid":"vol-a"}]"#),
            http("202 Accepted", ""),
        ];
        if !no_wait {
            replies.push(http("404 Not Found", missing_server()));
        }
        let server = delete_absence::locked_server(replies);
        let mut request = input();
        request.no_wait = no_wait;
        request.delete_volumes = delete_volumes;
        assert!(
            delete_absence::client(&server)
                .delete_server(&RequestContext::new().0, request)
                .await
                .is_ok()
        );
        let heads = server.heads();
        assert_eq!(heads.len(), if no_wait { 7 } else { 8 });
        assert_eq!(
            heads
                .iter()
                .filter(|head| head.starts_with(b"GET /accounts-api/v1/auth/userinfo "))
                .count(),
            2
        );
    }
}

#[tokio::test]
async fn later_credential_rechecks_decision_receipts() {
    for origin in ["caller", "project", "volume"] {
        let (first, ready, proceed) = gate(
            "200 OK",
            if origin == "volume" {
                r#"{"note":"late-bearer"}"#
            } else {
                "{}"
            },
        );
        let mut replies = base(http("404 Not Found", missing_server()));
        replies.push(if origin == "caller" {
            response(
                r#"{"userId":"user-1","accountId":1,"userType":"iam-user","note":"late-bearer"}"#,
            )
        } else {
            caller("user-1")
        });
        replies.push(if origin == "project" {
            response(
                r#"{"projects":[{"projectId":"project-1","region":"hcm-3","note":"late-bearer"}]}"#,
            )
        } else {
            projects()
        });
        replies.extend([first, caller("user-1"), projects(), response("{}")]);
        let server = TestServer::start(replies);
        let provider = Arc::new(Provider {
            rotated: AtomicBool::new(false),
            later: "late-bearer",
        });
        let client = delete_absence::client_with_options(
            &server,
            ConfigOptions::default().with_credentials_provider(provider.clone()),
        );
        let mut task = tokio::spawn(async move {
            client
                .delete_server(&RequestContext::new().0, input())
                .await
        });
        tokio::select! {
            result = ready => result.unwrap(),
            _ = &mut task => panic!("operation ended before the gated response"),
        }
        provider.rotated.store(true, Ordering::SeqCst);
        proceed.send(()).unwrap();
        let failure = task.await.unwrap().unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        assert!(failure.partial().is_none());
        assert!(
            !server
                .heads()
                .iter()
                .any(|head| head.starts_with(b"GET /v2/project-1/volumes/vol-b "))
        );
    }
}
