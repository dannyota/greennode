use super::*;

#[tokio::test]
async fn receipt_regression_guard_and_decoder_share_the_last_slot() {
    let server = Server::start(vec![response("200 OK", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let _held: Vec<_> = (0..511)
            .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
            .collect();
        let mut op = declaration();
        op.reflection = Reflection::Guard;
        let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        let decoded = reply.clean_receipt().unwrap().guard(()).unwrap();
        let second = reply
            .clean_receipt()
            .unwrap()
            .guard_source((), ReceiptClass::Ordinary, &evidence)
            .unwrap();
        assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_err());
        drop((decoded, second, reply));
        assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn receipt_regression_typed_http_error_releases_its_slot() {
    let server = Server::start(vec![response("400 Bad Request", b"{}")]);
    let mut op = declaration();
    op.reflection = Reflection::Guard;
    let mut evidence = Evidence::new();
    let _held: Vec<_> = (0..511)
        .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
        .collect();
    assert!(
        call_evidence(
            &server,
            &op,
            &Options::with_sources(&SourceSet::default()),
            "first",
            "fixture-bearer",
            &mut evidence
        )
        .await
        .is_err()
    );
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    assert_eq!(server.requests(), 1);
}

#[test]
fn receipt_regression_acknowledgement_id_shares_the_receipt_cap() {
    let evidence = Evidence::new();
    let body = vec![b' '; 8 << 20];
    let _held: Vec<_> = (0..7)
        .map(|_| evidence.retain_test_receipt("test.guard", &body).unwrap())
        .collect();
    let result = CleanReceipt::new(
        &body,
        Screen::Clean.clean().unwrap(),
        request_identity(),
        ReceiptPolicy::Guard,
    )
    .with_pool(evidence.receipt_pool())
    .bind_id("record-one");
    assert!(
        result
            .err()
            .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
    );
}

#[test]
fn receipt_regression_operand_overflow_precedes_body_copy() {
    use crate::wire::product::guard::receipt_test_counts::COPY;
    let evidence = Evidence::new();
    let body = vec![b' '; 8 << 20];
    let _held: Vec<_> = (0..7)
        .map(|_| evidence.retain_test_receipt("test.guard", &body).unwrap())
        .collect();
    let before = COPY.with(std::cell::Cell::get);
    let result = CleanReceipt::new(
        &body,
        Screen::Clean.clean().unwrap(),
        request_identity(),
        ReceiptPolicy::Guard,
    )
    .guard_source("record-one", ReceiptClass::Ordinary, &evidence);
    assert!(
        result
            .err()
            .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
    );
    assert_eq!(COPY.with(std::cell::Cell::get), before);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, &body).is_ok());
}

#[test]
fn receipt_regression_operand_recording_refuses_exhausted_work() {
    use crate::wire::product::response::with_budget;
    let evidence = Evidence::new();
    let budget = ScanBudget::new(0);
    assert!(!budget.charge(budget.remaining() + 1));
    let result = with_budget(&budget, || {
        CleanReceipt::new(
            b"{}",
            Screen::Clean.clean().unwrap(),
            request_identity(),
            ReceiptPolicy::Guard,
        )
        .guard_source(vec![""], ReceiptClass::Ordinary, &evidence)
    });
    assert!(
        result
            .err()
            .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
    );
}

#[test]
fn receipt_regression_missing_signin_evidence_refuses_both_selectors() {
    let evidence = Evidence::new();
    let mut credentials = evidence.credentials().clone();
    assert!(credentials.prepare_matcher().is_some());
    let guard = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    credentials.mark_incomplete_signin();
    assert!(!recheck(&guard, &credentials));
    assert!(credentials.matcher_selection().is_none());
}

#[test]
fn receipt_regression_local_sources_prepare_unadmitted_credentials() {
    let mut evidence = Evidence::new();
    let guard = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    evidence.add_operation_password(&Secret::new("prepared-canary"));
    assert!(guard.recheck(&evidence).is_ok());
}

#[tokio::test]
async fn receipt_regression_map_requires_current_source_approval() {
    exit::scope(async {
        let evidence = Evidence::new();
        let guard = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
        let mapped = guard.try_map(&evidence, |()| {
            let added = selected(&["late-admission"]);
            assert!(
                exit::current_index()
                    .unwrap()
                    .admit(&added, false)
                    .is_some()
            );
            Ok(1)
        });
        assert!(
            mapped
                .err()
                .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
        );
    })
    .await;
}

#[test]
fn receipt_control_declared_decision_checks_the_source_before_evaluating() {
    use crate::wire::product::guard::decide_with_sources;

    let mut evidence = Evidence::new();
    let guard = receipt(
        &evidence,
        ReceiptClass::Ordinary,
        br#"{"note":"decision-canary"}"#,
    )
    .unwrap();
    let sources = guard.sources().unwrap();
    assert_eq!(decide_with_sources(&evidence, sources, |_| 7).ok(), Some(7));
    evidence.add_secret(&Secret::new("decision-canary"));
    let evaluated = std::cell::Cell::new(false);
    let result = decide_with_sources(&evidence, sources, |_| evaluated.set(true));
    assert!(
        result
            .err()
            .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
    );
    assert!(!evaluated.get());
}

#[test]
fn receipt_regression_closed_index_cannot_approve_a_decision() {
    let evidence = Evidence::new();
    let index = evidence.credentials().shared_index();
    assert!(index.close());
    assert!(index.generation().is_none());
    let evaluated = std::cell::Cell::new(false);
    assert!(crate::wire::product::guard::decide(&evidence, |_| evaluated.set(true)).is_err());
    assert!(!evaluated.get());
}

#[test]
fn receipt_regression_empty_cache_import_refuses() {
    assert!(
        SourceSet::import(&[], &Evidence::new())
            .err()
            .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
    );
}

#[test]
fn receipt_control_empty_bodies_have_distinct_identities() {
    let evidence = Evidence::new();
    let first = evidence.retain_test_receipt("test.guard", b"").unwrap();
    let next = CleanReceipt::new(
        b"",
        Screen::Clean.clean().unwrap(),
        request_identity(),
        ReceiptPolicy::Guard,
    )
    .with_pool(evidence.receipt_pool())
    .guard(())
    .unwrap();
    let mut combined = first.sources().unwrap().clone();
    combined.extend(next.sources().unwrap());
    assert_eq!(combined.len(), 2);
}

#[tokio::test]
async fn receipt_regression_classification_attaches_one_absence_witness() {
    let server = Server::start(vec![
        response("404 Not Found", b"missing"),
        response("404 Not Found", b"missing"),
    ]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let inner = classified_error(&server, &mut evidence, &[], false).await;
        assert!(inner.classified_source().unwrap().is_some());
        assert_eq!(
            inner
                .chain()
                .filter(|error| error
                    .own_receipt_detail::<absence::CleanAbsence>()
                    .unwrap()
                    .is_some())
                .count(),
            1
        );
        assert_eq!(
            inner
                .chain()
                .filter(|error| error.own_detail::<absence::AbsenceWitness>().is_some())
                .count(),
            1
        );
        let mut op = declaration();
        op.reflection = Reflection::Guard;
        let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        let legacy = *reply
            .classify(op.id, op.success, (true, false, op.retry), false)
            .unwrap_err();
        let source = reply
            .classify_with_source(op.id, op.success, (true, false, op.retry), &[], &evidence)
            .unwrap_err()
            .classified_source()
            .unwrap()
            .cloned()
            .unwrap();
        let upgraded = legacy.with_classified_source(source);
        assert!(upgraded.classified_source().unwrap().is_some());
        assert_eq!(
            upgraded
                .chain()
                .filter(|error| error.own_detail::<absence::AbsenceWitness>().is_some())
                .count(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn receipt_regression_remap_keeps_the_outer_absence_witness() {
    let server = Server::start(vec![
        response("404 Not Found", b"missing"),
        response("404 Not Found", b"missing"),
    ]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let inner = classified_error(&server, &mut evidence, &[], false).await;
        let mut op = declaration();
        op.id = "test.outer";
        let response = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        let wrapped = response.with_absence(inner);
        let remapped = crate::Error::new(ErrorClass::Api)
            .retaining_response_proof(&wrapped)
            .unwrap();
        assert!(absence::confirms_absence(
            &remapped,
            op.id,
            "GET",
            op.template
        ));
        let target = url::Url::parse(&format!("{}/items/first?page=2", server.origin)).unwrap();
        let source = remapped.classified_source().unwrap().unwrap();
        let status = StatusCode::NOT_FOUND;
        assert!(
            source
                .for_target(status, op.id, "GET", op.template, &target)
                .is_some()
        );
        assert!(
            source
                .for_target(status, "test.get", "GET", op.template, &target)
                .is_none()
        );
    })
    .await;
}

#[test]
fn receipt_regression_legacy_selector_debits_credential_lookup() {
    use crate::wire::product::response::BodyMatcher;
    let credentials = selected(&[&"x".repeat(2048)]);
    assert!(credentials.prepare_matcher().is_some());
    let filtered = credentials.guard_credentials();
    let budget = ScanBudget::new(0);
    assert!(budget.charge(budget.remaining() - 1024));
    assert!(
        BodyMatcher::for_receipt(&filtered, &budget)
            .selection()
            .is_none()
    );
    assert_eq!(budget.remaining(), 0);
}

#[tokio::test]
async fn receipt_control_identifier_base64_traversal_in_both_admission_orders() {
    let body = br#"{"id":"aGk="}"#;
    for (first, late) in [("hi", "unused"), ("unused", "hi")] {
        exit::scope(async {
            let evidence = Evidence::new();
            let guard = receipt(&evidence, ReceiptClass::Ordinary, body).unwrap();
            let index = exit::current_index().unwrap();
            for (credentials, expected_clean) in [
                (selected(&[first]), first != "hi"),
                (selected(&[first, late]), false),
            ] {
                assert!(index.admit(&credentials, false).is_some());
                assert_eq!(
                    Evidence::from_credentials(&credentials)
                        .go_peer_body_screen(body)
                        .is_clean(),
                    expected_clean
                );
                assert_eq!(recheck(&guard, &credentials), expected_clean);
            }
        })
        .await;
    }
}

#[tokio::test]
async fn receipt_control_classified_guards_ignore_redaction_and_recheck_bearer() {
    for (label, body, status) in [
        (
            "404 Not Found",
            b"later-canary".as_slice(),
            StatusCode::NOT_FOUND,
        ),
        (
            "503 Service Unavailable",
            br#"{"detail":"later-canary"}"#,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let server = Server::start(vec![response(label, body)]);
        exit::scope(async {
            let mut evidence = Evidence::new();
            let mut op = declaration();
            op.reflection = Reflection::Guard;
            let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
            let error = reply
                .classify_with_source(
                    op.id,
                    op.success,
                    (true, false, op.retry),
                    &[StatusCode::SERVICE_UNAVAILABLE],
                    &evidence,
                )
                .unwrap_err();
            let target = url::Url::parse(&format!("{}/items/first?page=2", server.origin)).unwrap();
            let proof = error
                .classified_source()
                .unwrap()
                .unwrap()
                .for_target(status, op.id, "GET", op.template, &target)
                .unwrap();
            let marker = Secret::new("later-canary");
            let mut credentials = evidence.credentials().clone();
            credentials.record_from(&marker, crate::wire::product::evidence::Source::Redaction);
            let index = exit::current_index().unwrap();
            assert!(index.admit(&credentials, false).is_some());
            assert!(recheck(proof, &credentials));
            credentials.record_bearer(&marker);
            assert!(index.admit(&credentials, false).is_some());
            assert!(!recheck(proof, &credentials));
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}
