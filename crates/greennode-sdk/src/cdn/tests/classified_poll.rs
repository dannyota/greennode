use super::*;

#[tokio::test]
async fn clean_forbidden_allows_confirmation_and_settlement() {
    for confirmation in [true, false] {
        let mut replies = vec![reply(DISABLED), reply(TOGGLED)];
        if !confirmation {
            replies.push(reply(DEPLOYING));
        }
        replies.extend([with_status("403 Forbidden", "{}"), reply(ACTIVE)]);
        let server = Server::start(replies);
        let client = cdn_client(&server);
        let result = client
            .enable_web_accelerator(
                &RequestContext::new().0,
                EnableWebAcceleratorInput {
                    no_wait: confirmation,
                    ..EnableWebAcceleratorInput::new("cdn-1")
                },
            )
            .await;
        assert!(
            result.is_ok(),
            "confirmation={confirmation} requests={} class={:?} status={:?} refusal={}",
            server.requests(),
            result.as_ref().err().map(|failure| failure.error().class()),
            result
                .as_ref()
                .err()
                .and_then(|failure| failure.error().api_error())
                .and_then(|api| api.status()),
            result
                .as_ref()
                .err()
                .is_some_and(|failure| failure.error().detail::<RefusedGuard>().is_some()),
        );
        assert_eq!(server.requests(), if confirmation { 4 } else { 5 });
    }
}

#[tokio::test]
async fn failed_poll_rechecks_late_credential_before_next_send() {
    for confirmation in [true, false] {
        for reflected in [true, false] {
            let mut replies = vec![reply(DISABLED), reply(TOGGLED)];
            if !confirmation {
                replies.push(reply(DEPLOYING));
            }
            replies.extend([
                with_status(
                    "403 Forbidden",
                    &json!({"trace": if reflected { LATE } else { "ordinary" }}).to_string(),
                ),
                reply(ACTIVE),
            ]);
            let server = Server::start(replies);
            let client = cdn_client(&server);
            let ctx = RequestContext::new().0;
            let count = if confirmation { 3 } else { 4 };
            let result = with_rotating_key(
                INITIAL_KEY,
                LATE,
                count,
                client.enable_web_accelerator(
                    &ctx,
                    EnableWebAcceleratorInput {
                        no_wait: confirmation,
                        ..EnableWebAcceleratorInput::new("cdn-1")
                    },
                ),
            )
            .await;
            if reflected {
                let failure = result.unwrap_err();
                assert_eq!(
                    failure.error().api_error().unwrap().code(),
                    "InvalidResponse"
                );
                assert_eq!(server.requests(), count);
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), count + 1);
            }
        }
    }
}

#[tokio::test]
async fn refused_failed_poll_never_sends_another_read() {
    for confirmation in [true, false] {
        let mut replies = vec![reply(DISABLED), reply(TOGGLED)];
        if !confirmation {
            replies.push(reply(DEPLOYING));
        }
        replies.extend([
            with_status("403 Forbidden", &json!({"trace": INITIAL_KEY}).to_string()),
            reply(ACTIVE),
        ]);
        let server = Server::start(replies);
        let client = cdn_client(&server);
        let result = client
            .enable_web_accelerator(
                &RequestContext::new().0,
                EnableWebAcceleratorInput {
                    no_wait: confirmation,
                    ..EnableWebAcceleratorInput::new("cdn-1")
                },
            )
            .await;
        let failure = result.unwrap_err();
        assert_eq!(server.requests(), if confirmation { 3 } else { 4 });
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(
            failure.error().class(),
            if confirmation {
                ErrorClass::Api
            } else {
                ErrorClass::NotSettled
            }
        );
        assert!(failure.error().receipt_refused());
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
    }
}

