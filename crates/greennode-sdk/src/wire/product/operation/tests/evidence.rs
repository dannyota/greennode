mod classified;
mod classified_refusals;
mod classified_strips;
mod unicode_suffix;

use super::*;
use crate::wire::product::{guard::SourceSet, options::PathIds};
use crate::{ErrorClass, Failure, Secret, WriteDispatch};
use serde_json::{Value, json};

#[test]
fn numeric_json_screening_detects_encoded_credentials_without_refusing_zero() {
    let credentials = sender::SentCredentials::for_test(vec![Secret::new("abc")]);
    assert!(
        !Evidence::from_credentials(&credentials)
            .peer_body_screen(br#"{"n":616263}"#)
            .is_clean()
    );
    let ordinary = sender::SentCredentials::for_test(vec![Secret::new("toy30token")]);
    assert!(
        Evidence::from_credentials(&ordinary)
            .peer_body_screen(br#"{"n":0}"#)
            .is_clean()
    );
}

#[derive(Default, serde::Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub(super) struct Json(Value);

impl std::fmt::Debug for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Json([redacted])")
    }
}

impl Output for Json {
    const SCHEMA: Shape<'static> = Shape::Any;
}

#[tokio::test]
async fn ordinary_operation_refuses_reflected_wire_before_decode() {
    let server = Server::start(vec![response(
        "200 OK",
        br#"{"projectId":"pre6A6B6Cpost"}"#,
    )]);
    let empty = SourceSet::default();
    let result = call_evidence(
        &server,
        &declaration(),
        &Options::with_sources(&empty),
        "one",
        "jkl",
        &mut Evidence::new(),
    )
    .await;
    assert_eq!(server.requests(), 1);
    assert!(result.is_err());
}

