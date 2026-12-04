use super::*;

#[tokio::test]
async fn long_initial_path_can_redirect_to_a_short_path() {
    let server = Server::start(vec![
        response("302 Found", &[("Location", "/short")]),
        response("200 OK", &[]),
    ]);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let initial = format!("{}/{}", server.origin, "x".repeat(40_000));
    let result = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &request(&initial),
        &sleeper,
        &mut || 0
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert!(result.is_ok());
    assert!(server.heads()[1].starts_with(b"GET /short "));
}

#[tokio::test]
async fn cross_host_redirect_retries_original_and_never_sends_to_destination() {
    let other = Server::start(vec![response("200 OK", &[])]);
    let target = format!("{}/other", other.origin);
    let redirect = || response("302 Found", &[("Location", &target)]);
    let server = Server::start(vec![redirect(), redirect()]);
    let (ctx, clock, deadline) = ctx();
    let source = Provider::default();
    let sleeper = Immediate::default();
    let result = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &operation(Method::GET, redirect::Retry::Repeatable),
        Auth::Bearer(&PublicSource(&source)),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await;
    assert!(matches!(
        result,
        Err(Failure {
            error: Error::Redirect(_),
            ..
        })
    ));
    assert_eq!(server.requests(), 2);
    assert_eq!(sleeper.0.load(Ordering::SeqCst), 1);
    assert_eq!(other.requests(), 0);
}

#[tokio::test]
async fn every_repeatable_get_redirect_refusal_retries_the_original_endpoint() {
    for refusal in [
        "scheme", "limit", "cycle", "fragment", "userinfo", "invalid",
    ] {
        let server = Server::start_with(|address| {
            let targets = match refusal {
                "scheme" => vec![format!("http://{address}/unsafe")],
                "limit" => (0..10).map(|hop| format!("/hop-{hop}")).collect(),
                "cycle" => vec!["/".into()],
                "fragment" => vec!["/unsafe#fragment".into()],
                "userinfo" => vec![format!("https://user@{address}/unsafe")],
                _ => vec!["/bad%zz".into()],
            };
            targets
                .into_iter()
                .map(|target| response("302 Found", &[("Location", &target)]))
                .chain([response("200 OK", &[])])
                .collect()
        });
        let (ctx, clock, deadline) = ctx();
        let sleeper = Immediate::default();
        let result = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &operation(Method::GET, redirect::Retry::Repeatable),
            Auth::None,
            &request(&server.origin),
            &sleeper,
            &mut || 0
        )
        .await;
        assert!(result.is_ok_and(|reply| reply.status == 200), "{refusal}");
        assert_eq!(server.requests(), if refusal == "limit" { 11 } else { 2 });
        assert!(server.heads().last().unwrap().starts_with(b"GET / "));
        assert_eq!(sleeper.0.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn guard_redirect_is_terminal() {
    let mut outcomes = Vec::new();
    for (guard, catalogue_guard) in [(Some("test.guard"), false), (None, true)] {
        for report in [false, true] {
            let server = Server::start(vec![
                response("302 Found", &[("Location", "/clean-target")]),
                response("200 OK", &[]),
            ]);
            let (ctx, clock, deadline) = ctx();
            let source = Provider::default();
            let sleeper = Immediate::default();
            let result = super::super::run(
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
                &Operation {
                    guard,
                    report_redirect: report,
                    ..operation(Method::GET, redirect::Retry::Repeatable)
                },
                Auth::Bearer(&PublicSource(&source)),
                &request(&server.origin),
                RouteInputs {
                    descriptor: Some(("test.guard", "")),
                    catalogue_guard,
                    ..RouteInputs::default()
                },
            )
            .await;
            let expected = if report {
                result.is_ok_and(|reply| reply.status == 302 && reply.clean_receipt().is_none())
            } else {
                matches!(
                    result,
                    Err(Failure {
                        error: Error::Redirect(_),
                        ..
                    })
                )
            };
            outcomes.push((
                expected,
                server.requests(),
                sleeper.0.load(Ordering::SeqCst),
            ));
        }
    }
    assert_eq!(outcomes, [(true, 1, 0); 4]);
}

#[tokio::test]
async fn terminal_redirect_option_stops_malformed_307_before_resending() {
    assert!(
        !crate::wire::product::options::Options::with_sources(
            &crate::wire::product::guard::SourceSet::default()
        )
        .terminal_redirect
    );
    for (terminal_redirect, expected) in [(false, (200, 2, 1)), (true, (307, 1, 0))] {
        let server = Server::start(vec![
            response(
                "307 Temporary Redirect",
                &[("Location", "/unsafe#fragment")],
            ),
            response("200 OK", &[]),
        ]);
        let (ctx, clock, deadline) = ctx();
        let sleeper = Immediate::default();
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
            &Operation {
                report_redirect: true,
                no_redirect: true,
                ..operation(Method::GET, redirect::Retry::Repeatable)
            },
            Auth::None,
            &request(&server.origin),
            RouteInputs {
                terminal_redirect,
                ..RouteInputs::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            (
                reply.status.as_u16(),
                server.requests(),
                sleeper.0.load(Ordering::SeqCst)
            ),
            expected
        );
        assert_eq!(reply.terminal_guard_redirect, terminal_redirect);
    }
}