#[tokio::test]
async fn confirmation_tolerates_missing_but_settlement_stops() {
    for confirmation in [true, false] {
        let mut replies = vec![reply(DISABLED), reply(TOGGLED)];
        if !confirmation {
            replies.push(reply(DEPLOYING));
        }
        replies.extend([with_status("404 Not Found", ""), reply(ACTIVE)]);
        let server = Server::start(replies);
        let client = cdn_client(&server);
        let result = client
            .enable_web_accelerator(
                &RequestContext::new().0,
                EnableWebAcceleratorInput {
                    no_wait: confirmation,
                    ..EnableWebAcceleratorInput::new("cdn-1")
                },
            )
            .await;
        assert_eq!(result.is_ok(), confirmation);
        assert_eq!(server.requests(), 4);
    }
}

#[tokio::test]
async fn no_response_allows_next_poll() {
    for confirmation in [true, false] {
        let mut replies = vec![reply(DISABLED), reply(TOGGLED)];
        if !confirmation {
            replies.push(reply(DEPLOYING));
        }
        replies.extend([
            Response::Close,
            Response::Close,
            Response::Close,
            Response::Close,
            reply(ACTIVE),
        ]);
        let server = Server::start(replies);
        let client = cdn_client(&server);
        let result = client
            .enable_web_accelerator(
                &RequestContext::new().0,
                EnableWebAcceleratorInput {
                    no_wait: confirmation,
                    ..EnableWebAcceleratorInput::new("cdn-1")
                },
            )
            .await;
        assert!(
            result.is_ok(),
            "confirmation={confirmation} requests={}",
            server.requests()
        );
        assert_eq!(server.requests(), if confirmation { 7 } else { 8 });
    }
}

