use super::*;

#[tokio::test]
async fn write_unauthorized_receipt_is_bound_to_the_write_request() {
    use crate::cdn::wire::{Call, write_unauthorized_sources};
    use http::Method;

    let server = Server::start(vec![with_status("401 Unauthorized", "{}")]);
    let client = cdn_client(&server);
    let call = Call::write(
        "cdn.DeleteWebAccelerator",
        "v1/cdn/delete/{}",
        &Method::DELETE,
    );
    let wrong_method = Call::write("cdn.DeleteWebAccelerator", "v1/cdn/delete/{}", &Method::PUT);
    let wrong_operation = Call {
        id: "cdn.EnableWebAccelerator",
        ..call
    };
    let wrong_route = Call {
        route: "v1/cdn/status/change/{}",
        ..call
    };
    let base = client.session.endpoints().cdn.as_ref().unwrap();
    crate::wire::product::exit::scope(async {
        let mut evidence = Evidence::for_write();
        let failure = client
            .call_with_evidence(
                &RequestContext::new().0,
                &call,
                &["cdn-1"],
                Bytes::new(),
                &SourceSet::default(),
                &mut evidence,
            )
            .await
            .unwrap_err();
        assert!(
            write_unauthorized_sources(failure.error(), base, &call, &["cdn-1"])
                .unwrap()
                .is_some()
        );
        assert!(
            write_unauthorized_sources(failure.error(), base, &call, &["cdn-2"])
                .unwrap()
                .is_none()
        );
        assert!(
            write_unauthorized_sources(failure.error(), base, &wrong_method, &["cdn-1"])
                .unwrap()
                .is_none()
        );
        for wrong in [&wrong_operation, &wrong_route] {
            assert!(
                write_unauthorized_sources(failure.error(), base, wrong, &["cdn-1"])
                    .unwrap()
                    .is_none()
            );
        }
        let (error, _, _) = failure.into_parts();
        let refused = error.with_cause(Error::new(ErrorClass::Api).with_outer_detail(RefusedGuard));
        assert!(write_unauthorized_sources(&refused, base, &call, &["cdn-1"]).is_err());
    })
    .await;
}

