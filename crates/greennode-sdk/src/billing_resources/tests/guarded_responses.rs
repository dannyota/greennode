use super::*;

#[tokio::test]
async fn resource_rows_refuse_credentials_acquired_since_the_list() {
    let account_body = r#"{"code":200,"data":{"accountId":123456}}"#;
    for (field, value, late_bearer) in [
        ("artifactName", json!(SECOND), SECOND),
        ("artifactId", json!(SECOND), SECOND),
        ("cost", json!(5.050505e30), "PPPP"),
    ] {
        let resource = json!({"code":200,"data":{"data":[{(field):value}]}}).to_string();
        let server = Server::start(vec![
            reply("200 OK", resource),
            reply("200 OK", account_body),
        ]);
        let config = rotating_config(&server, [FIRST, late_bearer]);
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let retained = list(config.session(), &ctx, &mut evidence).await.unwrap();
        assert!(retained.rows(&evidence).is_ok());
        let _ = account(config.session(), &ctx, &mut evidence)
            .await
            .unwrap();
        assert!(evidence.text_reflects(late_bearer));
        let error = refusal(retained.rows(&evidence));
        invalid_at(&error, 200);
        assert_eq!(server.heads().len(), 2);
    }
}

#[tokio::test]
async fn raw_numeric_fields_screen_encoded_rendered_spellings() {
    for (field, number, bearer) in [
        ("status", "7.8e1", "x"),
        ("statusUI", "5.050505e30", "PPPP"),
    ] {
        let body =
            format!(r#"{{"code":200,"data":{{"data":[{{"{field}":{{"value":{number}}}}}]}}}}"#);
        let server = Server::start(vec![reply("200 OK", body)]);
        let config = config(
            &server,
            ConfigOptions::default().with_static_token(Secret::new(bearer)),
        );
        let (ctx, _) = RequestContext::new();
        let error = refusal(list(config.session(), &ctx, &mut Evidence::new()).await);
        invalid_at(&error, 200);
    }
}

#[test]
fn sign_in_errors_screen_typed_reasons_and_statuses() {
    let op = operation(LIST, "gateway/api/v1/resources", Method::GET);
    let mut evidence = Evidence::new();
    evidence.add_secret(&Secret::new("synthetic-auth-reason"));
    evidence.add_secret(&Secret::new("418"));
    let iam = Error::new(ErrorClass::Auth).with_login(crate::LoginError::new(
        "sign-in failed with synthetic-auth-reason",
        Some(418),
        true,
    ));
    let screened = withheld_error(&op, iam, &evidence);
    let detail = screened.login_error().unwrap();
    assert!(!detail.reason().contains("synthetic-auth-reason"));
    assert!(detail.status().is_none());
    assert!(detail.captcha_suspected());
}

struct RejectRefresh(AtomicUsize);

impl crate::wire::product::sender::BearerSource for RejectRefresh {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<crate::wire::product::sender::BearerToken, Error>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(crate::wire::product::sender::BearerToken {
                    token: Token::new(Secret::new(FIRST), None),
                    obtained_at: None,
                    signin_credentials: None,
                });
            }
            Err(Error::new(ErrorClass::Auth).with_service_login(
                crate::ServiceAccountLoginError::new(
                    "token exchange failed with synthetic-auth-reason",
                    Some(418),
                ),
            ))
        })
    }

    fn rejected<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn get_401_refresh_failure_preserves_the_screened_service_account_detail() {
    let server = Server::start(vec![reply("401 Unauthorized", "")]);
    let config = static_config(&server);
    let (ctx, _) = RequestContext::new();
    let op = operation(LIST, "gateway/api/v1/resources", Method::GET);
    let mut evidence = Evidence::new();
    evidence.add_secret(&Secret::new("synthetic-auth-reason"));
    evidence.add_secret(&Secret::new("418"));
    let session = config.session();
    let endpoint = session.endpoints().billing.as_ref().unwrap();
    let mut jitter = || 0;
    let runtime = session.runtime(&ctx, &mut jitter).unwrap();
    let source = RejectRefresh(AtomicUsize::new(0));
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let failure = refusal(
        operation::execute_raw(
            runtime,
            endpoint,
            &op,
            &options,
            &[],
            &[],
            RouteAuth::Bearer(&source),
            Bytes::new(),
            &mut evidence,
        )
        .await,
    );
    let (error, _, _) = failure.into_parts();
    let screened = withheld_error(&op, error, &evidence);
    assert!(screened.has_identity(ErrorClass::Auth));
    assert!(screened.api_error().is_none());
    assert!(screened.http_status().is_none());
    let detail = screened.service_account_login_error().unwrap();
    assert!(!detail.reason().contains("synthetic-auth-reason"));
    assert!(detail.status().is_none());
    assert_eq!(source.0.load(Ordering::SeqCst), 2);
    let heads = server.heads();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].starts_with(b"GET /gateway/api/v1/resources "));
}

