use super::*;

#[tokio::test]
async fn receipt_rereview_classified_proofs_share_storage_and_keep_their_own_policy() {
    for (label, body, status) in [
        (
            "404 Not Found",
            br#"{"detail":"issued-later-canary"}"#.as_slice(),
            StatusCode::NOT_FOUND,
        ),
        (
            "503 Service Unavailable",
            br#"{"detail":"issued-later-canary"}"#,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let server = Server::start(vec![response(label, body)]);
        exit::scope(async {
            let mut evidence = Evidence::new();
            for _ in 0..511 {
                assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
            }
            let op = declaration();
            let options = Options {
                receipt_policy: ReceiptPolicy::Transport,
                ..Options::DEFAULT
            };
            let reply = raw_receipt_with_options(&server, &mut evidence, &op, &options)
                .await
                .unwrap();
            let transport = reply
                .clean_receipt()
                .unwrap()
                .guard_source((), ReceiptClass::Ordinary, &evidence)
                .unwrap();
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
            let classified = error
                .classified_source()
                .unwrap()
                .for_target(status, op.id, "GET", op.template, &target)
                .unwrap();
            let both = transport.clone().with_proofs_of(classified);
            let reversed = classified.clone().with_proofs_of(&transport);
            assert_eq!(both.sources().unwrap().len(), 1);
            assert!(both.recheck(&evidence).is_ok());
            assert!(reversed.recheck(&evidence).is_ok());
            assert!(evidence.add_issued_secret(&Secret::new("issued-later-canary")));
            assert!(transport.recheck(&evidence).is_ok());
            for proof in [classified, &both, &reversed] {
                assert!(
                    proof
                        .recheck(&evidence)
                        .err()
                        .is_some_and(|error| error.detail::<RefusedGuard>().is_some())
                );
            }
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn receipt_rereview_diagnostic_not_found_does_not_keep_a_slot() {
    let server = Server::start(vec![
        response("404 Not Found", b"missing"),
        response("404 Not Found", b"missing"),
    ]);
    let mut op = declaration();
    op.reflection = Reflection::Guard;
    let mut evidence = Evidence::new();
    for _ in 0..511 {
        assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
    }
    let failure = call_evidence(
        &server,
        &op,
        &Options::DEFAULT,
        "first",
        "fixture-bearer",
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(absence::confirms_absence(
        failure.error(),
        op.id,
        "GET",
        op.template
    ));
    drop(failure);
    assert_eq!(evidence.guard_checkpoint(), 511);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    let failure = call_evidence(
        &server,
        &op,
        &Options::DEFAULT,
        "first",
        "fixture-bearer",
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(
        evidence
            .use_absence(
                failure.error(),
                crate::wire::product::absence::AbsenceRoute::global(op.id, "GET", op.template),
                &["first"],
            )
            .unwrap()
    );
    drop(failure);
    assert_eq!(evidence.guard_checkpoint(), 512);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_err());
    assert_eq!(server.requests(), 2);
}

#[test]
fn receipt_rereview_decision_budget_credits_only_actual_bytes() {
    let mut evidence = Evidence::new();
    let credential = "budget-canary";
    let body = b"{}";
    evidence.add_secret(&Secret::new(credential));
    assert!(evidence.keep_guard_for_test("test.guard", body));
    let spent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = spent.clone();
    evidence
        .keep_cached_check("test.check", 0, 0, || {
            move |matcher| {
                let budget = matcher.budget();
                observed.store(
                    budget.spent() + budget.remaining(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                None
            }
        })
        .unwrap();
    assert!(crate::wire::product::guard::decide(&evidence, |_| ()).is_ok());
    let budget = ScanBudget::new(body.len() + credential.len());
    assert_eq!(
        spent.load(std::sync::atomic::Ordering::Relaxed),
        budget.remaining()
    );
}

#[tokio::test]
async fn receipt_rereview_promoted_catalogue_uses_a_page_slot() {
    let server = Server::start(vec![response("200 OK", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::for_write();
        for _ in 0..512 {
            assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
        }
        let options = Options {
            catalogue_stream: true,
            keep_catalogue_receipt: true,
            ..Options::DEFAULT
        };
        let guarded = evidence.guard_reads();
        let reply =
            raw_receipt_with_options(&server, &mut evidence, &declaration(), &options).await;
        drop(guarded);
        assert!(reply.is_ok());
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn dropping_a_declared_catalogue_proof_releases_its_page_slot() {
    use crate::quote::{
        catalog::Catalog,
        request::{Product, Request},
    };

    let server = Server::start(vec![response("200 OK", b"{}")]);
    let options = crate::testing::with_product_loopback(
        crate::testing::Product::Vserver,
        crate::ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("fixture-bearer")),
        &server,
    );
    let config = crate::Config::new(options).unwrap();
    let ctx = crate::RequestContext::new().0;
    exit::scope(async {
        let mut catalog = Catalog::new(config.session(), &ctx, 1);
        let pages: Vec<_> = (0..999)
            .map(|_| receipt(&catalog.evidence, ReceiptClass::Page, b"{}").unwrap())
            .collect();
        let last = catalog
            .guard_source(
                Request {
                    operation: "portal.ListZones",
                    template: "v1/{}/zones",
                    product: Product::Regional,
                    path: &["project-1"],
                    query: &[],
                    body: None,
                },
                "portal.ListZones",
                &SourceSet::default(),
                |_| Ok(((), 0)),
            )
            .await
            .unwrap();
        assert!(receipt(&catalog.evidence, ReceiptClass::Page, b"{}").is_err());
        drop(last);
        assert!(receipt(&catalog.evidence, ReceiptClass::Page, b"{}").is_ok());
        assert_eq!(pages.len(), 999);
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn receipt_rereview_classified_source_survives_a_matching_legacy_wrapper() {
    let server = Server::start(vec![response("404 Not Found", b"missing")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let mut op = declaration();
        op.reflection = Reflection::Guard;
        let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        let error = reply
            .classify_with_source(op.id, op.success, (true, false, op.retry), &[], &evidence)
            .unwrap_err();
        assert!(error.classified_source().is_some());
        let wrapped = reply.with_absence(*error);
        assert!(wrapped.classified_source().is_some());
    })
    .await;
    assert_eq!(server.requests(), 1);
}