#[tokio::test]
async fn explained_write_401_uses_the_original_write_path() {
    for update in [false, true] {
        for http_missing in [false, true] {
            let missing = if http_missing {
                with_status("404 Not Found", "")
            } else {
                reply(NOT_FOUND)
            };
            let server = Server::start(vec![
                reply(if update { ACTIVE } else { DISABLED }),
                with_status("401 Unauthorized", "{}"),
                missing,
            ]);
            let client = cdn_client(&server);
            let ctx = RequestContext::new().0;
            let (class, dispatch) = if update {
                let failure = client
                    .update_web_accelerator(
                        &ctx,
                        UpdateWebAcceleratorInput {
                            origin_host_header: Some("new.example.test".into()),
                            no_wait: true,
                            ..UpdateWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap_err();
                (failure.error().class(), failure.write_dispatch())
            } else {
                let failure = client
                    .enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1"))
                    .await
                    .unwrap_err();
                (failure.error().class(), failure.write_dispatch())
            };
            assert_eq!(class, ErrorClass::NotFound);
            assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent);
            assert_eq!(server.requests(), 3);
        }
    }
}

#[tokio::test]
async fn reflected_write_401_keeps_safe_key_diagnostics_without_follow_up() {
    let body = json!({"code": "KeyExpired", "message": INITIAL_KEY}).to_string();
    let server = Server::start(vec![reply(ACTIVE), with_status("401 Unauthorized", &body)]);
    let failure = cdn_client(&server)
        .delete_web_accelerator(
            &RequestContext::new().0,
            DeleteWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.code(), "KeyExpired");
    assert_eq!(api.status(), Some(401));
    assert!(!format!("{failure:?}").contains(INITIAL_KEY));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn oversized_write_401_keeps_key_diagnostic_without_follow_up() {
    let server = Server::start(vec![reply(ACTIVE), Server::oversized("401 Unauthorized")]);
    let failure = cdn_client(&server)
        .delete_web_accelerator(
            &RequestContext::new().0,
            DeleteWebAcceleratorInput::new("cdn-1"),
        )
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(401));
    assert_eq!(api.code(), "Unauthorized");
    assert_eq!(
        api.message(),
        "vCDN API key rejected: check the key and its expiry"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn write_401_reflecting_a_recorded_account_id_still_reads_detail() {
    const ACCOUNT: &str = "toy-account-id";
    let body = json!({"message": ACCOUNT}).to_string();
    for action in ["delete", "enable", "update"] {
        let preflight = data_field(
            if action == "enable" { DISABLED } else { ACTIVE },
            "userUuid",
            json!(ACCOUNT),
        );
        let server = Server::start(vec![
            reply(&preflight),
            with_status("401 Unauthorized", &body),
            reply(NOT_FOUND),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let (class, dispatch) = match action {
            "delete" => {
                let failure = client
                    .delete_web_accelerator(&ctx, DeleteWebAcceleratorInput::new("cdn-1"))
                    .await
                    .unwrap_err();
                (failure.error().class(), failure.write_dispatch())
            }
            "enable" => {
                let failure = client
                    .enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1"))
                    .await
                    .unwrap_err();
                (failure.error().class(), failure.write_dispatch())
            }
            _ => {
                let failure = client
                    .update_web_accelerator(
                        &ctx,
                        UpdateWebAcceleratorInput {
                            origin_host_header: Some("new.example.test".into()),
                            no_wait: true,
                            ..UpdateWebAcceleratorInput::new("cdn-1")
                        },
                    )
                    .await
                    .unwrap_err();
                (failure.error().class(), failure.write_dispatch())
            }
        };
        assert_eq!(class, ErrorClass::NotFound, "{action}");
        assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent, "{action}");
        assert_eq!(server.requests(), 3, "{action}");
    }
}

fn truncated_401() -> Response {
    Response::RawClose(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"a\""
            .to_vec(),
    )
}

#[tokio::test]
async fn truncated_toggle_401_still_confirms_and_reports_status_unconfirmed() {
    for (enable, scoped) in [(true, false), (false, false), (true, true), (false, true)] {
        let server = Server::start(vec![
            reply(if enable { DISABLED } else { ACTIVE }),
            truncated_401(),
            reply(NOT_FOUND),
        ]);
        let client = cdn_client(&server);
        let ctx = RequestContext::new().0;
        let run = async {
            if enable {
                let failure = client
                    .enable_web_accelerator(&ctx, EnableWebAcceleratorInput::new("cdn-1"))
                    .await
                    .unwrap_err();
                (
                    failure.error().class(),
                    failure.error().detail::<ErrorDetail>().copied(),
                    failure.write_dispatch(),
                    failure
                        .error()
                        .api_error()
                        .and_then(crate::ApiError::observed_status),
                )
            } else {
                let failure = client
                    .disable_web_accelerator(&ctx, DisableWebAcceleratorInput::new("cdn-1"))
                    .await
                    .unwrap_err();
                (
                    failure.error().class(),
                    failure.error().detail::<ErrorDetail>().copied(),
                    failure.write_dispatch(),
                    failure
                        .error()
                        .api_error()
                        .and_then(crate::ApiError::observed_status),
                )
            }
        };
        let (class, detail, dispatch, status) = if scoped {
            crate::wire::product::exit::scope(run).await
        } else {
            run.await
        };
        assert_eq!(class, ErrorClass::Api, "{enable} {scoped}");
        assert_eq!(
            detail,
            Some(ErrorDetail::StatusUnconfirmed),
            "{enable} {scoped}"
        );
        assert_eq!(
            dispatch,
            WriteDispatch::MayHaveBeenSent,
            "{enable} {scoped}"
        );
        assert_eq!(status, None, "{enable} {scoped}");
        assert_eq!(server.requests(), 3, "{enable} {scoped}");
    }
}
