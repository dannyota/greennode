use super::*;

fn server(responses: Vec<Response>) -> Server {
    Server::start_with_probes(responses, "/accounts-api/v1/auth/userinfo", CALLER, None)
}

fn changing(server: &Server, value: &'static str, at: usize) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(SwitchBearer(AtomicUsize::new(0), value, at)));
    let options = with_write_loopback(Product::Monitor, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Client::new(&Config::new(options).unwrap())
}

#[tokio::test]
async fn synthetic_delete_refuses_changed_bearer_before_second_detail() {
    let server = server(vec![
        reply("200 OK", SYNTHETIC),
        reply("200 OK", DETAIL),
        reply("200 OK", SYNTHETIC),
        reply("200 OK", DETAIL),
    ]);
    let failure = delete(&changing(&server, "fixture-other-bearer", 4), "synthetic")
        .await
        .unwrap_err();
    assert_eq!(
        failure.0.api_error().map(crate::ApiError::code),
        Some("InvalidResponse")
    );
    assert_eq!(failure.1, WriteDispatch::NotSent);
    assert_trace(&server, "synthetic", &['C', 'Q', 'D', 'Q']);
}

#[tokio::test]
async fn synthetic_delete_rechecks_initial_detail_before_refreshed_detail() {
    const LATE: &str = "fixture-late-initial-detail-bearer";
    let initial = DETAIL.replacen('{', &format!(r#"{{"ignored":"{LATE}","#), 1);
    let server = server(vec![
        reply("200 OK", SYNTHETIC),
        reply("200 OK", &initial),
        reply("200 OK", SYNTHETIC),
        reply("200 OK", DETAIL),
        reply("204 No Content", ""),
        reply(
            "404 Not Found",
            r#"{"message":"Not found synthetic quota"}"#,
        ),
    ]);
    let result = delete(&changing(&server, LATE, 4), "synthetic").await;
    assert_trace(&server, "synthetic", &['C', 'Q', 'D', 'Q']);
    assert_eq!(result.unwrap_err().1, WriteDispatch::NotSent);
}

#[tokio::test]
async fn bodyless_delete_checks_identity_against_the_final_bearer() {
    let server = server(vec![
        reply("200 OK", EMAIL),
        reply("200 OK", EMAIL),
        reply("204 No Content", ""),
    ]);
    let failure = delete(&changing(&server, "quota-email", 3), "email")
        .await
        .unwrap_err();
    assert_eq!(failure.1, WriteDispatch::NotSent);
    assert_trace(&server, "email", &['C', 'Q', 'Q']);
}

struct PausingBearer {
    calls: AtomicUsize,
    ready: tokio::sync::Notify,
}
impl CredentialsProvider for PausingBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 3 {
                self.ready.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(Token::new(Secret::new("fixture-bearer"), None))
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
async fn dropping_while_acquiring_final_bearer_leaves_no_pending_attempt() {
    let server = server(vec![
        reply("200 OK", EMAIL),
        reply("200 OK", EMAIL),
        reply("200 OK", EMAIL),
        reply("200 OK", EMAIL),
        reply("204 No Content", ""),
        reply("404 Not Found", r#"{"message":"Not found email quota"}"#),
    ]);
    let source = Arc::new(PausingBearer {
        calls: AtomicUsize::new(0),
        ready: tokio::sync::Notify::new(),
    });
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(source.clone());
    let options = with_write_loopback(Product::Monitor, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let client = Client::new(&Config::new(options).unwrap());
    let ctx = RequestContext::new().0;
    {
        let mut attempt = std::pin::pin!(
            client.delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        );
        tokio::select! {
            result = tokio::time::timeout(std::time::Duration::from_secs(5), source.ready.notified()) => result.expect("credential acquisition did not start"),
            _ = &mut attempt => panic!("quota write completed before reaching final credential acquisition"),
        }
    }
    assert_trace(&server, "email", &['C', 'Q', 'Q']);
    let result = client
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap();
    assert_eq!(result.stage, "settled");
    assert_trace(
        &server,
        "email",
        &['C', 'Q', 'Q', 'C', 'Q', 'Q', 'C', 'X', 'Q'],
    );
}

#[tokio::test]
async fn pending_delete_keeps_a_sticky_bearer_lock_across_calls() {
    let server = server(vec![
        reply("200 OK", EMAIL),
        reply("200 OK", EMAIL),
        reply("404 Not Found", r#"{"message":"Not found email quota"}"#),
        reply("404 Not Found", r#"{"message":"Not found email quota"}"#),
    ]);
    let client = changing(&server, "fixture-other-bearer", 5);
    for _ in 0..3 {
        let failure = delete(&client, "email").await.unwrap_err();
        assert_eq!(failure.1, WriteDispatch::MayHaveBeenSent);
        assert!(failure.0.has_class(ErrorClass::NotSettled));
        assert_trace(&server, "email", &['C', 'Q', 'Q', 'C', 'X']);
    }
}

#[tokio::test]
async fn pending_delete_ignores_project_resolved_by_another_operation() {
    let server = Server::start_with_probes(
        vec![
            reply("200 OK", EMAIL),
            reply("200 OK", EMAIL),
            reply("404 Not Found", r#"{"message":"Not found email quota"}"#),
            reply("404 Not Found", r#"{"message":"Not found email quota"}"#),
        ],
        "/accounts-api/v1/auth/userinfo",
        CALLER,
        Some((
            "/v1/projects",
            r#"{"projects":[{"projectId":"project-1","region":"hcm-3"}]}"#,
        )),
    );
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("fixture-bearer"));
    let options = with_write_loopback(Product::Monitor, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let options = with_write_loopback(Product::Vserver, options, &server);
    let client = Client::new(&Config::new(options).unwrap());
    let ctx = RequestContext::new().0;
    let failure = client
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(
        client.session.require_project_id(&ctx).await.unwrap(),
        "project-1"
    );
    let result = client
        .delete_notification_quota(&ctx, DeleteNotificationQuotaInput::new("Email"))
        .await
        .unwrap();
    assert_eq!(result.stage, "settled");
    let expected = [
        "GET /accounts-api/v1/auth/userinfo ",
        "GET /billing-api/v1/email/quota ",
        "GET /billing-api/v1/email/quota ",
        "GET /accounts-api/v1/auth/userinfo ",
        "DELETE /billing-api/v1/email/quota ",
        "GET /v1/projects ",
        "GET /billing-api/v1/email/quota ",
    ];
    let heads = server.heads();
    assert_eq!(server.requests(), expected.len());
    assert_eq!(heads.len(), expected.len());
    for (head, path) in heads.iter().zip(expected) {
        assert!(head.starts_with(path.as_bytes()));
    }
}
