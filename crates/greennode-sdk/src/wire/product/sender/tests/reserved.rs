use super::*;

#[tokio::test]
async fn reserved_response_key_uses_malformed_body_view() {
    for body in [
        br#"{"$serde_json::private::RawValue":0,"ordinary":1}"#.as_slice(),
        br#"{"ordinary":1,"$serde_json::private::RawValue":0}"#,
        br#"{"ordinary":[{"\u0024serde_json::private::RawValue":0}]}"#,
    ] {
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let (ctx, clock, deadline) = ctx();
        let source = Provider::default();
        let sleeper = Immediate::default();
        let reply = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &operation(Method::GET, redirect::Retry::Once),
            Auth::Bearer(&PublicSource(&source)),
            &request(&server.origin),
            &sleeper,
            &mut || 0
        )
        .await
        .unwrap();
        assert!(reply.malformed_json());
        assert_eq!(reply.body.len(), body.len());
    }
}

#[tokio::test]
async fn reserved_response_matches_malformed_screen_for_http_statuses() {
    for status in [
        "200 OK",
        "400 Bad Request",
        "401 Unauthorized",
        "403 Forbidden",
        "404 Not Found",
        "429 Too Many Requests",
    ] {
        let mut screens = Vec::new();
        let hostile = br#"{"ordinary":1,"$serde_json::private::RawValue":0}"#;
        let mut malformed = vec![b' '; hostile.len()];
        malformed[0] = b'{';
        for body in [hostile.as_slice(), malformed.as_slice()] {
            let server = Server::start(vec![Response::Http {
                status: status.into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body: body.to_vec(),
            }]);
            let (ctx, clock, deadline) = ctx();
            let source = Provider::default();
            let sleeper = Immediate::default();
            let reply = run!(
                &client(&server),
                &ctx,
                &clock,
                deadline,
                &operation(Method::GET, redirect::Retry::Once),
                Auth::Bearer(&PublicSource(&source)),
                &request(&server.origin),
                &sleeper,
                &mut || 0
            )
            .await
            .unwrap();
            let error = reply
                .classify(
                    "test.response",
                    &[http::StatusCode::OK],
                    (true, false, redirect::Retry::Once),
                    false,
                )
                .err()
                .map(|error| {
                    (
                        error.class(),
                        error
                            .api_error()
                            .map(|api| (api.code().to_owned(), api.status())),
                    )
                });
            screens.push((reply.status, reply.reflection, error, server.requests()));
        }
        assert_eq!(screens[0], screens[1]);
    }
}

