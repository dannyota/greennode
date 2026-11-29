use super::*;

#[tokio::test]
async fn discarded_acknowledgement_cannot_reuse_a_stale_clean_screen() {
    for authenticated in [false, true] {
        let server = Server::start(vec![response("200 OK", &[])]);
        let (ctx, clock, deadline) = ctx();
        let provider = Provider::default();
        let source = PublicSource(&provider);
        let auth = if authenticated {
            Auth::Bearer(&source)
        } else {
            Auth::None
        };
        crate::wire::product::exit::scope(async {
            let reply = super::super::run(
                Runtime {
                    configured_credentials: None,
                    client: &client(&server),
                    ctx: &ctx,
                    clock: &clock,
                    deadline,
                    sleeper: &Immediate::default(),
                    discovery: None,
                    jitter: &mut || 0,
                },
                &Operation {
                    class: redirect::Classification::Write,
                    ..operation(Method::POST, redirect::Retry::Once)
                },
                auth,
                &request(&server.origin),
                RouteInputs::default(),
            )
            .await
            .unwrap();
            assert!(reply.check_discarded_acknowledgement("test").is_ok());
            let later = SentCredentials::for_test(vec![Secret::new("synthetic-later")]);
            let index = crate::wire::product::exit::current_index().unwrap();
            assert!(index.admit(&later, false).is_some());
            assert!(reply.check_discarded_acknowledgement("test").is_err());
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}
