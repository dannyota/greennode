use super::*;

async fn failure(replies: Vec<Response>) -> Box<Error> {
    let fx = fixture(replies, None, true);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let prerequisites = SourceSet::default();
        let exchange = Exchange::new(
            fx.config.session(),
            &ctx,
            VOLUME,
            Some("project-1"),
            &prerequisites,
        )
        .unwrap();
        exchange.verify(&mut evidence).await.err().unwrap()
    })
    .await
}

#[tokio::test]
async fn a_clean_status_failure_of_the_caller_probe_is_typed() {
    for status in [
        "403 Forbidden",
        "404 Not Found",
        "500 Internal Server Error",
    ] {
        let error = failure(vec![http(status, Vec::new(), "{}")]).await;
        let expected = status[..3].parse::<u16>().unwrap();
        assert_eq!(probe_status(&error), Some(expected), "{status}");
    }
}

#[tokio::test]
async fn a_clean_status_failure_of_the_project_probe_is_typed() {
    for status in [
        "403 Forbidden",
        "404 Not Found",
        "500 Internal Server Error",
    ] {
        let error = failure(vec![caller("user-1"), http(status, Vec::new(), "{}")]).await;
        let expected = status[..3].parse::<u16>().unwrap();
        assert_eq!(probe_status(&error), Some(expected), "{status}");
    }
}

#[tokio::test]
async fn a_failed_probe_returns_every_source_of_its_attempt() {
    for (replies, accumulated) in [
        (vec![http("403 Forbidden", Vec::new(), "{}")], 1),
        (
            vec![caller("user-1"), http("403 Forbidden", Vec::new(), "{}")],
            2,
        ),
    ] {
        let fx = fixture(replies, None, true);
        exit::scope(async {
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let prerequisites = SourceSet::default();
            let exchange = Exchange::new(
                fx.config.session(),
                &ctx,
                VOLUME,
                Some("project-1"),
                &prerequisites,
            )
            .unwrap()
            .keeping_probe_failures()
            .unwrap();
            let error = exchange.verify(&mut evidence).await.err().unwrap();
            let sources = probe_failure_sources(&error).unwrap();
            assert_eq!(sources.receipts().count(), accumulated);
        })
        .await;
    }
}

#[tokio::test]
async fn a_typed_status_keeps_its_public_code() {
    let denied = failure(vec![http("403 Forbidden", Vec::new(), "{}")]).await;
    assert!(denied.has_class(ErrorClass::PermissionDenied));
    let missing = failure(vec![http("404 Not Found", Vec::new(), "{}")]).await;
    assert_eq!(
        missing.api_error().map(crate::ApiError::code),
        Some("InvalidResponse")
    );
}

#[tokio::test]
async fn refusals_other_than_a_clean_status_are_terminal() {
    let replies = [
        vec![http(
            "302 Found",
            vec![("Location".into(), "https://localhost/elsewhere".into())],
            "",
        )],
        vec![ok("not json")],
        vec![ok(r#"{"userId":" ","accountId":1,"userType":"iam-user"}"#)],
        vec![caller("user-1"), ok("not json")],
        vec![
            caller("user-1"),
            ok(r#"{"projects":[{"projectId":"project-2","region":"hcm-3"}]}"#),
        ],
        vec![http("401 Unauthorized", Vec::new(), "{}")],
    ];
    for replies in replies {
        let error = failure(replies).await;
        assert_eq!(probe_status(&error), None);
    }
}

#[tokio::test]
async fn revocation_and_cancellation_are_terminal() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![caller("user-1"), projects(), caller("user-2")],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        let prerequisites = SourceSet::default();
        Exchange::new(session, &ctx, VOLUME, Some("project-1"), &prerequisites)
            .unwrap()
            .verify(&mut evidence)
            .await
            .unwrap();
        provider.rotate();
        let mismatch = Exchange::new(session, &ctx, SERVER, Some("project-1"), &prerequisites)
            .unwrap()
            .verify(&mut evidence)
            .await
            .err()
            .unwrap();
        assert_eq!(probe_status(&mismatch), None);
        let revoked = Exchange::new(session, &ctx, SERVER, Some("project-1"), &prerequisites)
            .unwrap()
            .verify(&mut evidence)
            .await
            .err()
            .unwrap();
        assert_eq!(probe_status(&revoked), None);
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_context_is_terminal() {
    let fx = fixture(vec![caller("user-1")], None, true);
    exit::scope(async {
        let (ctx, cancel) = RequestContext::new();
        cancel.cancel();
        let mut evidence = Evidence::new();
        let prerequisites = SourceSet::default();
        let error = Exchange::new(
            fx.config.session(),
            &ctx,
            VOLUME,
            Some("project-1"),
            &prerequisites,
        )
        .unwrap()
        .verify(&mut evidence)
        .await
        .err()
        .unwrap();
        assert_eq!(probe_status(&error), None);
    })
    .await;
}

#[tokio::test]
async fn a_reflected_403_is_never_typed() {
    let reflected = r#"{"message":"toy-bearer"}"#;
    for replies in [
        vec![http("403 Forbidden", Vec::new(), reflected)],
        vec![
            caller("user-1"),
            http("403 Forbidden", Vec::new(), reflected),
        ],
    ] {
        let error = failure(replies).await;
        assert_eq!(probe_status(&error), None);
    }
}

#[tokio::test]
async fn a_reflected_status_of_any_kind_is_never_typed() {
    let reflected = r#"{"message":"toy-bearer"}"#;
    for status in ["404 Not Found", "500 Internal Server Error"] {
        for replies in [
            vec![http(status, Vec::new(), reflected)],
            vec![caller("user-1"), http(status, Vec::new(), reflected)],
        ] {
            let error = failure(replies).await;
            assert_eq!(probe_status(&error), None, "{status}");
        }
    }
}