#[tokio::test]
async fn fallback_api_code_cannot_reflect_the_bearer() {
    let server = Server::start(vec![response("403 Forbidden", br#"{"message":"denied"}"#)]);
    let empty = SourceSet::default();
    let failure = call_evidence(
        &server,
        &declaration(),
        &Options::with_sources(&empty),
        "one",
        "Forbidden",
        &mut Evidence::new(),
    )
    .await
    .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert!(api.code().is_empty());
    assert_eq!(api.message(), "denied");
}

#[tokio::test]
async fn body_screens_bearer_spanning_key_and_delimiter() {
    let server = Server::start(vec![
        response("200 OK", br#"{"TAIL":"public"}"#),
        response("200 OK", br#"{"other":"public"}"#),
    ]);
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let token = "tail\":";
    let reflected = call_evidence(&server, &op, &options, "one", token, &mut evidence).await;
    let clean = call_evidence(&server, &op, &options, "one", token, &mut evidence).await;
    assert_eq!(server.requests(), 2);
    assert!(reflected.is_err());
    assert!(clean.is_ok());
}

#[tokio::test]
async fn body_screens_bearer_in_raw_escape_spelling() {
    let body = format!(r#"{{"name":"{}u005A"}}"#, char::from(92));
    let server = Server::start(vec![
        response("200 OK", body.as_bytes()),
        response("200 OK", br#"{"name":"Z"}"#),
    ]);
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let reflected = call_evidence(&server, &op, &options, "one", "u005a", &mut evidence).await;
    let clean = call_evidence(&server, &op, &options, "one", "u005a", &mut evidence).await;
    assert_eq!(server.requests(), 2);
    assert!(reflected.is_err());
    assert!(clean.is_ok());
}

#[tokio::test]
async fn body_screens_short_encodings_under_identifier_keys() {
    let bodies = [
        br#"{"projectId":"pre6A6B6Cpost"}"#.as_slice(),
        br#"{"project_uuid":"pre6A6B6Cpost"}"#,
        br#"{"ids":[["pre6A6B6Cpost"]]}"#,
        br#"{"UUID":"pre6A6B6Cpost"}"#,
        br#"{"paid":"pre6A6B6Cpost","valid":"pre6A6B6Cpost"}"#,
    ];
    let server = Server::start(bodies.map(|body| response("200 OK", body)).into());
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let mut refused = Vec::new();
    for _ in bodies {
        refused.push(
            call_evidence(&server, &op, &options, "one", "jkl", &mut evidence)
                .await
                .is_err(),
        );
    }
    assert_eq!(server.requests(), bodies.len());
    assert_eq!(refused, [true, true, true, true, false]);
}

#[tokio::test]
async fn body_does_not_render_ignored_numbers() {
    let body = br#"{"ignored":1e6}"#;
    let server = Server::start(vec![response("200 OK", body), response("200 OK", body)]);
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    op.no_output = true;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut outcomes = Vec::new();
    for token in ["e+06", "1000000"] {
        outcomes.push(
            call_evidence(&server, &op, &options, "one", token, &mut Evidence::new())
                .await
                .is_ok(),
        );
    }
    assert_eq!(server.requests(), 2);
    assert_eq!(outcomes, [true, true]);
}

#[tokio::test]
async fn retained_identifier_is_rescreened_after_later_bearer() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"projectId":"pre6A6B6Cpost","valid":"pre6A6B6Cpost"}"#,
        ),
        response("403 Forbidden", b"{}"),
    ]);
    let mut op = declaration();
    op.reflection = Reflection::Redact;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let (_, retained) = call_evidence(&server, &op, &options, "one", "toy-first", &mut evidence)
        .await
        .unwrap();
    assert!(!evidence.output_reflects(&retained.0));
    let failed = call_evidence(&server, &op, &options, "one", "jkl", &mut evidence)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    let failure = evidence.with_partial(failed, retained.0, WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial() == Some(&json!({"projectId":"<redacted>","valid":"pre6A6B6Cpost"})));
}

enum EvidenceSource {
    Token(&'static str),
    FailedSignin,
}

impl sender::BearerSource for EvidenceSource {
    fn token<'a>(
        &'a self,
        _: &'a crate::RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<sender::BearerToken, crate::Error>> + Send + 'a>> {
        Box::pin(async move {
            let Self::Token(token) = self else {
                return Err(crate::Error::new(ErrorClass::Auth));
            };
            let signin = sender::SentCredentials::for_test(vec![Secret::new("toy-signin")]);
            Ok(sender::BearerToken {
                token: crate::Token::new(Secret::new(*token), None),
                obtained_at: None,
                signin_credentials: crate::wire::product::evidence::SigninManifest::new(&signin),
            })
        })
    }

    fn rejected<'a>(
        &'a self,
        _: &'a crate::RequestContext,
        _: &'a Secret,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[allow(clippy::result_large_err)]
pub(super) async fn call_evidence(
    server: &Server,
    op: &Operation,
    options: &Options<'_>,
    path: &str,
    token: &'static str,
    evidence: &mut Evidence,
) -> Result<(StatusCode, Json), Failure<Json>> {
    call_evidence_with(
        server,
        op,
        options,
        path,
        &[],
        EvidenceSource::Token(token),
        evidence,
    )
    .await
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
async fn call_evidence_with(
    server: &Server,
    op: &Operation,
    options: &Options<'_>,
    path: &str,
    query: &[(&str, &str)],
    source: EvidenceSource,
    evidence: &mut Evidence,
) -> Result<(StatusCode, Json), Failure<Json>> {
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let configured = sender::SentCredentials::for_test(vec![Secret::new("toy-configured")]);
    execute_with_evidence(
        sender::Runtime {
            configured_credentials: Some(&configured),
            client: &clients,
            ctx: &ctx,
            clock: &clock,
            deadline: clock.monotonic_now() + Duration::from_secs(5),
            sleeper: &Immediate,
            discovery: None,
            jitter: &mut || 0,
        },
        &base,
        op,
        options,
        &[path],
        query,
        &source,
        bytes::Bytes::new(),
        evidence,
    )
    .await
}

#[tokio::test]
async fn evidence_accumulates_across_success_and_send_failure() {
    let server = Server::start(vec![
        response("200 OK", br#"{"id":"one"}"#),
        response("200 OK", &[b'x'; 101]),
    ]);
    let mut evidence = Evidence::new();
    let op = declaration();
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    assert!(
        call_evidence(&server, &op, &options, "one", "toy-first", &mut evidence)
            .await
            .is_ok()
    );
    assert!(evidence.output_reflects(&json!("toy-first")));
    assert!(evidence.output_reflects(&json!("toy-signin")));
    assert!(evidence.output_reflects(&json!("toy-configured")));
    assert!(
        call_evidence(&server, &op, &options, "one", "toy-second", &mut evidence)
            .await
            .is_err()
    );
    assert!(evidence.output_reflects(&json!("toy-first")));
    assert!(evidence.output_reflects(&json!("toy-second")));
    assert!(!evidence.output_reflects(&json!("public")));
}

#[tokio::test]
async fn later_call_rejects_a_reflected_service_secret() {
    let body = br#"{"id":"issued-pw"}"#;
    let server = Server::start(vec![response("200 OK", body), response("200 OK", body)]);
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let (_, output) = call_evidence(&server, &op, &options, "one", "toy-first", &mut evidence)
        .await
        .unwrap();
    evidence.add_secret(&Secret::new(output.0["id"].as_str().unwrap()));
    let failure = call_evidence(&server, &op, &options, "one", "toy-second", &mut evidence)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert!(failure.partial().is_none());
}

#[tokio::test]
async fn settlement_failure_preserves_sanitized_decoded_output_and_dispatch() {
    let server = Server::start(vec![
        response(
            "200 OK",
            br#"{"id":"one","secret":"issued-pw","count":1e6,"echo":"toy-second"}"#,
        ),
        response("403 Forbidden", br#"{"secret":"never-output"}"#),
    ]);
    let write = Operation {
        method: Method::POST,
        class: redirect::Classification::Write,
        ..declaration()
    };
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let (_, output) = call_evidence(&server, &write, &options, "one", "toy-first", &mut evidence)
        .await
        .unwrap();
    evidence.add_secret(&Secret::new(output.0["secret"].as_str().unwrap()));
    evidence.add_secret(&Secret::new("1000000"));
    let failure = call_evidence(
        &server,
        &declaration(),
        &options,
        "one",
        "toy-second",
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(failure.partial().is_none());
    let failure = evidence.with_partial(failure, output.0, WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::PermissionDenied);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    let partial = failure.partial().unwrap();
    assert!(!evidence.output_reflects(partial));
    assert!(
        partial
            == &json!({
                "id": "one",
                "secret": "<redacted>",
                "count": "<redacted>",
                "echo": "<redacted>"
            })
    );
}

#[tokio::test]
async fn fixed_header_is_sent_and_invalid_declarations_are_refused() {
    let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
    let mut evidence = Evidence::new();
    let op = declaration();
    let empty = SourceSet::default();
    let options = Options {
        headers: &[
            ("user-type", "IAM_USER"),
            ("region", "r-1"),
            ("region_id", "r-1"),
        ],
        ..Options::with_sources(&empty)
    };
    assert!(
        call_evidence(&server, &op, &options, "one", "toy-token", &mut evidence)
            .await
            .is_ok()
    );
    let head = crate::go_text::go_lower(&String::from_utf8_lossy(&server.heads()[0]));
    assert!(head.contains("user-type: iam_user"));
    assert!(head.contains("region: r-1"));
    assert!(head.contains("region_id: r-1"));
    const INVALID: &[&[(&str, &str)]] = &[
        &[("authorization", "v")],
        &[("region", "a b")],
        &[("region_id", "")],
        &[(
            "region",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )],
        &[("user-type", "a\nb")],
        &[("user-type", "a"), ("user-type", "b")],
    ];
    for headers in INVALID {
        let options = Options {
            headers,
            ..Options::with_sources(&empty)
        };
        let failure = call_evidence(&server, &op, &options, "one", "toy-token", &mut evidence)
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    }
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn fixed_header_cannot_echo_any_known_secret() {
    let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
    let mut evidence = Evidence::new();
    evidence.add_secret(&Secret::new("toy-issued"));
    let op = declaration();
    let empty = SourceSet::default();
    const REFLECTED: &[&[(&str, &str)]] = &[
        &[("user-type", "toy-token")],
        &[("user-type", "toy-signin")],
        &[("user-type", "toy-configured")],
        &[("user-type", "copy-toy-issued-suffix")],
    ];
    for headers in REFLECTED {
        let options = Options {
            headers,
            ..Options::with_sources(&empty)
        };
        assert!(
            call_evidence(&server, &op, &options, "one", "toy-token", &mut evidence)
                .await
                .is_err()
        );
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn underscore_path_rule_is_opt_in_and_accepts_only_database_id_characters() {
    let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
    let mut evidence = Evidence::new();
    let op = declaration();
    let empty = SourceSet::default();
    let mut options = Options::with_sources(&empty);
    let failure = call_evidence(&server, &op, &options, "db_1-x", "toy-token", &mut evidence)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    options.path_ids = PathIds::WithUnderscore;
    for bad in ["", "a.b", "a/b", "a b", "a%2fb", "a?b", "caf\u{e9}"] {
        let failure = call_evidence(&server, &op, &options, bad, "toy-token", &mut evidence)
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    }
    assert!(
        call_evidence(&server, &op, &options, "db_1-x", "toy-token", &mut evidence)
            .await
            .is_ok()
    );
    assert_eq!(server.requests(), 1);
    assert!(server.heads()[0].starts_with(b"GET /items/db_1-x "));
}

#[tokio::test]
async fn failed_signin_withholds_partial_even_after_later_success() {
    let server = Server::start(vec![
        response("200 OK", br#"{"id":"one","untracked":"toy-otp"}"#),
        response("200 OK", br#"{"id":"two"}"#),
    ]);
    let write = Operation {
        method: Method::POST,
        class: redirect::Classification::Write,
        ..declaration()
    };
    let read = declaration();
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    let (_, output) = call_evidence(&server, &write, &options, "one", "toy-first", &mut evidence)
        .await
        .unwrap();
    let failure = call_evidence_with(
        &server,
        &read,
        &options,
        "two",
        &[],
        EvidenceSource::FailedSignin,
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(!evidence.can_retain_partial());
    assert!(
        call_evidence(&server, &read, &options, "two", "toy-second", &mut evidence)
            .await
            .is_ok()
    );
    assert!(!evidence.can_retain_partial());
    let failure = evidence.with_partial(failure, output.0, WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Auth);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn route_inputs_cannot_reflect_prior_bearers_or_service_secrets() {
    let server = Server::start(vec![
        response("200 OK", br#"{"id":"one"}"#),
        response("200 OK", br#"{"id":"two"}"#),
        response("200 OK", br#"{"id":"three"}"#),
        response("200 OK", br#"{"id":"four"}"#),
    ]);
    let op = declaration();
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    assert!(
        call_evidence(&server, &op, &options, "one", "toy-first", &mut evidence)
            .await
            .is_ok()
    );
    evidence.add_secret(&Secret::new("toy issued"));
    let prior_bearer = call_evidence(
        &server,
        &op,
        &options,
        "toy-first",
        "toy-second",
        &mut evidence,
    )
    .await;
    let query_secret = call_evidence_with(
        &server,
        &op,
        &options,
        "two",
        &[("name", "copy toy issued")],
        EvidenceSource::Token("toy-second"),
        &mut evidence,
    )
    .await;
    assert!(prior_bearer.is_err());
    assert!(query_secret.is_err());
    assert_eq!(server.requests(), 1);
    evidence.add_secret(&Secret::new("items"));
    let public = call_evidence_with(
        &server,
        &op,
        &options,
        "two",
        &[("items", "public")],
        EvidenceSource::Token("toy-second"),
        &mut evidence,
    )
    .await;
    assert!(public.is_ok());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn key_routes_send_only_the_cdn_key_and_record_reflection() {
    let server = Server::start(vec![response("401 Unauthorized", b"{}")]);
    let key = Secret::new("toy-cdn-key");
    let mut evidence = Evidence::new();
    let reply = raw_route(&server, RouteAuth::CdnKey(Some(&key)), &mut evidence)
        .await
        .unwrap();
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(evidence.output_reflects(&json!("toy-cdn-key")));
    assert!(
        evidence
            .credentials()
            .values()
            .iter()
            .any(|secret| secret.expose_secret() == "Bearer toy-cdn-key")
    );
    let heads = server.heads();
    let req = String::from_utf8_lossy(&heads[0]);
    assert!(crate::go_text::go_lower(&req).contains("authorization: bearer toy-cdn-key"));
    assert!(!req.contains("toy-configured"));
}

#[tokio::test]
async fn public_routes_send_no_credentials() {
    let server = Server::start(vec![response("200 OK", b"<html></html>")]);
    let reply = raw_route(&server, RouteAuth::PublicHtml, &mut Evidence::new())
        .await
        .unwrap();
    assert_eq!(reply.clean_receipt().unwrap().body(), b"<html></html>");
    let heads = server.heads();
    let req = crate::go_text::go_lower(&String::from_utf8_lossy(&heads[0]));
    assert!(req.contains("accept: text/html"));
    assert!(!req.contains("authorization:"));
    assert!(!req.contains("toy-configured"));
}

#[tokio::test]
async fn missing_cdn_key_refuses_before_send() {
    let server = Server::start(vec![]);
    let result = raw_route(&server, RouteAuth::CdnKey(None), &mut Evidence::new()).await;
    assert_eq!(
        result.err().unwrap().error().class(),
        ErrorClass::NoCredentials
    );
}

#[allow(clippy::result_large_err)]
async fn raw_route(
    server: &Server,
    auth: RouteAuth<'_>,
    evidence: &mut Evidence,
) -> Result<sender::Response, Failure<()>> {
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let configured = sender::SentCredentials::for_test(vec![Secret::new("toy-configured")]);
    let mut op = declaration();
    op.template = "route";
    execute_raw(
        sender::Runtime {
            configured_credentials: Some(&configured),
            client: &clients,
            ctx: &ctx,
            clock: &clock,
            deadline: clock.monotonic_now() + Duration::from_secs(5),
            sleeper: &Immediate,
            discovery: None,
            jitter: &mut || 0,
        },
        &base,
        &op,
        &Options::with_sources(&SourceSet::default()),
        &[],
        &[],
        auth,
        bytes::Bytes::new(),
        evidence,
    )
    .await
}

#[tokio::test]
async fn product_sender_records_bearer_before_a_dropped_exchange() {
    let (sent, received) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![Response::StallBeforeHead(sent)]);
    let op = declaration();
    let empty = SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut evidence = Evidence::new();
    crate::RequestContext::with_response_screening(async {
        tokio::select! {
            signal = received => signal.unwrap(),
            _ = call_evidence(&server, &op, &options, "one", "toy-inflight-token", &mut evidence) => panic!("exchange should still be pending"),
        }
        assert!(crate::RequestContext::response_bytes_reflect(b"toy-inflight-token"));
        assert!(crate::wire::product::exit::recorded_exactly("Bearer toy-inflight-token"));
    }).await;
    assert_eq!(server.requests(), 1);
}

mod guard_budget;

#[cfg(test)]
mod sources {
    use super::*;
    use crate::wire::product::{
        exit,
        guard::{Guarded, ReceiptClass, SourceSet, receipt_test_counts::DECLARED_ATTEMPTS},
        options::{AttemptCheck, DispatchObservation},
    };
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct Refresh(AtomicUsize);

    impl sender::BearerSource for Refresh {
        fn token<'a>(
            &'a self,
            ctx: &'a crate::RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<sender::BearerToken, crate::Error>> + Send + 'a>>
        {
            let token = if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                "toy-first"
            } else {
                "toy-late"
            };
            Box::pin(async move { EvidenceSource::Token(token).token(ctx).await })
        }

        fn rejected<'a>(
            &'a self,
            _: &'a crate::RequestContext,
            _: &'a Secret,
            _: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct Peer {
        server: Server,
        clients: sender::Clients,
        clock: TestClock,
        ctx: crate::RequestContext,
        base: crate::endpoint::Base,
    }

    impl Peer {
        fn new(responses: Vec<Response>) -> Self {
            let server = Server::start(responses);
            let trust = || Trust::test(server.root_der.clone());
            let clients = sender::Clients {
                pooled: PooledClient::new(HeadLimit::Api, trust()).unwrap(),
                one_send: OneSendClient::new(HeadLimit::Api, trust()).unwrap(),
            };
            Self {
                base: crate::endpoint::Base::parse(&server.origin).unwrap(),
                server,
                clients,
                clock: TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
                ctx: crate::RequestContext::new().0,
            }
        }

        fn runtime<'a>(
            &'a self,
            jitter: &'a mut (dyn FnMut() -> u64 + Send),
        ) -> sender::Runtime<'a> {
            sender::Runtime {
                configured_credentials: None,
                client: &self.clients,
                clock: &self.clock,
                ctx: &self.ctx,
                deadline: self.clock.monotonic_now() + Duration::from_secs(5),
                sleeper: &Immediate,
                discovery: None,
                jitter,
            }
        }

        #[allow(clippy::result_large_err)]
        async fn raw(
            &self,
            op: &Operation,
            options: &Options<'_>,
            id: &str,
            source: &dyn sender::BearerSource,
            evidence: &mut Evidence,
        ) -> Result<sender::Response, Failure<()>> {
            execute_raw(
                self.runtime(&mut || 0),
                &self.base,
                op,
                options,
                &[id],
                &[],
                RouteAuth::Bearer(source),
                bytes::Bytes::new(),
                evidence,
            )
            .await
        }

        async fn proof(&self, evidence: &mut Evidence) -> Guarded<String> {
            let reply = self
                .raw(
                    &GuardOperation::new(declaration()),
                    &Options::with_sources(&SourceSet::default()),
                    "source",
                    &EvidenceSource::Token("toy-first"),
                    evidence,
                )
                .await
                .unwrap();
            let id = reply
                .decode_projection(|body| {
                    let decoded: Example = serde_json::from_slice(body).unwrap();
                    Ok(decoded.id)
                })
                .unwrap();
            reply
                .clean_receipt()
                .unwrap()
                .guard_source(id, ReceiptClass::Ordinary, evidence)
                .unwrap()
        }
    }

    fn dependent(write: bool) -> Operation {
        let mut op = declaration();
        op.retry = redirect::Retry::Repeatable;
        op.allow_recovery = true;
        if write {
            op.method = Method::POST;
            op.class = redirect::Classification::Write;
        }
        op
    }

    fn outcome(result: Result<sender::Response, Failure<()>>) -> (bool, Option<WriteDispatch>) {
        match result {
            Ok(reply) => (reply.status == StatusCode::OK, None),
            Err(failure) => (
                failure.error().detail::<RefusedGuard>().is_some(),
                Some(failure.write_dispatch()),
            ),
        }
    }

    #[tokio::test]
    async fn declared_sources_recheck_before_every_attempt() {
        let mut outcomes = Vec::new();
        let mut expected = Vec::new();
        for write in [false, true] {
            let op = dependent(write);
            let before = if write {
                WriteDispatch::NotSent
            } else {
                WriteDispatch::NotAWrite
            };
            let after = if write {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotAWrite
            };
            let clean = response("200 OK", br#"{"id":"selected"}"#);
            let late = || response("200 OK", br#"{"id":"selected","note":"toy-late"}"#);
            let peer = Peer::new(vec![
                clean,
                late(),
                response("200 OK", b"{}"),
                response("200 OK", b"{}"),
                response("200 OK", b"{}"),
            ]);
            let mut evidence = Evidence::new();
            let clean = peer.proof(&mut evidence).await;
            let dirty = peer.proof(&mut evidence).await;
            let empty = SourceSet::default();
            let callback_calls = AtomicUsize::new(0);
            let check = |_: &sender::SentCredentials| {
                callback_calls.fetch_add(1, Ordering::Relaxed);
                None
            };
            let observed = Mutex::new(Vec::new());
            let observe =
                |_: &sender::SentCredentials, status| observed.lock().unwrap().push(status);
            for (sources, wanted, count, calls) in [
                (dirty.sources().unwrap(), (true, Some(before)), 2, 0),
                (clean.sources().unwrap(), (true, None), 3, 1),
                (&empty, (true, None), 4, 2),
            ] {
                let result = peer
                    .raw(
                        &op,
                        &Options {
                            attempt_check: Some(AttemptCheck(&check)),
                            dispatch_observer: Some(DispatchObservation(&observe)),
                            ..Options::with_sources(sources)
                        },
                        "selected",
                        &EvidenceSource::Token("toy-late"),
                        &mut evidence,
                    )
                    .await;
                let observed = observed.lock().unwrap();
                if calls == 0 {
                    assert!(observed.is_empty());
                }
                outcomes.push((
                    outcome(result),
                    peer.server.requests(),
                    callback_calls.load(Ordering::Relaxed),
                    observed.iter().filter(|status| status.is_some()).count(),
                ));
                expected.push((wanted, count, calls, calls));
            }

            let peer = Peer::new(vec![
                late(),
                response("429 Too Many Requests", b"{}"),
                response("401 Unauthorized", b"{}"),
                response("200 OK", b"{}"),
            ]);
            let mut evidence = Evidence::new();
            let used = peer.proof(&mut evidence).await;
            let source = Refresh(AtomicUsize::new(0));
            DECLARED_ATTEMPTS.set(0);
            let retry_checks = Mutex::new(Vec::new());
            let check = |_: &sender::SentCredentials| {
                retry_checks.lock().unwrap().push(DECLARED_ATTEMPTS.get());
                None
            };
            let observed = Mutex::new(Vec::new());
            let observe =
                |_: &sender::SentCredentials, status| observed.lock().unwrap().push(status);
            let result = peer
                .raw(
                    &op,
                    &Options {
                        attempt_check: Some(AttemptCheck(&check)),
                        dispatch_observer: Some(DispatchObservation(&observe)),
                        ..Options::with_sources(used.sources().unwrap())
                    },
                    "selected",
                    &source,
                    &mut evidence,
                )
                .await;
            outcomes.push((
                outcome(result),
                peer.server.requests(),
                retry_checks.lock().unwrap().len(),
                observed
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|status| status.is_some())
                    .count(),
            ));
            expected.push(((true, Some(after)), 3, 2, 2));
            assert_eq!(
                observed.lock().unwrap().last(),
                Some(&Some(StatusCode::UNAUTHORIZED))
            );
            assert_eq!(source.0.load(Ordering::Relaxed), 2);
            assert_eq!(*retry_checks.lock().unwrap(), [1, 2]);
            assert_eq!(DECLARED_ATTEMPTS.get(), 3);
        }
        assert_eq!(outcomes, expected);
    }

    #[tokio::test]
    async fn declared_sources_cannot_handoff_a_stale_attempt() {
        let peer = Peer::new(vec![
            response("200 OK", br#"{"id":"selected"}"#),
            response("200 OK", b"{}"),
        ]);
        let mut evidence = Evidence::new();
        let used = peer.proof(&mut evidence).await;
        let check = |credentials: &sender::SentCredentials| {
            let mut next = credentials.clone();
            next.record(&Secret::new("toy-concurrent-admission"));
            exit::current_index().unwrap().admit(&next, false).unwrap();
            None
        };
        let observe =
            |_: &sender::SentCredentials, _| panic!("stale request reached dispatch observer");
        let result = peer
            .raw(
                &dependent(true),
                &Options {
                    attempt_check: Some(AttemptCheck(&check)),
                    dispatch_observer: Some(DispatchObservation(&observe)),
                    ..Options::with_sources(used.sources().unwrap())
                },
                "selected",
                &EvidenceSource::Token("toy-first"),
                &mut evidence,
            )
            .await;
        let failure = result.err().unwrap();
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(peer.server.requests(), 1);
    }

    #[tokio::test]
    async fn guard_decode_rejects_malformed_json_and_lone_case_variants() {
        use crate::wire::strict_json::validate_canonical_shape;
        for (body, accepted) in [
            (br#"{"id":"one","STATUS":"READY"}"#.as_slice(), false),
            (br#"{"id":"one""#, false),
            (br#"{"id":"one"}"#, true),
        ] {
            let peer = Peer::new(vec![response("200 OK", body), response("200 OK", body)]);
            let evidence = &mut Evidence::for_write();
            let op = declaration();
            let token = EvidenceSource::Token("toy-first");
            let empty = SourceSet::default();
            let options = Options::with_sources(&empty);
            let raw = peer.raw(&op, &options, "one", &token, evidence).await;
            let raw_accepted = raw.is_ok_and(|reply| {
                reply
                    .decode_projection(|body| {
                        validate_canonical_shape(body, &Example::SCHEMA, body.len())
                            .map_err(|_| Box::new(unsafe_guard_response(op.id)))
                    })
                    .is_ok()
            });
            let typed = execute_with_evidence::<Example>(
                peer.runtime(&mut || 0),
                &peer.base,
                &op,
                &options,
                &["one"],
                &[],
                &token,
                bytes::Bytes::new(),
                evidence,
            )
            .await;
            assert_eq!(raw_accepted, accepted);
            assert_eq!(typed.is_ok(), accepted);
            assert_eq!(peer.server.requests(), 2);
        }
    }

    #[tokio::test]
    async fn unrelated_receipts_do_not_block_dispatch() {
        for write in [false, true] {
            let op = dependent(write);
            let before = if write {
                WriteDispatch::NotSent
            } else {
                WriteDispatch::NotAWrite
            };
            let peer = Peer::new(vec![
                response("200 OK", br#"{"id":"used-clean"}"#),
                response("200 OK", br#"{"id":"unrelated","note":"toy-late"}"#),
                response("200 OK", b"{}"),
                response("200 OK", b"{}"),
            ]);
            let mut evidence = if write {
                Evidence::for_write()
            } else {
                Evidence::new()
            };
            let clean = peer.proof(&mut evidence).await;
            let unrelated_dirty = peer.proof(&mut evidence).await;
            let empty = SourceSet::default();

            let refused = peer
                .raw(
                    &op,
                    &Options::with_sources(unrelated_dirty.sources().unwrap()),
                    "used",
                    &EvidenceSource::Token("toy-late"),
                    &mut evidence,
                )
                .await;
            assert_eq!(outcome(refused), (true, Some(before)));
            assert_eq!(peer.server.requests(), 2);

            let with_clean = peer
                .raw(
                    &op,
                    &Options::with_sources(clean.sources().unwrap()),
                    "used",
                    &EvidenceSource::Token("toy-late"),
                    &mut evidence,
                )
                .await;
            assert_eq!(outcome(with_clean), (true, None));
            assert_eq!(peer.server.requests(), 3);

            let with_empty = peer
                .raw(
                    &op,
                    &Options::with_sources(&empty),
                    "used",
                    &EvidenceSource::Token("toy-late"),
                    &mut evidence,
                )
                .await;
            assert_eq!(outcome(with_empty), (true, None));
            assert_eq!(peer.server.requests(), 4);
            drop(unrelated_dirty);
        }
    }
}