#[tokio::test]
async fn truncated_error_statuses_keep_the_body_read_retry_hint() {
    for (head, status) in [
        ("429 Too Many Requests", 429),
        ("503 Service Unavailable", 503),
    ] {
        let bytes = format!("HTTP/1.1 {head}\r\nContent-Length: 128\r\n\r\n{{").into_bytes();
        let server = Server::start(vec![Response::RawClose(bytes)]);
        let config = static_config(&server);
        let (ctx, _) = RequestContext::new();
        let error = refusal(list(config.session(), &ctx, &mut Evidence::new()).await);
        let detail = error.api_error().unwrap();
        assert_eq!(detail.status(), Some(status));
        assert!(!detail.retryable());
        assert_eq!(server.heads().len(), 1);
    }
}

#[tokio::test]
async fn failed_renewal_dial_preserves_empty_code_and_retry_hint() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new(FIRST))
            .with_endpoint_overrides(EndpointOverrides {
                billing: Some(format!("https://localhost:{}", address.port())),
                ..Default::default()
            }),
    )
    .unwrap();
    let (ctx, _) = RequestContext::new();
    let mut evidence = Evidence::new();
    let account = AccountId::fixture(&evidence, "123456");
    let failure = refusal(
        put(
            config.session(),
            &ctx,
            "put-test",
            &account,
            setting(),
            &mut evidence,
        )
        .await,
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let detail = failure.error().api_error().unwrap();
    assert!(detail.status().is_none());
    assert!(detail.code().is_empty());
    assert!(detail.retryable());
}