#[tokio::test]
async fn later_failure_supersedes_previous_failure_receipt() {
    let server = Server::start(vec![
        reply(DISABLED),
        reply(TOGGLED),
        with_status("403 Forbidden", &json!({"trace": LATE}).to_string()),
        with_status("403 Forbidden", "{}"),
        reply(ACTIVE),
    ]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    let result = with_rotating_key(
        INITIAL_KEY,
        LATE,
        4,
        client.enable_web_accelerator(
            &ctx,
            EnableWebAcceleratorInput {
                no_wait: true,
                ..EnableWebAcceleratorInput::new("cdn-1")
            },
        ),
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn settlement_retires_each_clean_failure_receipt() {
    let mut replies = vec![reply(DISABLED), reply(TOGGLED), reply(DEPLOYING)];
    replies.extend((0..30).map(|_| with_status("403 Forbidden", "{}")));
    replies.push(reply(ACTIVE));
    let server = Server::start(replies);
    let client = cdn_client(&server);
    let result = client
        .enable_web_accelerator(
            &RequestContext::new().0,
            EnableWebAcceleratorInput::new("cdn-1"),
        )
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 34);
}

#[tokio::test]
async fn confirmation_rechecks_missing_reply_before_next_poll() {
    for reflected in [true, false] {
        let body = json!({"trace": if reflected { LATE } else { "ordinary" }}).to_string();
        let server = Server::start(vec![
            reply(DISABLED),
            reply(TOGGLED),
            with_status("404 Not Found", &body),
            reply(ACTIVE),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let result = with_rotating_key(
            INITIAL_KEY,
            LATE,
            3,
            client.enable_web_accelerator(
                &ctx,
                EnableWebAcceleratorInput {
                    no_wait: true,
                    ..EnableWebAcceleratorInput::new("cdn-1")
                },
            ),
        )
        .await;
        if reflected {
            let failure = result.unwrap_err();
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
            assert_eq!(server.requests(), 3);
        } else {
            assert!(result.is_ok());
            assert_eq!(server.requests(), 4);
        }
    }
}

#[tokio::test]
async fn guarded_detail_exposes_declared_forbidden_source() {
    let server = Server::start(vec![with_status("403 Forbidden", "{}")]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    let op = "cdn.EnableWebAccelerator";
    crate::wire::product::exit::scope(async {
        let mut evidence = Evidence::for_write();
        let failure = client
            .read_guard_detail(
                &ctx,
                op,
                "cdn-1",
                &SourceSet::default(),
                &mut evidence,
                true,
            )
            .await
            .err()
            .unwrap();
        let error = failure.error();
        let base = client.session.endpoints().cdn.as_ref().unwrap();
        let route = reads::GET_WEB.route;
        let target = crate::wire::product::operation::RequestTarget::new(
            base,
            op,
            http::Method::GET,
            route,
            &["cdn-1"],
            &[],
        )
        .unwrap();
        let proof = error.declared_failure_sources(http::StatusCode::FORBIDDEN, &target, |_| true);
        assert!(
            matches!(proof, Ok(Some(_))),
            "class={:?} status={:?} refusal={} ",
            error.class(),
            error.api_error().and_then(|api| api.status()),
            error.receipt_refused()
        );
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn terminal_preflight_error_does_not_require_a_failure_receipt() {
    let server = Server::start(vec![with_status("403 Forbidden", "{}")]);
    let client = cdn_client(&server);
    let ctx = RequestContext::new().0;
    crate::wire::product::exit::scope(async {
        let mut evidence = Evidence::for_write();
        let _held: Vec<_> = (0..512)
            .map(|_| evidence.retain_test_receipt("cdn.held", b"{}").unwrap())
            .collect();
        let failure = client
            .read_guard_detail(
                &ctx,
                "cdn.EnableWebAccelerator",
                "cdn-1",
                &SourceSet::default(),
                &mut evidence,
                false,
            )
            .await
            .err()
            .unwrap();
        assert_eq!(
            failure.error().api_error().and_then(|api| api.status()),
            Some(403)
        );
        assert!(!failure.error().receipt_refused());
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn forbidden_preflight_stays_terminal() {
    let server = Server::start(vec![with_status("403 Forbidden", "{}"), reply(TOGGLED)]);
    let client = cdn_client(&server);
    let failure = client
        .enable_web_accelerator(
            &RequestContext::new().0,
            EnableWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "Forbidden");
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn settlement_withholds_partial_when_last_good_source_is_refused() {
    for reflected in [true, false] {
        let pending = data_field(
            DEPLOYING,
            "ignoredFixture",
            json!(if reflected { LATE } else { "ordinary" }),
        );
        let server = Server::start(vec![
            reply(DISABLED),
            reply(TOGGLED),
            reply(&pending),
            reply(ACTIVE),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let result = with_rotating_key(
            INITIAL_KEY,
            LATE,
            3,
            client.enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1")),
        )
        .await;
        if reflected {
            let failure = result.unwrap_err();
            assert!(failure.partial().is_none());
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
            assert_eq!(server.requests(), 3);
        } else {
            assert!(result.is_ok());
            assert_eq!(server.requests(), 4);
        }
    }
}

#[tokio::test]
async fn one_shot_update_withholds_partial_after_late_source_refusal() {
    for reflected in [true, false] {
        let current = data_field(
            ACTIVE,
            "ignoredFixture",
            json!(if reflected { LATE } else { "ordinary" }),
        );
        let server = Server::start(vec![reply(&current), reply(UPDATED), reply(ACTIVE)]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let input = UpdateWebAcceleratorInput {
            origin_host_header: Some("new.example.test".into()),
            no_wait: true,
            ..UpdateWebAcceleratorInput::new("cdn-1")
        };
        let result = with_rotating_key(
            INITIAL_KEY,
            LATE,
            2,
            client.update_web_accelerator(&ctx, input),
        )
        .await;
        if reflected {
            let failure = result.unwrap_err();
            assert!(failure.partial().is_none());
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
            assert_eq!(server.requests(), 2);
        } else {
            assert!(result.is_ok());
            assert_eq!(server.requests(), 3);
        }
    }
}

#[tokio::test]
async fn one_shot_refused_response_keeps_clean_partial() {
    for response in [
        reply(r#"{"Success":true,"data":{}}"#),
        reply(&json!({"success": true, "data": {"cdnId":"cdn-1", "status":1, "ignoredFixture":INITIAL_KEY}}).to_string()),
        Response::RawClose(
            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nContent-Type: application/json\r\n\r\n{}"
                .to_vec(),
        ),
    ] {
        let server = Server::start(vec![reply(ACTIVE), reply(UPDATED), response]);
        let client = cdn_client(&server);
        let result = client
            .update_web_accelerator(
                &RequestContext::new().0,
                UpdateWebAcceleratorInput {
                    origin_host_header: Some("new.example.test".into()),
                    no_wait: true,
                    ..UpdateWebAcceleratorInput::new("cdn-1")
                },
            )
            .await;
        let failure = result.unwrap_err();
        assert!(failure.partial().is_some());
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn one_shot_interruption_keeps_clean_partial() {
    for deadline in [false, true] {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (proceed_tx, proceed_rx) = tokio::sync::oneshot::channel();
        let server = Server::start(vec![
            reply(ACTIVE),
            reply(UPDATED),
            Response::Gated {
                ready: ready_tx,
                proceed: proceed_rx,
                response: Vec::new(),
            },
        ]);
        let clock = Arc::new(TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_clock(clock.clone())
            .with_static_token(Secret::new("toy-management-token"))
            .with_cdn_api_key(Secret::new(INITIAL_KEY))
            .with_endpoint_overrides(EndpointOverrides {
                cdn: Some(format!("{}/vcdn-api/", server.origin)),
                ..Default::default()
            });
        let config = Config::new(with_product_loopback(Product::Cdn, options, &server)).unwrap();
        let client = Client::new(&config);
        let (parent, cancel) = RequestContext::new();
        let ctx = if deadline {
            parent.child_with_deadline(clock.monotonic_now() + Duration::from_secs(1))
        } else {
            parent
        };
        let input = UpdateWebAcceleratorInput {
            origin_host_header: Some("new.example.test".into()),
            no_wait: true,
            ..UpdateWebAcceleratorInput::new("cdn-1")
        };
        let operation = client.update_web_accelerator(&ctx, input);
        tokio::pin!(operation);
        let (result, reached) = tokio::select! {
            result = &mut operation => (result, false),
            ready = ready_rx => {
                ready.unwrap();
                if deadline { clock.advance(Duration::from_secs(1)); } else { cancel.cancel(); }
                let result = operation.await;
                let _ = proceed_tx.send(());
                (result, true)
            }
        };
        assert!(reached);
        let failure = result.unwrap_err();
        assert!(failure.partial().is_some());
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn declared_write_401_with_provider_invalid_response_code_still_reads_detail() {
    let server = Server::start(vec![
        reply(ACTIVE),
        with_status("401 Unauthorized", r#"{"code":"InvalidResponse"}"#),
        reply(NOT_FOUND),
    ]);
    let failure = cdn_client(&server)
        .delete_web_accelerator(
            &RequestContext::new().0,
            DeleteWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::NotFound);
    assert!(!failure.error().receipt_refused());
}

#[tokio::test]
async fn declared_write_401_with_provider_invalid_response_code_keeps_auth_when_detail_exists() {
    let server = Server::start(vec![
        reply(ACTIVE),
        with_status("401 Unauthorized", r#"{"code":"InvalidResponse"}"#),
        reply(ACTIVE),
    ]);
    let failure = cdn_client(&server)
        .delete_web_accelerator(
            &RequestContext::new().0,
            DeleteWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn undeclared_write_401_with_provider_invalid_response_code_stays_refused() {
    let server = Server::start(vec![with_status(
        "401 Unauthorized",
        r#"{"code":"InvalidResponse"}"#,
    )]);
    let failure = cdn_client(&server)
        .purge_paths(
            &RequestContext::new().0,
            PurgePathsInput::new("cdn.example.test", vec!["/a".into()]),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert!(failure.error().receipt_refused());
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn truncated_unauthorized_detail_keeps_original_auth_failure() {
    let server = Server::start(vec![
        reply(ACTIVE),
        with_status("401 Unauthorized", "{}"),
        Response::RawClose(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\n{}".to_vec()),
    ]);
    let failure = cdn_client(&server)
        .delete_web_accelerator(
            &RequestContext::new().0,
            DeleteWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(failure.error().api_error().unwrap().code(), "Unauthorized");
}