#[tokio::test]
async fn reserved_text_in_values_and_opaque_responses_is_preserved() {
    for (body, opaque) in [
        (
            br#"{"value":"$serde_json::private::RawValue"}"#.as_slice(),
            false,
        ),
        (br#"{"$serde_json::private::RawValueExtra":0}"#, false),
        (br#"{"$serde_json::private::rawvalue":0}"#, false),
        (
            br#"<html>{"$serde_json::private::RawValue":0}</html>"#,
            true,
        ),
    ] {
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let (ctx, clock, deadline) = ctx();
        let source = Provider::default();
        let public_source = PublicSource(&source);
        let auth = if opaque {
            Auth::None
        } else {
            Auth::Bearer(&public_source)
        };
        let sleeper = Immediate::default();
        let reply = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &operation(Method::GET, redirect::Retry::Once),
            auth,
            &request(&server.origin),
            &sleeper,
            &mut || 0
        )
        .await
        .unwrap();
        assert!(reply.body.as_slice() == body);
    }
}

#[tokio::test]
async fn reserved_key_in_not_found_stream_or_bom_is_never_clean() {
    for body in [
        br#"{} {"$serde_json::private::RawValue":0,"ordinary":1}"#.as_slice(),
        br#"{} {"ordinary":1,"$serde_json::private::RawValue":0}"#,
        b"\xef\xbb\xbf{\"$serde_json::private::RawValue\":0,\"ordinary\":1}",
        b"\xef\xbb\xbf{\"ordinary\":1,\"$serde_json::private::RawValue\":0}",
    ] {
        let server = Server::start(vec![Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let (ctx, clock, deadline) = ctx();
        let source = Provider::default();
        let sleeper = Immediate::default();
        let reply = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &operation(Method::GET, redirect::Retry::Once),
            Auth::Bearer(&PublicSource(&source)),
            &request(&server.origin),
            &sleeper,
            &mut || 0
        )
        .await
        .unwrap();
        assert_eq!(reply.reflection, Screen::Indeterminate);
        assert!(reply.malformed_json());
        assert!(reply.clean_absence().unwrap().is_none());
    }
}

#[tokio::test]
async fn reserved_key_screen_uses_the_same_work_as_malformed_body() {
    let original = br#"{"ordinary":1,"$serde_json::private::RawValue":0}"#;
    let mut malformed = vec![b' '; original.len()];
    malformed[..8].copy_from_slice(b"{invalid");
    let mut view = vec![b' '; original.len()];
    view[0] = b'{';
    let op = operation(Method::GET, redirect::Retry::Once);
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-secret")]);
    for acknowledgement in [false, true] {
        let mut observations = Vec::new();
        for (body, raw) in [
            (malformed.as_slice(), None),
            (view.as_slice(), Some(original.as_slice())),
        ] {
            let reply = send::Reply {
                status: http::StatusCode::FORBIDDEN,
                headers: HeaderMap::new(),
                body: body.to_vec(),
            };
            let budget = super::super::super::response::ScanBudget::new(original.len());
            let screen = op.screen_reply(false, &reply, &credentials, &credentials, &budget, raw);
            let url = url::Url::parse("https://example.test/").unwrap();
            crate::wire::product::exit::scope(async {
                let response = super::super::Response::from_exchange(
                    (
                        reply,
                        budget,
                        true,
                        raw.map(|bytes| zeroize::Zeroizing::new(bytes.to_vec())),
                    ),
                    screen,
                    credentials.clone(),
                    &op,
                    (&url, false),
                    &url,
                    RouteInputs::default(),
                );
                let before = response.work.spent();
                let result = if acknowledgement {
                    response.check_opaque_acknowledgement("test").is_ok()
                } else {
                    response.check_discarded_acknowledgement("test").is_ok()
                };
                assert!(response.work.spent() > before);
                observations.push((screen, result, response.work.spent()));
            })
            .await;
        }
        assert_eq!(observations[0], observations[1]);
    }
}

#[tokio::test]
async fn reserved_guard_discovery_catalogue_and_retry_match_malformed() {
    let reserved = br#"{"ordinary":1,"$serde_json::private::RawValue":0}"#;
    for mode in ["guard", "discovery", "catalogue", "retry"] {
        let stream = [b"{} ".as_slice(), reserved.as_slice()].concat();
        let hostile = if mode == "catalogue" {
            stream.as_slice()
        } else {
            reserved.as_slice()
        };
        let mut malformed = vec![b' '; hostile.len()];
        malformed[0] = b'{';
        let mut outcomes = Vec::new();
        for body in [malformed.as_slice(), hostile] {
            let status = if mode == "retry" {
                "429 Too Many Requests"
            } else {
                "200 OK"
            };
            let response = || Response::Http {
                status: status.into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body: body.to_vec(),
            };
            let server = Server::start(vec![response(), response()]);
            let (ctx, clock, deadline) = ctx();
            let source = Provider::default();
            let sleeper = Immediate::default();
            let mut op = operation(Method::GET, redirect::Retry::Repeatable);
            op.guard = (mode == "guard").then_some("test.guard");
            op.catalogue_stream = mode == "catalogue";
            if mode == "discovery" {
                op.project_discovery = Some(ProjectDiscovery {
                    id: "test.discovery",
                    accepted: &[http::StatusCode::OK],
                });
            }
            let result = run!(
                &client(&server),
                &ctx,
                &clock,
                deadline,
                &op,
                Auth::Bearer(&PublicSource(&source)),
                &request(&server.origin),
                &sleeper,
                &mut || 0
            )
            .await;
            let describe = |error: &crate::Error| {
                (
                    error.class(),
                    error
                        .api_error()
                        .map(|api| (api.code().to_owned(), api.status())),
                )
            };
            let observed = match result {
                Ok(reply) => {
                    let error = reply
                        .classify(
                            "test.response",
                            &[http::StatusCode::OK],
                            (true, false, redirect::Retry::Repeatable),
                            false,
                        )
                        .err()
                        .map(|error| describe(&error));
                    (
                        Some(reply.reflection),
                        reply.malformed_json(),
                        reply.status.as_u16(),
                        error,
                    )
                }
                Err(failure) => {
                    let error = match &failure.error {
                        Error::Provider(error) => Some(describe(error)),
                        _ => None,
                    };
                    (
                        None,
                        error.is_some(),
                        failure.status.unwrap().as_u16(),
                        error,
                    )
                }
            };
            outcomes.push((
                observed,
                server.requests(),
                sleeper.0.load(Ordering::SeqCst),
            ));
        }
        assert_eq!(outcomes[0], outcomes[1]);
        if mode == "retry" {
            assert_eq!(outcomes[0].1, 2);
        }
    }
}

#[tokio::test]
async fn reserved_response_still_scans_original_credential_bytes() {
    let body = br#"{"ordinary":"toy-first","$serde_json::private::RawValue":0}"#;
    let server = Server::start(vec![Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.to_vec(),
    }]);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let mut op = operation(Method::GET, redirect::Retry::Once);
    op.guard = Some("test.guard");
    let result = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &op,
        Auth::Bearer(&PublicSource(&source)),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await;
    let Err(failure) = result else {
        panic!("expected guard refusal")
    };
    assert!(matches!(failure.error, Error::Provider(_)));
    assert_eq!(failure.status, None);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn unauthenticated_reserved_not_found_has_no_absence_proof() {
    for body in [
        br#"{"$serde_json::private::RawValue":0,"ordinary":1}"#.as_slice(),
        br#"{"ordinary":1,"$serde_json::private::RawValue":0}"#,
        b"{invalid",
    ] {
        let server = Server::start(vec![Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let (ctx, clock, deadline) = ctx();
        let sleeper = Immediate::default();
        crate::wire::product::exit::scope(async {
            let reply = super::super::run(
                Runtime {
                    configured_credentials: None,
                    client: &client(&server),
                    ctx: &ctx,
                    clock: &clock,
                    deadline,
                    sleeper: &sleeper,
                    discovery: None,
                    jitter: &mut || 0,
                },
                &operation(Method::GET, redirect::Retry::Once),
                Auth::None,
                &request(&server.origin),
                RouteInputs {
                    descriptor: Some(("test.read", "")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(reply.clean_absence().unwrap().is_none());
        })
        .await;
    }
}

#[tokio::test]
async fn reserved_not_found_never_confirms_absence_for_a_direct_request() {
    for (body, clean) in [
        (b"{}".as_slice(), true),
        (
            b"\x0c{\"a\":1,\"$serde_json::private::RawValue\":0}".as_slice(),
            false,
        ),
        (
            br#"{} {"$serde_json::private::RawValue":0,"ordinary":1}"#.as_slice(),
            false,
        ),
        (
            br#"{} {"ordinary":1,"$serde_json::private::RawValue":0}"#.as_slice(),
            false,
        ),
        (
            b"\xef\xbb\xbf{\"$serde_json::private::RawValue\":0,\"ordinary\":1}".as_slice(),
            false,
        ),
        (
            b"\xef\xbb\xbf{\"ordinary\":1,\"$serde_json::private::RawValue\":0}".as_slice(),
            false,
        ),
    ] {
        let server = Server::start(vec![Response::Http {
            status: "404 Not Found".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let (ctx, clock, deadline) = ctx();
        let source = Provider::default();
        let sleeper = Immediate::default();
        crate::wire::product::exit::scope(async {
            let reply = super::super::run(
                Runtime {
                    configured_credentials: None,
                    client: &client(&server),
                    ctx: &ctx,
                    clock: &clock,
                    deadline,
                    sleeper: &sleeper,
                    discovery: None,
                    jitter: &mut || 0,
                },
                &operation(Method::GET, redirect::Retry::Once),
                Auth::Bearer(&PublicSource(&source)),
                &request(&server.origin),
                RouteInputs {
                    descriptor: Some(("test.read", "")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(reply.clean_absence().unwrap().is_some(), clean);
        })
        .await;
    }
}