#[tokio::test]
async fn resource_rows_recheck_ignored_fields_against_a_later_account_bearer() {
    for (ignored, reflected) in [("ordinary", false), (SECOND, true)] {
        let body = json!({"code":200,"data":{"data":[{"ignored":ignored}]}}).to_string();
        let server = Server::start(vec![
            reply("200 OK", body),
            reply("200 OK", r#"{"code":200,"data":{"accountId":123456}}"#),
        ]);
        let config = rotating_config(&server, [FIRST, SECOND]);
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::for_write();
        let resources = list(config.session(), &ctx, &mut evidence).await.unwrap();
        assert!(resources.rows(&evidence).is_ok());
        account(config.session(), &ctx, &mut evidence)
            .await
            .unwrap();
        assert!(evidence.text_reflects(SECOND));
        if reflected {
            let error = refusal(resources.rows(&evidence));
            assert_no_echo(&error, &[SECOND]);
        } else {
            assert_eq!(resources.rows(&evidence).unwrap().count(), 1);
        }
        assert_eq!(server.requests(), 2);
    }
}

#[tokio::test]
async fn rendered_raw_number_matching_a_late_bearer_prevents_put() {
    for (number, reflected) in [("7.8e1", true), ("7.9e1", false)] {
        let body =
            format!(r#"{{"code":200,"data":{{"data":[{{"status":{{"value":{number}}}}}]}}}}"#);
        let account_body = r#"{"code":200,"data":{"accountId":123456}}"#;
        let acknowledgement =
            r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#;
        let server = Server::start(vec![
            reply("200 OK", body),
            reply("200 OK", account_body),
            reply("200 OK", acknowledgement),
        ]);
        let config = config(
            &server,
            ConfigOptions::default().with_credentials_provider(Arc::new(Rotating {
                sent: AtomicUsize::new(0),
                values: [FIRST, "x"],
                after: 2,
            })),
        );
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::for_write();
        let resources = list(config.session(), &ctx, &mut evidence).await.unwrap();
        assert!(resources.rows(&evidence).is_ok());
        let account = account_with_sources(
            config.session(),
            &ctx,
            resources.sources().unwrap(),
            &mut evidence,
        )
        .await
        .unwrap();
        let result = put_with_sources(
            config.session(),
            &ctx,
            "put-test",
            &account,
            setting(),
            resources.sources().unwrap(),
            &mut evidence,
        )
        .await;
        if reflected {
            assert_eq!(
                server.requests(),
                2,
                "the rotated bearer must prevent the PUT"
            );
            let failure = refusal(result);
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
        } else {
            result.unwrap();
            assert_eq!(server.requests(), 3);
            assert!(server.heads()[2].starts_with(b"PUT /gateway/api/v1/resources/autoRenew "));
        }
    }
}

#[tokio::test]
async fn reflected_successful_renewal_acknowledgement_is_not_settled() {
    let body =
        json!({"code":200,"data":{"successAll":true,"errorAutoRenewResources":[],"ignored":FIRST}})
            .to_string();
    let server = Server::start(vec![reply("200 OK", body)]);
    let config = static_config(&server);
    let (ctx, _) = RequestContext::new();
    let mut evidence = Evidence::for_write();
    let account = AccountId::fixture(&evidence, "123456");
    let failure = refusal(
        put(
            config.session(),
            &ctx,
            "put-test",
            &account,
            setting(),
            &mut evidence,
        )
        .await,
    );
    assert_eq!(failure.error().class(), ErrorClass::NotSettled);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_no_echo(failure.error(), &[FIRST]);
    assert_eq!(server.requests(), 1);
}

struct RejectInvalidation(AtomicUsize);

impl CredentialsProvider for RejectInvalidation {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async { Ok(Token::new(Secret::new(FIRST), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(Error::provider_failed())
        })
    }
}

#[tokio::test]
async fn billing_recovery_invalidation_failure_has_no_product_status() {
    let server = Server::start(vec![
        reply("401 Unauthorized", ""),
        reply("401 Unauthorized", ""),
    ]);
    let provider = Arc::new(RejectInvalidation(AtomicUsize::new(0)));
    let config = config(
        &server,
        ConfigOptions::default().with_credentials_provider(provider.clone()),
    );
    let (ctx, _) = RequestContext::new();
    for error in [
        refusal(list(config.session(), &ctx, &mut Evidence::new()).await),
        refusal(account(config.session(), &ctx, &mut Evidence::new()).await),
    ] {
        assert!(error.has_identity(ErrorClass::Auth));
        assert!(error.api_error().is_none());
        assert!(error.http_status().is_none());
    }
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn auto_renew_rechecks_account_header_source() {
    for (account_extra, inventory_extra, expected) in [
        (SECOND, "ordinary", 2),
        ("ordinary", SECOND, 2),
        ("ordinary", "ordinary", 3),
    ] {
        let server = Server::start(vec![
            reply(
                "200 OK",
                json!({"code":200,"data":{"data":[],"ignored":inventory_extra}}).to_string(),
            ),
            reply(
                "200 OK",
                json!({"code":200,"data":{"accountId":123456,"ignored":account_extra}}).to_string(),
            ),
            reply(
                "200 OK",
                r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#,
            ),
        ]);
        let config = config(
            &server,
            ConfigOptions::default().with_credentials_provider(Arc::new(Rotating {
                sent: AtomicUsize::new(0),
                values: [FIRST, SECOND],
                after: 2,
            })),
        );
        let (ctx, _) = RequestContext::new();
        let result = RequestContext::with_response_screening(async {
            let mut evidence = Evidence::for_write();
            let resources =
                list_with_sources(config.session(), &ctx, &SourceSet::default(), &mut evidence)
                    .await
                    .unwrap();
            assert_eq!(resources.rows(&evidence).unwrap().count(), 0);
            let sources = resources.sources().unwrap();
            let account = account_with_sources(config.session(), &ctx, sources, &mut evidence)
                .await
                .unwrap();
            put_with_sources(
                config.session(),
                &ctx,
                "put-test",
                &account,
                setting(),
                sources,
                &mut evidence,
            )
            .await
            .map(drop)
        })
        .await;
        assert_eq!(server.requests(), expected);
        if expected == 2 {
            let failure = refusal(result);
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            assert!(!format!("{:?}", failure.error()).contains(SECOND));
        } else {
            result.unwrap();
        }
    }
}
