use super::*;

#[tokio::test]
async fn toggle_confirmation_rechecks_absence_before_next_poll() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    for pause in [true, false] {
        let (initial, target) = if pause {
            (CHECK, disabled.as_str())
        } else {
            (disabled.as_str(), CHECK)
        };
        for reflected in [true, false] {
            let server = Server::start(vec![
                response("200 OK", initial),
                response("200 OK", "{}"),
                response(
                    "404 Not Found",
                    &json!({"trace": if reflected { LATE } else { "ordinary" }}).to_string(),
                ),
                response("200 OK", target),
            ]);
            let client = rotating(&server, 3, LATE);
            let ctx = RequestContext::new().0;
            let result = if pause {
                client
                    .pause_check(&ctx, PauseCheckInput::new("chk-1"))
                    .await
                    .map(|_| ())
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().api_error().map(|api| api.code().to_owned()),
                        )
                    })
            } else {
                client
                    .resume_check(&ctx, ResumeCheckInput::new("chk-1"))
                    .await
                    .map(|_| ())
                    .map_err(|failure| {
                        (
                            failure.write_dispatch(),
                            failure.error().api_error().map(|api| api.code().to_owned()),
                        )
                    })
            };
            if reflected {
                let (dispatch, code) = result.unwrap_err();
                assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent);
                assert_eq!(code.as_deref(), Some("InvalidResponse"));
                assert_eq!(server.requests(), 3);
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), 4);
            }
        }
    }
}

#[tokio::test]
async fn toggle_confirmation_continues_clean_forbidden() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", "{}"),
        response("403 Forbidden", "{}"),
        response("200 OK", &disabled),
    ]);
    let client = rotating(&server, 99, LATE);
    let result = client
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn toggle_confirmation_rechecks_failed_poll_before_next_send() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    for reflected in [true, false] {
        let server = Server::start(vec![
            response("200 OK", CHECK),
            response("200 OK", "{}"),
            response(
                "403 Forbidden",
                &json!({"trace": if reflected { LATE } else { "ordinary" }}).to_string(),
            ),
            response("200 OK", &disabled),
        ]);
        let client = rotating(&server, 3, LATE);
        let result = client
            .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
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
async fn toggle_confirmation_continues_after_no_response() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", "{}"),
        Response::Close,
        Response::Close,
        Response::Close,
        Response::Close,
        response("200 OK", &disabled),
    ]);
    let client = rotating(&server, 99, LATE);
    let result = client
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn toggle_confirmation_refused_failure_stops_polling() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", "{}"),
        response(
            "403 Forbidden",
            &json!({"trace": "fixture-initial-monitor-bearer"}).to_string(),
        ),
        response("200 OK", &disabled),
    ]);
    let client = rotating(&server, 99, LATE);
    let result = client
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn toggle_confirmation_retires_superseded_failed_poll() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", "{}"),
        response("403 Forbidden", &json!({"trace": LATE}).to_string()),
        response("403 Forbidden", "{}"),
        response("200 OK", &disabled),
    ]);
    let client = rotating(&server, 4, LATE);
    let result = client
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn forbidden_preflight_stays_terminal() {
    let server = Server::start(vec![
        response("403 Forbidden", "{}"),
        response("200 OK", "{}"),
    ]);
    let client = rotating(&server, 99, LATE);
    let failure = client
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "Forbidden");
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}
