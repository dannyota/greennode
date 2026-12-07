use super::*;
use crate::wire::product::{absence::AbsenceRoute, exit, options::FailureRule};

struct ToyReceipt;
impl crate::error::ReceiptDetail for ToyReceipt {}

#[test]
fn terminal_error_chain_never_exposes_a_private_receipt() {
    let source = crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt);
    assert!(source.receipt_detail::<ToyReceipt>().unwrap().is_some());
    let refused = unsafe_guard_response("test.get").with_cause(source);
    assert!(refused.receipt_detail::<ToyReceipt>().is_err());
    let screened = crate::Error::new(ErrorClass::Api)
        .with_outer_detail(RefusedGuard)
        .with_cause(crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt))
        .screen_public(&|text| text.contains("RefusedGuard"));
    assert!(screened.detail::<RefusedGuard>().is_none());
    assert!(screened.receipt_detail::<ToyReceipt>().is_err());
    let oversized = crate::Error::new(ErrorClass::Api)
        .with_body_too_large()
        .with_cause(crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt))
        .screen_public(&|text| text.contains("BodyTooLarge"));
    assert!(oversized.is_body_too_large());
    assert!(oversized.receipt_detail::<ToyReceipt>().is_err());
    let redirected = crate::Error::new(ErrorClass::Api)
        .with_outer_detail(TerminalGuardRedirect)
        .with_cause(crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt))
        .screen_public(&|text| text.contains("TerminalGuardRedirect"));
    assert!(TerminalGuardRedirect::is_in(&redirected));
    assert!(redirected.receipt_detail::<ToyReceipt>().is_err());
    let remapped = crate::Error::new(ErrorClass::Api).retaining_response_proof(&redirected);
    assert!(remapped.is_err());
    let outer_receipt = crate::Error::new(ErrorClass::Api)
        .with_cause(unsafe_guard_response("test.get"))
        .with_receipt_detail(ToyReceipt);
    assert!(outer_receipt.own_receipt_detail::<ToyReceipt>().is_err());
    let invalid = crate::Error::from_api(crate::ApiError::without_fallback(
        "test.get",
        Some(403),
        crate::error::SafeText::new("InvalidResponse", &[]),
        crate::error::SafeText::new("", &[]),
        false,
    ));
    let outer = crate::Error::from_api(crate::ApiError::without_fallback(
        "test.get",
        Some(403),
        crate::error::SafeText::new("Denied", &[]),
        crate::error::SafeText::new("", &[]),
        false,
    ))
    .with_cause(invalid)
    .with_receipt_detail(ToyReceipt);
    assert!(outer.receipt_detail::<ToyReceipt>().is_err());
    let exhausted = crate::Error::new(ErrorClass::Api)
        .with_private_detail(crate::error::CredentialExhaustion)
        .with_cause(crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt));
    assert!(exhausted.receipt_detail::<ToyReceipt>().is_err());
    let cleaned = exhausted.without_authorizing_receipts();
    assert!(cleaned.is_credential_exhaustion());
    assert!(cleaned.receipt_detail::<ToyReceipt>().is_err());
    let remapped = crate::Error::new(ErrorClass::Api).retaining_response_proof(&cleaned);
    assert!(remapped.is_err());
    let decode_failure = crate::Error::new(ErrorClass::Api)
        .with_outer_detail(DecodeFailure)
        .with_cause(crate::Error::new(ErrorClass::Api).with_receipt_detail(ToyReceipt));
    assert!(decode_failure.receipt_detail::<ToyReceipt>().is_err());
    let remapped = crate::Error::new(ErrorClass::Api).retaining_response_proof(&decode_failure);
    assert!(remapped.is_err());
}

#[test]
fn terminal_receipt_refusal_cannot_retry_confirmation() {
    let clean = crate::Error::from_api(crate::ApiError::without_fallback(
        "test.get",
        Some(503),
        crate::error::SafeText::new("Unavailable", &[]),
        crate::error::SafeText::new("", &[]),
        true,
    ));
    assert!(is_scoped_read_failure(&clean));
    let refused = clean.with_outer_detail(DecodeFailure);
    assert!(!is_scoped_read_failure(&refused));
}

