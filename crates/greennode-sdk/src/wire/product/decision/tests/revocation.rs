use super::*;

#[tokio::test]
async fn one_recovery_is_shared_by_probes_and_resource() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            http("401 Unauthorized", Vec::new(), "{}"),
            caller("user-1"),
            projects(),
            http("401 Unauthorized", Vec::new(), "{}"),
        ],
        Some(provider.clone()),
        true,
    );
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let error = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap_err();
        assert!(error.has_class(ErrorClass::Auth));
    })
    .await;
    assert_eq!(
        paths(&fx.server),
        [
            "/accounts-api/v1/auth/userinfo",
            "/accounts-api/v1/auth/userinfo",
            "/v1/projects",
            "/v2/project-1/volumes/vol-1"
        ]
    );
    let sent = authorizations(&fx.server);
    assert_ne!(sent[0], sent[1]);
    assert_eq!(sent[1], sent[2]);
    assert_eq!(sent[2], sent[3]);
}

#[tokio::test]
async fn static_credentials_never_restart() {
    let fx = fixture(vec![http("401 Unauthorized", Vec::new(), "{}")], None, true);
    exit::scope(async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let error = pass(
            fx.config.session(),
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap_err();
        assert!(error.has_class(ErrorClass::Auth));
    })
    .await;
    assert_eq!(fx.server.requests(), 1);
}

#[tokio::test]
async fn a_different_caller_revokes_the_operation_before_a_mutation() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![
            caller("user-1"),
            projects(),
            ok("{}"),
            caller("user-2"),
            projects(),
            ok("{}"),
        ],
        Some(provider.clone()),
        true,
    );
    let outcome = exit::verify("test.Read", async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
        provider.rotate();
        assert!(
            pass(
                session,
                &ctx,
                &mut evidence,
                (SERVER, Some("project-1")),
                "server-1"
            )
            .await
            .is_err()
        );
        assert!(revoked());
        let sent = fx.server.requests();
        assert!(
            pass(
                session,
                &ctx,
                &mut evidence,
                (VOLUME, Some("project-1")),
                "vol-1"
            )
            .await
            .is_err()
        );
        assert_eq!(fx.server.requests(), sent);
        Ok::<&'static str, Failure<&'static str>>("released")
    })
    .await;
    let failure = outcome.unwrap_err();
    assert!(!failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
}

#[tokio::test]
async fn a_different_caller_after_a_mutation_is_not_settled() {
    let provider = Arc::new(Rotating::default());
    let fx = fixture(
        vec![caller("user-1"), projects(), ok("{}"), caller("user-2")],
        Some(provider.clone()),
        true,
    );
    let outcome = exit::verify("test.Write", async {
        let (ctx, _) = RequestContext::new();
        let mut evidence = Evidence::new();
        let session = fx.config.session();
        pass(
            session,
            &ctx,
            &mut evidence,
            (VOLUME, Some("project-1")),
            "vol-1",
        )
        .await
        .unwrap();
        provider.rotate();
        let refused = pass(
            session,
            &ctx,
            &mut evidence,
            (SERVER, Some("project-1")),
            "server-1",
        )
        .await
        .unwrap_err();
        Err::<&'static str, _>(Failure::new(
            *refused,
            Some("response-derived partial"),
            WriteDispatch::MayHaveBeenSent,
        ))
    })
    .await;
    let failure = outcome.unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}
