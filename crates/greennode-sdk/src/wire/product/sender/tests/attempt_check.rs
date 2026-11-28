use super::*;
use crate::wire::product::options::AttemptCheck;

struct Signin;
impl BearerSource for Signin {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            Ok(BearerToken {
                token: Token::new(Secret::new("toy-first"), None),
                obtained_at: None,
                signin_credentials: Some(std::sync::Arc::new(SentCredentials::for_test(vec![
                    Secret::new("toy-signin"),
                ]))),
            })
        })
    }
    fn rejected<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn refuse_if(
    secret: &'static str,
) -> impl Fn(&SentCredentials) -> Option<Box<crate::Error>> + Sync {
    move |credentials| {
        credentials
            .values()
            .iter()
            .any(|value| value.expose_secret() == secret)
            .then(|| Box::new(crate::Error::new(crate::ErrorClass::Api)))
    }
}

fn write(check: AttemptCheck<'_>) -> Operation<'_> {
    Operation {
        attempt_check: Some(check),
        class: redirect::Classification::Write,
        no_redirect: true,
        ..operation(Method::POST, redirect::Retry::Repeatable)
    }
}

#[tokio::test]
async fn known_route_reflection_refuses_before_signin() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let source = Provider {
        empty: true,
        ..Provider::default()
    };
    let configured = SentCredentials::for_test(vec![Secret::new("jkl")]);
    let failure = super::super::run(
        Runtime {
            configured_credentials: Some(&configured),
            client: &client(&server),
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &Immediate::default(),
            jitter: &mut || 0,
        },
        &Operation {
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        },
        Auth::Bearer(&PublicSource(&source)),
        &request(&format!("{}/pre6A6B6Cpost", server.origin)),
        RouteInputs {
            path: &["pre6A6B6Cpost"],
            ..RouteInputs::default()
        },
    )
    .await
    .err()
    .unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(matches!(failure.error, Error::InvalidRequest));
    assert_eq!(failure.dispatch, crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn first_attempt_compares_the_sign_in_credentials() {
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let check = refuse_if("toy-signin");
    let failure = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &write(AttemptCheck(&check)),
        Auth::Bearer(&Signin),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(failure.error, Error::Provider(_)));
    assert_eq!(failure.dispatch, crate::WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn bearer_refreshed_after_a_401_is_compared_without_the_401_status() {
    let server = Server::start(vec![
        response("401 Unauthorized", &[]),
        response("200 OK", &[]),
    ]);
    let (ctx, clock, deadline) = ctx();
    let sleeper = Immediate::default();
    let source = Provider::default();
    let check = refuse_if("Bearer toy-next");
    let failure = run!(
        &client(&server),
        &ctx,
        &clock,
        deadline,
        &write(AttemptCheck(&check)),
        Auth::Bearer(&PublicSource(&source)),
        &request(&server.origin),
        &sleeper,
        &mut || 0
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(failure.error, Error::Provider(_)));
    assert_eq!(failure.status, None);
    assert_eq!(failure.dispatch, crate::WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn guard_reflection_on_401_rejects_and_evicts_without_resending() {
    struct Aged {
        age: i64,
        rejection: Mutex<Option<bool>>,
        acquisitions: AtomicUsize,
    }
    impl BearerSource for Aged {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<BearerToken, crate::Error>> + Send + 'a>> {
            self.acquisitions.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(Ok(BearerToken {
                token: Token::new(Secret::new("toy-session-token"), None),
                obtained_at: Some(unauthorized::ObtainedAt::Disk(
                    OffsetDateTime::UNIX_EPOCH - time::Duration::seconds(self.age),
                )),
                signin_credentials: None,
            })))
        }
        fn rejected<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
            evict: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            *self.rejection.lock().unwrap() = Some(evict);
            Box::pin(std::future::ready(Ok(())))
        }
    }
    fn refuse(
        _: &'static str,
        _: http::StatusCode,
        _: &[u8],
        _: &SentCredentials,
        _: &SentCredentials,
        _: crate::wire::product::response::Screen,
        _: &crate::wire::product::response::ScanBudget,
    ) -> Option<Box<crate::Error>> {
        Some(Box::new(crate::Error::new(crate::ErrorClass::Api)))
    }
    for (callback, age, evict) in [
        (false, 29, false),
        (false, 30, true),
        (true, 29, false),
        (true, 30, true),
    ] {
        let body = br#"{"reason":"toy-session-token"}"#;
        let server = Server::start(vec![Response::Http {
            status: "401 Unauthorized".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }]);
        let source = Aged {
            age,
            rejection: Mutex::new(None),
            acquisitions: AtomicUsize::new(0),
        };
        let (ctx, clock, deadline) = ctx();
        let result = run!(
            &client(&server),
            &ctx,
            &clock,
            deadline,
            &Operation {
                guard: (!callback).then_some("test.guard"),
                response_guard: callback.then_some(("test.guard", refuse as ResponseGuard)),
                ..operation(Method::GET, redirect::Retry::Repeatable)
            },
            Auth::Bearer(&source),
            &request(&server.origin),
            &Immediate::default(),
            &mut || 0
        )
        .await;
        let failure = result.err().unwrap();
        assert_eq!(*source.rejection.lock().unwrap(), Some(evict));
        assert_eq!(source.acquisitions.load(Ordering::SeqCst), 1);
        assert_eq!(
            failure.status,
            callback.then_some(http::StatusCode::UNAUTHORIZED)
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn capped_guard_and_outbound_body_allow_a_loopback_write() {
    use crate::wire::product::{
        evidence::Evidence,
        response::{
            Screen,
            work_tests::{CAP, bulk, credential_limit_fixture},
        },
    };
    let credentials = credential_limit_fixture();
    let body = format!("{{\"payload\":\"{}\"}}", bulk(CAP - 14, true));
    let mut guard = Evidence::from_credentials(&credentials);
    assert_eq!(guard.go_peer_body_screen(body.as_bytes()), Screen::Clean);
    assert!(guard.keep_guard_for_test("test.guard", body.as_bytes()));
    guard
        .keep_decoded_operands("test.guard", &bulk(CAP, false))
        .unwrap();
    guard.keep_cached_check(CAP, move |creds, budget| {
        let matcher = crate::wire::product::response::BodyMatcher::shared(creds, budget);
        matcher
            .reflects(bulk(CAP, false).as_bytes(), false)
            .then(|| Box::new(crate::Error::new(crate::ErrorClass::Api)))
    });
    let price = crate::wire::product::guard::Guarded::price(&mut guard, 10.0, 20.0).unwrap();
    assert!(price.recheck(&guard).is_ok());
    assert!(guard.recheck_read_proofs().is_ok());

    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let check = |_: &SentCredentials| guard.recheck_read_proofs().err();
    let mut outgoing = request(&format!("{}/ordinary?view=public", server.origin));
    outgoing
        .headers
        .insert("x-note", http::HeaderValue::from_static("public heading"));
    outgoing.body = bytes::Bytes::from(body);
    let result = super::super::run(
        Runtime {
            configured_credentials: Some(&credentials),
            client: &client(&server),
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &Immediate::default(),
            jitter: &mut || 0,
        },
        &write(AttemptCheck(&check)),
        Auth::None,
        &outgoing,
        RouteInputs {
            path: &["ordinary"],
            query: &[("view", "public")],
            ..Default::default()
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
    assert_eq!(server.bodies()[0].len(), CAP);
}

#[tokio::test]
async fn capped_password_body_uses_the_same_index_for_both_views() {
    use crate::wire::product::{
        evidence::Evidence,
        options::PasswordSlot,
        response::work_tests::{CAP, bulk},
    };
    let password = Secret::new("local-password");
    let mut evidence = Evidence::new();
    evidence.add_secret(&Secret::new("unrelated-transport"));
    evidence.add_operation_password(&password);
    let server = Server::start(vec![response("200 OK", &[])]);
    let (ctx, clock, deadline) = ctx();
    let mut outgoing = request(&server.origin);
    let pieces = [
        "{\"password\":\"",
        password.expose_secret(),
        "\",\"payload\":\"",
        "\"}",
    ];
    let fill = bulk(
        CAP - pieces.iter().map(|piece| piece.len()).sum::<usize>(),
        true,
    );
    outgoing.body = format!(
        "{}{}{}{}{}",
        pieces[0], pieces[1], pieces[2], fill, pieces[3]
    )
    .into();
    let result = super::super::run(
        Runtime {
            configured_credentials: Some(evidence.credentials()),
            client: &client(&server),
            ctx: &ctx,
            clock: &clock,
            deadline,
            sleeper: &Immediate::default(),
            jitter: &mut || 0,
        },
        &Operation {
            class: redirect::Classification::Write,
            ..operation(Method::POST, redirect::Retry::Once)
        },
        Auth::None,
        &outgoing,
        RouteInputs {
            password_slot: Some(PasswordSlot::IamUser(&password)),
            ..Default::default()
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
    assert_eq!(server.bodies()[0].len(), CAP);
}