async fn refused_after_automatic_absence(exhaust_work: bool) {
    let server = Server::start(vec![response("404 Not Found", br#"{"message":"missing"}"#)]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::NOT_FOUND], false),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    let route = AbsenceRoute::global(op.id, "GET", op.template);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let reply = execute_raw(
            sender::Runtime {
                configured_credentials: None,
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
            &options,
            &["one"],
            &[],
            RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await
        .unwrap();
        let classified = crate::wire::product::response::classify(
            op.id,
            StatusCode::NOT_FOUND,
            bytes::Bytes::from_static(br#"{"message":"missing"}"#),
            op.success,
            (true, false, op.retry),
            &reply.credentials,
        )
        .unwrap_err();
        let original = reply.with_absence(*classified);
        assert!(original.absence_sources(route, &["one"]).unwrap().is_some());
        let wrapped = unsafe_guard_response(op.id)
            .with_cause(reply.with_absence(crate::Error::new(ErrorClass::Api)));
        assert!(wrapped.absence_sources(route, &["one"]).is_err());
        assert!(wrapped.message_id_absence_sources(route, &["one"]).is_err());
        assert!(wrapped.empty_absence_sources(route, &["one"]).is_err());
        assert!(wrapped.database_absence_sources(route, &["one"]).is_err());
        assert!(wrapped.glb_absence_sources(route, &["one"]).is_err());
        assert!(wrapped.classified_source().is_err());
        assert!(wrapped.clean_absence_proof().is_err());
        if exhaust_work {
            assert!(reply.work.charge(reply.work.remaining()));
        } else {
            let later = sender::SentCredentials::for_test(vec![Secret::new("toy-concurrent")]);
            assert!(
                exit::current_index()
                    .unwrap()
                    .admit(&later, false)
                    .is_some()
            );
        }
        let refused = reply.with_declared_failure(original);
        assert!(refused.detail::<RefusedGuard>().is_some());
        assert!(refused.absence_sources(route, &["one"]).is_err());
        assert!(!refused.chain().any(|part| {
            part.own_receipt_detail::<crate::wire::product::absence::CleanAbsence>()
                .is_ok_and(|receipt| receipt.is_some())
        }));
    })
    .await;
}

#[tokio::test]
async fn terminal_absence_mapping_preserves_refusal() {
    let server = Server::start(vec![response("404 Not Found", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let op = declaration();
        let reply = super::guard_budget::raw_receipt(&server, &mut evidence, &op)
            .await
            .unwrap();
        let proof = reply.clean_absence().unwrap();
        let error = unsafe_guard_response(op.id).with_clean_absence(proof);
        assert!(error.receipt_refused());
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        let target =
            RequestTarget::new(&base, op.id, Method::GET, op.template, &["one"], &[]).unwrap();
        assert!(
            error
                .declared_failure_sources(StatusCode::NOT_FOUND, &target, |_| true)
                .is_err()
        );
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        assert!(
            error
                .no_response_allows(&target, &crate::RequestContext::new().0, &clock)
                .is_err()
        );
        assert!(
            error
                .bad_request_absence_sources(AbsenceRoute::global(op.id, "GET", op.template), "one")
                .is_err()
        );
        let error = error.classify_bad_request_absence("item", "one", &evidence);
        assert!(error.receipt_refused());
        assert_eq!(error.class(), ErrorClass::Api);
        assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn exhausted_screening_cannot_release_automatic_absence() {
    refused_after_automatic_absence(true).await;
}

#[tokio::test]
async fn changed_generation_cannot_release_automatic_absence() {
    refused_after_automatic_absence(false).await;
}

#[tokio::test]
async fn classified_invalid_response_does_not_recapture_its_absence() {
    for declared in [false, true] {
        classified_provider_invalid_response(declared).await;
    }
}

async fn classified_provider_invalid_response(declared: bool) {
    let server = Server::start(vec![response(
        "404 Not Found",
        br#"{"code":"InvalidResponse"}"#,
    )]);
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::NOT_FOUND], false).filter(|_| declared),
        ..Options::with_sources(&empty)
    };
    let op = declaration();
    exit::scope(async {
        let mut evidence = Evidence::new();
        let reply = execute_raw(
            sender::Runtime {
                configured_credentials: None,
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
            &options,
            &["one"],
            &[],
            RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
            bytes::Bytes::new(),
            &mut evidence,
        )
        .await
        .unwrap();
        let target_owner = reply.request.as_ref().unwrap().target_owner();
        let error = reply
            .classify_with_source(op.id, op.success, (true, false, op.retry), &[], &evidence)
            .unwrap_err();
        if declared {
            assert!(!error.receipt_refused());
            assert!(error.classified_source().unwrap().is_some());
        } else {
            assert!(error.receipt_refused());
            drop(reply);
            assert!(target_owner.upgrade().is_none());
            assert!(error.classified_source().is_err());
        }
    })
    .await;
}

#[tokio::test]
async fn terminal_chain_refuses_each_observed_absence_shape() {
    let cases: [(&[u8], bool); 4] = [
        (br#"{"message":"The volume one was not found in the requested project inventory"}"#, true),
        (b"", false),
        (br#"{"code":404,"message":"not_found","errors":[{"message":"Resource not found","fieldError":null,"typeError":null,"action":null,"request":null}]}"#, true),
        (br#"{"code":"global_load_balancer_not_found","error":"not found"}"#, true),
    ];
    type Select = fn(
        &crate::Error,
        AbsenceRoute,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure>;
    let select: [Select; 4] = [
        |error, route| error.message_id_absence_sources(route, &["one"]),
        |error, route| error.empty_absence_sources(route, &["one"]),
        |error, route| error.database_absence_sources(route, &["one"]),
        |error, route| error.glb_absence_sources(route, &["one"]),
    ];
    for ((body, json_type), select) in cases.into_iter().zip(select) {
        let mut headers = vec![("Content-Length".into(), body.len().to_string())];
        if json_type {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        let server = Server::start(vec![Response::Http {
            status: "404 Not Found".into(),
            headers,
            body: body.to_vec(),
        }]);
        let empty = SourceSet::default();
        let mut op = declaration();
        op.cap = 512;
        let route = AbsenceRoute::global(op.id, "GET", op.template);
        let failure = call_evidence(
            &server,
            &op,
            &Options::with_sources(&empty),
            "one",
            "toy-first",
            &mut Evidence::new(),
        )
        .await
        .unwrap_err();
        let (error, _, _) = failure.into_parts();
        assert!(select(&error, route).unwrap().is_some());
        let refused = unsafe_guard_response(op.id).with_cause(error);
        assert!(select(&refused, route).is_err());
    }
}

#[tokio::test]
async fn nonempty_declaration_excludes_an_actual_status() {
    let server = Server::start(vec![response("403 Forbidden", b"{}")]);
    let empty = SourceSet::default();
    let options = Options {
        failure_rule: FailureRule::statuses(&[StatusCode::NOT_FOUND], false),
        ..Options::with_sources(&empty)
    };
    let failure = call_evidence(
        &server,
        &declaration(),
        &options,
        "one",
        "toy-first",
        &mut Evidence::new(),
    )
    .await
    .unwrap_err();
    assert!(failure.error().classified_source().unwrap().is_none());
    assert_eq!(server.requests(), 1);
}

#[test]
fn terminal_receipt_lookup_keeps_original_identity() {
    let invalid = crate::Error::from_api(crate::ApiError::without_fallback(
        "test.get",
        Some(403),
        crate::error::SafeText::new("InvalidResponse", &[]),
        crate::error::SafeText::new("", &[]),
        false,
    ));
    let cases = [
        crate::Error::new(ErrorClass::Cancelled),
        invalid,
        crate::Error::new(ErrorClass::Api).with_outer_detail(DecodeFailure),
        crate::Error::new(ErrorClass::Api).with_private_detail(crate::error::CredentialExhaustion),
    ];
    for original in cases {
        let original = original.with_receipt_detail(ToyReceipt);
        let class = original.class();
        let code = original.api_error().map(|api| api.code().to_owned());
        let decode = original.internal_detail::<DecodeFailure>().is_some();
        let exhausted = original.is_credential_exhaustion();
        assert!(original.receipt_detail::<ToyReceipt>().is_err());
        let terminal = original.into_terminal();
        assert_eq!(terminal.class(), class);
        assert_eq!(terminal.api_error().map(|api| api.code().to_owned()), code);
        assert_eq!(
            terminal.internal_detail::<DecodeFailure>().is_some(),
            decode
        );
        assert_eq!(terminal.is_credential_exhaustion(), exhausted);
        assert!(terminal.receipt_detail::<ToyReceipt>().is_err());
    }
}

#[test]
fn refusal_mappers_keep_original_and_fresh_error_roles() {
    use crate::error::terminal::LookupFailure;
    let original = || crate::Error::new(ErrorClass::Api).with_outer_detail(DecodeFailure);
    let map = |cause| crate::Error::new(ErrorClass::NotSettled).with_cause(cause);
    let terminal = LookupFailure::Refused.map_terminal(original(), map);
    assert_eq!(terminal.class(), ErrorClass::NotSettled);
    assert!(terminal.internal_detail::<DecodeFailure>().is_some());
    let fresh = LookupFailure::Fresh(Box::new(crate::Error::new(ErrorClass::Cancelled)))
        .map_terminal(original(), map);
    assert_eq!(fresh.class(), ErrorClass::Cancelled);
    let preflight = LookupFailure::Fresh(Box::new(crate::Error::new(ErrorClass::DeadlineExceeded)))
        .map_preflight(original(), map);
    assert_eq!(preflight.class(), ErrorClass::NotSettled);
    assert!(preflight.has_identity(ErrorClass::DeadlineExceeded));
    assert!(preflight.internal_detail::<DecodeFailure>().is_some());
    let mapped = crate::Error::from_api(crate::ApiError::without_fallback(
        "test.get",
        Some(403),
        crate::error::SafeText::new("Denied", &[]),
        crate::error::SafeText::new("withheld", &[]),
        false,
    ))
    .retaining_response_mapping(original());
    assert_eq!(mapped.class(), ErrorClass::PermissionDenied);
    assert_eq!(mapped.api_error().unwrap().code(), "Denied");
    assert!(mapped.internal_detail::<DecodeFailure>().is_some());
}

#[tokio::test]
async fn declared_capture_refusal_option_preserves_original_diagnostic() {
    for preserve in [false, true] {
        let server = Server::start(vec![response(
            "500 Internal Server Error",
            br#"{"code":"E500","message":"service error"}"#,
        )]);
        exit::scope(async {
            let filler = Evidence::new();
            let _held: Vec<_> = (0..512)
                .map(|_| filler.retain_test_receipt("test.occupy", b"{}").unwrap())
                .collect();
            let mut rule =
                FailureRule::statuses(&[StatusCode::INTERNAL_SERVER_ERROR], false).unwrap();
            if preserve {
                rule = rule.preserve_response_error();
            }
            let empty = SourceSet::default();
            let options = Options {
                failure_rule: Some(rule),
                ..Options::with_sources(&empty)
            };
            let failure = call_evidence(
                &server,
                &declaration(),
                &options,
                "one",
                "toy-first",
                &mut Evidence::new(),
            )
            .await
            .unwrap_err();
            let error = failure.error();
            assert!(error.receipt_refused());
            assert!(error.check_receipt_refusal().is_err());
            assert_eq!(
                error.api_error().unwrap().code(),
                if preserve { "E500" } else { "InvalidResponse" }
            );
            assert!(error.classified_source().is_err());
            assert_eq!(server.requests(), 1);
        })
        .await;
    }
}

#[tokio::test]
async fn declared_failure_capture_screens_with_the_rule_policy() {
    for transport in [false, true] {
        let server = Server::start(vec![response(
            "500 Internal Server Error",
            br#"{"code":"E500","message":"service error","trace":"toy-account-id"}"#,
        )]);
        let clients = sender::Clients {
            pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
            one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
        };
        let (ctx, _) = crate::RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        let mut rule = FailureRule::statuses(&[StatusCode::INTERNAL_SERVER_ERROR], false).unwrap();
        if transport {
            rule = rule.transport_screening();
        }
        let empty = SourceSet::default();
        let options = Options {
            failure_rule: Some(rule),
            receipt_policy: crate::wire::product::guard::ReceiptPolicy::Transport,
            ..Options::with_sources(&empty)
        };
        let mut op = declaration();
        op.class = crate::wire::product::redirect::Classification::Write;
        exit::scope(async {
            let mut evidence = Evidence::new();
            evidence.add_received_redaction(&Secret::new("toy-account-id"));
            let reply = execute_raw(
                sender::Runtime {
                    configured_credentials: None,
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
                &options,
                &["one"],
                &[],
                RouteAuth::Bearer(&EvidenceSource::Token("toy-first")),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await
            .unwrap();
            let error = *reply
                .classify(op.id, op.success, (true, false, op.retry), false)
                .unwrap_err();
            assert_eq!(error.receipt_refused(), !transport);
            assert_eq!(error.classified_source().is_ok(), transport);
            assert_eq!(server.requests(), 1);
        })
        .await;
    }
}

pub(super) async fn declared_invalid_response(status: StatusCode) -> crate::Error {
    let line = match status {
        StatusCode::NOT_FOUND => "404 Not Found",
        _ => "500 Internal Server Error",
    };
    let server = Server::start(vec![response(line, br#"{"code":"InvalidResponse"}"#)]);
    let empty = SourceSet::default();
    let rule = if status == StatusCode::NOT_FOUND {
        FailureRule::statuses(&[StatusCode::NOT_FOUND], false)
    } else {
        FailureRule::statuses(&[StatusCode::INTERNAL_SERVER_ERROR], false)
    };
    let options = Options {
        failure_rule: rule,
        ..Options::with_sources(&empty)
    };
    let failure = exit::scope(async {
        call_evidence(
            &server,
            &declaration(),
            &options,
            "one",
            "toy-first",
            &mut Evidence::new(),
        )
        .await
        .unwrap_err()
    })
    .await;
    failure.into_parts().0
}

#[tokio::test]
async fn local_refusal_never_inherits_a_declared_provider_origin() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let declared = declared_invalid_response(status).await;
        assert!(!declared.receipt_refused());
        assert!(declared.classified_source().unwrap().is_some());
        let local = crate::Error::from_api(crate::ApiError::without_fallback(
            "test.get",
            Some(status.as_u16()),
            crate::error::SafeText::new("InvalidResponse", &[]),
            crate::error::SafeText::new("", &[]),
            false,
        ));
        let mapped = match local.retaining_response_proof(&declared) {
            Ok(mapped) => mapped,
            Err((_, mapped)) => *mapped,
        };
        assert!(mapped.receipt_refused());
        assert!(mapped.classified_source().is_err());
        assert!(mapped.api_error().unwrap().is_local_invalid_response());
        assert!(!declared.receipt_refused());
    }
}

pub(super) fn copied_replacement(declared: &crate::Error, status: StatusCode) -> crate::Error {
    crate::Error::from_api(crate::ApiError::new_copying(
        declared.api_error().unwrap(),
        "test.get",
        Some(status.as_u16()),
        crate::error::SafeText::new("withheld", &[]),
        false,
    ))
}

#[tokio::test]
async fn explicit_copy_with_attached_proof_is_not_refused() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let declared = declared_invalid_response(status).await;
        let mapped = copied_replacement(&declared, status)
            .retaining_response_proof(&declared)
            .ok()
            .unwrap();
        assert!(!mapped.receipt_refused());
        assert!(mapped.classified_source().unwrap().is_some());
        assert!(mapped.api_error().unwrap().is_provider_invalid_response());
        let chained = copied_replacement(&declared, status).retaining_response_chain(declared);
        assert!(!chained.receipt_refused());
        assert!(chained.chain().count() >= 2);
        assert!(chained.classified_source().unwrap().is_some());
    }
}

#[tokio::test]
async fn explicit_copy_whose_proof_attachment_is_refused_stays_refused() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let declared = declared_invalid_response(status).await;
        let refused = copied_replacement(&declared, status).with_outer_detail(RefusedGuard);
        let mapped = match refused.retaining_response_proof(&declared) {
            Ok(mapped) => mapped,
            Err((_, mapped)) => *mapped,
        };
        assert!(mapped.receipt_refused());
        assert!(mapped.classified_source().is_err());
        assert!(!declared.receipt_refused());
        let terminal = copied_replacement(&declared, status)
            .with_outer_detail(RefusedGuard)
            .retaining_response_mapping(declared);
        assert!(terminal.receipt_refused());
        assert!(terminal.classified_source().is_err());
    }
}

#[tokio::test]
async fn copied_error_with_attached_proof_refuses_once_the_proof_is_stripped() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let declared = declared_invalid_response(status).await;
        let mapped = || {
            copied_replacement(&declared, status)
                .retaining_response_proof(&declared)
                .ok()
                .unwrap()
        };
        assert!(!mapped().receipt_refused());
        assert!(mapped().into_terminal().receipt_refused());
        assert!(mapped().copy_classified().receipt_refused());
        let mut stripped = mapped();
        stripped.remove_private_details();
        assert!(stripped.receipt_refused());
        assert!(stripped.classified_source().is_err());
        assert!(declared.copy_classified().receipt_refused());
        assert!(declared.into_terminal().receipt_refused());
    }
}

#[tokio::test]
async fn refused_pending_write_exit_keeps_no_response_source() {
    let declared = declared_invalid_response(StatusCode::INTERNAL_SERVER_ERROR).await;
    assert!(declared.holds_response_sources() && !declared.receipt_refused());
    let pending = crate::Error::new(ErrorClass::NotSettled).with_cause(declared);
    let failure = exit::verify("test.Write", async move {
        crate::wire::product::decision::revoke();
        Err::<(), _>(Failure::new(pending, None, WriteDispatch::MayHaveBeenSent))
    })
    .await
    .unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().receipt_refused());
    assert!(!failure.error().holds_response_sources());
}
