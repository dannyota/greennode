mod absence_targets;
mod acknowledgement;
mod redaction;
mod regressions;
mod rereview;
mod reservation;

use super::*;

#[tokio::test]
async fn an_attempt_credits_each_guard_once_with_cached_checks_enabled() {
    const RECEIPT: &[u8] = br#"{"name":"retained fixture"}"#;
    let server = Server::start(vec![response("200 OK", b"{}"), response("200 OK", b"{}")]);
    let options = Options {
        recheck_guards: true,
        ..Options::DEFAULT
    };
    let allowance = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    for keep_receipt in [false, true] {
        let mut evidence = Evidence::new();
        if keep_receipt {
            assert!(evidence.keep_guard_for_test("test.guard", RECEIPT));
        }
        let allowance = allowance.clone();
        evidence
            .keep_cached_check(
                "test.guard",
                if keep_receipt { 0 } else { RECEIPT.len() },
                if keep_receipt { 0 } else { RECEIPT.len() },
                move || {
                    move |matcher| {
                        let budget = matcher.budget();
                        allowance
                            .lock()
                            .unwrap()
                            .push(budget.spent() + budget.remaining());
                        None
                    }
                },
            )
            .unwrap();
        assert!(
            call_evidence(
                &server,
                &declaration(),
                &options,
                "one",
                "toy-next",
                &mut evidence
            )
            .await
            .is_ok()
        );
    }
    let allowance = allowance.lock().unwrap();
    assert_eq!(allowance.len(), 2);
    assert_eq!(allowance[0], allowance[1]);
    assert_eq!(server.requests(), 2);
}

use crate::wire::product::{
    absence, exit,
    guard::{CleanReceipt, Guarded, ReceiptClass, ReceiptPolicy, SourceSet},
    response::{ScanBudget, Screen},
};

fn receipt(
    evidence: &Evidence,
    class: ReceiptClass,
    body: &[u8],
) -> Result<Guarded<()>, Box<crate::Error>> {
    CleanReceipt::new(
        body,
        Screen::Clean.clean().unwrap(),
        request_identity().direct_identity().unwrap(),
        ReceiptPolicy::Guard,
    )
    .guard_source((), class, evidence)
}

fn selected(values: &[&str]) -> sender::SentCredentials {
    sender::SentCredentials::for_test(values.iter().map(|value| Secret::new(*value)).collect())
}

fn recheck(guard: &Guarded<()>, credentials: &sender::SentCredentials) -> bool {
    guard
        .recheck_with(credentials, &ScanBudget::new(guard.input_bytes()))
        .is_ok()
}

#[tokio::test]
async fn receipt_rechecks_same_generation_selector_expansion() {
    exit::scope(async {
        let evidence = Evidence::new();
        let guarded = receipt(
            &evidence,
            ReceiptClass::Ordinary,
            br#"{"note":"sibling-canary"}"#,
        )
        .unwrap();
        let unrelated = receipt(
            &evidence,
            ReceiptClass::Ordinary,
            br#"{"note":"starting-canary"}"#,
        )
        .unwrap();
        let initial = selected(&["starting-canary"]);
        let expanded = selected(&["starting-canary", "sibling-canary"]);
        let index = exit::current_index().unwrap();
        let generation = index.admit(&expanded, false).unwrap();
        assert!(recheck(&guarded, &initial));
        let checks = guarded.checks();
        for _ in 0..32 {
            assert!(recheck(&guarded, &selected(&["starting-canary"])));
        }
        assert_eq!(guarded.checks(), checks);
        assert_eq!(guarded.sources().unwrap().checked_bytes(), 1);
        assert!(!recheck(&guarded, &expanded));
        assert_eq!(index.generation(), Some(generation));
        assert_eq!(guarded.checks(), checks + 1);
        assert_eq!(unrelated.checks(), 0);

        let value = Secret::new("promotion-canary");
        let mut promoted = initial;
        promoted.record_from(&value, crate::wire::product::evidence::Source::Redaction);
        assert!(index.admit(&promoted, false).is_some());
        let guarded = receipt(
            &evidence,
            ReceiptClass::Ordinary,
            br#"{"note":"promotion-canary"}"#,
        )
        .unwrap();
        assert!(recheck(&guarded, &promoted));
        promoted.record_bearer(&value);
        assert!(index.admit(&promoted, false).is_some());
        assert!(!recheck(&guarded, &promoted));

        let guarded = receipt(
            &evidence,
            ReceiptClass::Ordinary,
            br#"{"note":"exact-header-alias"}"#,
        )
        .unwrap();
        assert!(recheck(&guarded, &promoted));
        promoted.record_wire(&Secret::new("exact-header-alias"));
        assert!(index.admit(&promoted, false).is_some());
        assert!(!recheck(&guarded, &promoted));
    })
    .await;
}

#[tokio::test]
async fn source_recheck_matches_full_scan_when_base64_traversal_changes() {
    let body = br#"{"note":"eCA2ODY5IHk="}"#;
    let screen = |credentials: &sender::SentCredentials| {
        Evidence::from_credentials(credentials).go_peer_body_screen(body)
    };
    assert!(screen(&selected(&["hi"])).is_clean());
    assert!(screen(&selected(&["unused"])).is_clean());
    assert!(!screen(&selected(&["hi", "unused"])).is_clean());
    for (first, late) in [("hi", "unused"), ("unused", "hi")] {
        exit::scope(async {
            let guard = receipt(&Evidence::new(), ReceiptClass::Ordinary, body).unwrap();
            let index = exit::current_index().unwrap();
            let first_only = selected(&[first]);
            assert!(index.admit(&first_only, false).is_some());
            assert_eq!(recheck(&guard, &first_only), screen(&first_only).is_clean());
            let checks = guard.checks();
            assert!(recheck(&guard, &first_only));
            assert_eq!(guard.checks(), checks);
            let together = selected(&[first, late]);
            assert!(index.admit(&together, false).is_some());
            assert_eq!(recheck(&guard, &together), screen(&together).is_clean());
            if first == "hi" {
                let budget = ScanBudget::new(0);
                let before = guard.checks();
                assert!(budget.charge(budget.remaining() - 3_100));
                assert!(guard.recheck_with(&together, &budget).is_err());
                assert_eq!(budget.remaining(), 0);
                assert_eq!(guard.checks(), before + 1);
            }
        })
        .await;
    }
}

#[test]
fn overlapping_walks_share_page_receipt_slots() {
    let evidence = Evidence::new();
    let page = || receipt(&evidence, ReceiptClass::Page, b"{}");
    let ordinary = || receipt(&evidence, ReceiptClass::Ordinary, b"{}");
    let ordinary_receipts: Vec<_> = (0..512).map(|_| ordinary().unwrap()).collect();
    let mut walks: [Vec<_>; 2] =
        std::array::from_fn(|_| (0..500).map(|_| page().unwrap()).collect());
    let alias = walks[0][0].clone().with_proofs_of(&walks[0][0]);
    assert_eq!(alias.sources().unwrap().len(), 1);
    assert!(page().err().unwrap().detail::<RefusedGuard>().is_some());
    assert!(ordinary().err().unwrap().detail::<RefusedGuard>().is_some());
    drop(walks[0].pop());
    walks[1].push(page().unwrap());
    assert!(page().is_err());
    assert_eq!(
        ordinary_receipts.len() + walks.iter().map(Vec::len).sum::<usize>(),
        1512
    );
}

#[test]
fn receipt_bodies_share_one_byte_limit_and_cache_reattaches_to_a_fresh_scope() {
    let original = Evidence::new();
    let body = vec![b' '; 8 << 20];
    let mut receipts: Vec<_> = (0..8)
        .map(|i| {
            let class = if i == 0 {
                ReceiptClass::Page
            } else {
                ReceiptClass::Ordinary
            };
            receipt(&original, class, &body).unwrap()
        })
        .collect();
    for class in [ReceiptClass::Ordinary, ReceiptClass::Page] {
        assert!(receipt(&original, class, b"{}").is_err());
    }
    let saved = receipts[0].sources().unwrap().detach().unwrap();
    drop(receipts.pop());
    assert!(receipt(&original, ReceiptClass::Page, b"{}").is_ok());
    let fresh = Evidence::new();
    let imported = SourceSet::import(&saved, &fresh).unwrap();
    let second = SourceSet::import(&saved, &fresh).unwrap();
    let mut combined = imported;
    combined.extend(&second);
    assert_eq!(combined.len(), 1);
    assert!(exit::check_sources(&combined, fresh.credentials(), &ScanBudget::new(8 << 20)).is_ok());
    assert!(
        exit::check_sources(&combined, original.credentials(), &ScanBudget::new(8 << 20)).is_err()
    );
}

#[test]
fn receipt_rechecks_finalized_operands_and_forgets_membership_across_scopes() {
    let mut source = Evidence::new();
    source.add_secret(&Secret::new("prior-canary"));
    assert!(
        source
            .credentials()
            .shared_index()
            .admit(source.credentials(), false)
            .is_some()
    );
    let target = url::Url::parse("https://example.test/items/first").unwrap();
    let request = absence::RequestIdentity::new(
        ("test.guard", "items/{}"),
        &Method::GET,
        (&target, &["first"], false),
        &target,
        absence::ClassifiedMode::Json,
    )
    .direct_identity()
    .unwrap();
    let guarded = CleanReceipt::new(
        b"{}",
        Screen::Clean.clean().unwrap(),
        request,
        ReceiptPolicy::Guard,
    )
    .guard_source("fresh-canary".to_owned(), ReceiptClass::Ordinary, &source)
    .unwrap();
    let budget = ScanBudget::new(32);
    assert!(exit::check_sources(guarded.sources().unwrap(), source.credentials(), &budget).is_ok());
    let saved = guarded.sources().unwrap().detach().unwrap();
    let mut fresh = Evidence::new();
    fresh.add_secret(&Secret::new("fresh-canary"));
    assert!(
        fresh
            .credentials()
            .shared_index()
            .admit(fresh.credentials(), false)
            .is_some()
    );
    let imported = SourceSet::import(&saved, &fresh).unwrap();
    assert!(exit::check_sources(&imported, fresh.credentials(), &ScanBudget::new(32)).is_err());
}

#[tokio::test]
async fn typed_decision_release_requires_current_generation() {
    use crate::wire::product::guard::decide;

    exit::scope(async {
        let mut evidence = Evidence::new();
        assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
        assert_eq!(decide(&evidence, |_| 1).ok(), Some(1));
        let result = decide(&evidence, |_| {
            let added = selected(&["late-admission"]);
            assert!(
                exit::current_index()
                    .unwrap()
                    .admit(&added, false)
                    .is_some()
            );
            2
        });
        assert!(result.err().unwrap().detail::<RefusedGuard>().is_some());
    })
    .await;
}

#[allow(clippy::result_large_err)]
async fn classified_error(
    server: &Server,
    evidence: &mut Evidence,
    allow: &[StatusCode],
    follow_redirect: bool,
) -> crate::Error {
    let mut op = declaration();
    if follow_redirect {
        op.retry = redirect::Retry::Repeatable;
    }
    let reply = raw_receipt(server, evidence, &op).await;
    match reply {
        Ok(reply) => *reply
            .classify_with_source(op.id, op.success, (true, false, op.retry), allow, evidence)
            .unwrap_err(),
        Err(failure) => failure.into_parts().0,
    }
}

#[allow(clippy::result_large_err)]
async fn raw_receipt(
    server: &Server,
    evidence: &mut Evidence,
    op: &Operation,
) -> Result<sender::Response, Failure<()>> {
    raw_receipt_with_options(server, evidence, op, &Options::DEFAULT).await
}

#[allow(clippy::result_large_err)]
async fn raw_receipt_with_options(
    server: &Server,
    evidence: &mut Evidence,
    op: &Operation,
    options: &Options<'_>,
) -> Result<sender::Response, Failure<()>> {
    raw_receipt_at(server, evidence, op, options, &["first"]).await
}

#[allow(clippy::result_large_err)]
async fn raw_receipt_at(
    server: &Server,
    evidence: &mut Evidence,
    op: &Operation,
    options: &Options<'_>,
    path: &[&str],
) -> Result<sender::Response, Failure<()>> {
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
    execute_raw(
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
        op,
        options,
        path,
        &[("page", "2")],
        RouteAuth::Bearer(&EvidenceSource::Token("toy-initial")),
        bytes::Bytes::new(),
        evidence,
    )
    .await
}

#[tokio::test]
async fn classified_error_proof_is_exact_and_recheckable() {
    let allowed = &[StatusCode::SERVICE_UNAVAILABLE];
    let cases = [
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
    ];
    for (label, body, status) in cases {
        let server = Server::start(vec![response(label, body)]);
        exit::scope(async {
            let mut evidence = Evidence::new();
            let original = classified_error(&server, &mut evidence, allowed, false).await;
            let remapped = crate::Error::new(ErrorClass::Api).retaining_response_proof(&original);
            let proof = remapped.classified_source().unwrap();
            let op = declaration();
            let target = |path: &str| url::Url::parse(&format!("{}{path}", server.origin)).unwrap();
            for different in ["/items/second?page=2", "/items/first?page=3"] {
                assert!(
                    proof
                        .for_target(status, op.id, "GET", op.template, &target(different))
                        .is_none()
                );
            }
            let guarded = proof
                .for_target(
                    status,
                    op.id,
                    "GET",
                    op.template,
                    &target("/items/first?page=2"),
                )
                .unwrap();
            assert!(guarded.recheck(&evidence).is_ok());
            evidence.add_secret(&Secret::new("later-canary"));
            assert!(
                exit::current_index()
                    .unwrap()
                    .admit(evidence.credentials(), false)
                    .is_some()
            );
            assert!(guarded.recheck(&evidence).is_err());
            let public = evidence.screen_public_error(remapped);
            assert!(public.classified_source().is_none());
            assert_eq!(
                absence::confirms_absence(&public, op.id, "GET", op.template),
                status == StatusCode::NOT_FOUND
            );
        })
        .await;
        assert_eq!(server.requests(), 1);
    }

    for (responses, expected_requests) in [
        (vec![response("404 Not Found", b"toy-initial")], 1),
        (vec![response("404 Not Found", &[b'x'; 101])], 1),
        (
            vec![Response::Http {
                status: "404 Not Found".into(),
                headers: vec![("Content-Length".into(), "25".into())],
                body: b"short".to_vec(),
            }],
            1,
        ),
        (
            vec![
                Response::Http {
                    status: "302 Found".into(),
                    headers: vec![
                        ("Location".into(), "/items/second?page=2".into()),
                        ("Content-Length".into(), "0".into()),
                    ],
                    body: Vec::new(),
                },
                response("404 Not Found", b"record missing"),
            ],
            2,
        ),
        (vec![response("502 Bad Gateway", b"{}")], 1),
    ] {
        let server = Server::start(responses);
        exit::scope(async {
            let error = classified_error(
                &server,
                &mut Evidence::new(),
                allowed,
                expected_requests == 2,
            )
            .await;
            assert!(error.classified_source().is_none());
        })
        .await;
        assert_eq!(server.requests(), expected_requests);
    }
}

fn request_identity() -> absence::RequestIdentity {
    let target = url::Url::parse("https://example.test/items/first?filter=second").unwrap();
    absence::RequestIdentity::new(
        ("test.guard", "items/{}"),
        &Method::GET,
        (&target, &["first"], false),
        &target,
        absence::ClassifiedMode::Json,
    )
}

#[test]
fn acknowledgement_conversion_refuses_declared_parents() {
    let evidence = Evidence::new();
    let legacy = CleanReceipt::new(
        b"{}",
        Screen::Clean.clean().unwrap(),
        request_identity().direct_identity().unwrap(),
        ReceiptPolicy::Guard,
    )
    .with_pool(evidence.receipt_pool())
    .guard("record-one".to_owned())
    .unwrap();
    assert!(
        legacy
            .acknowledged_id(|value| Some(value))
            .unwrap()
            .is_some()
    );
    let declared = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    assert!(
        legacy
            .with_proofs_of(&declared)
            .acknowledged_id(|value| Some(value))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn receipt_caps_refuse_before_body_copy_or_operand_capture() {
    use crate::wire::product::{
        guard::receipt_test_counts::COPY,
        output::{FieldScan, PublicOutput},
    };
    use std::cell::Cell;

    #[derive(Debug)]
    struct Recorded<'a>(&'a Cell<bool>);
    impl PublicOutput for Recorded<'_> {
        fn public_reflects(&self, _: &FieldScan<'_>, _: bool) -> bool {
            self.0.set(true);
            false
        }
    }

    exit::scope(async {
        let mut evidence = Evidence::new();
        let mut receipts: Vec<_> = (0..512)
            .map(|_| receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap())
            .collect();
        let recorded = Cell::new(false);
        let capture = || {
            CleanReceipt::new(
                b"{}",
                Screen::Clean.clean().unwrap(),
                request_identity().direct_identity().unwrap(),
                ReceiptPolicy::Guard,
            )
        };
        let before = COPY.with(Cell::get);
        assert!(
            capture()
                .guard_source(Recorded(&recorded), ReceiptClass::Ordinary, &evidence)
                .is_err()
        );
        let server = Server::start(vec![response("404 Not Found", b"missing")]);
        let error = classified_error(&server, &mut evidence, &[], false).await;
        assert!(error.detail::<RefusedGuard>().is_some());
        assert_eq!(server.requests(), 1);
        assert!(
            !recorded.get(),
            "operand capture ran after the pool had filled"
        );
        assert_eq!(
            COPY.with(Cell::get),
            before,
            "a refused receipt copied the body"
        );
        drop(receipts.pop());
        let accepted =
            capture().guard_source(Recorded(&recorded), ReceiptClass::Ordinary, &evidence);
        assert!(accepted.is_ok());
        assert!(recorded.get());
        assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_err());
    })
    .await;
}

#[test]
fn legacy_and_declared_receipts_share_byte_reservations() {
    let mut evidence = Evidence::new();
    let body = vec![b' '; 8 << 20];
    let mut declared: Vec<_> = (0..4)
        .map(|_| receipt(&evidence, ReceiptClass::Page, &body).unwrap())
        .collect();
    for _ in 0..4 {
        assert!(evidence.keep_guard_for_test("test.guard", &body));
    }
    assert!(!evidence.keep_guard_for_test("test.guard", b"{}"));
    assert!(receipt(&evidence, ReceiptClass::Page, b"{}").is_err());
    let alias = Guarded::latest((), &evidence).unwrap();
    evidence.discard_guards_after(0);
    drop(declared.pop());
    for _ in 0..4 {
        declared.push(receipt(&evidence, ReceiptClass::Page, &body).unwrap());
    }
    assert!(receipt(&evidence, ReceiptClass::Page, b"{}").is_err());
    drop(alias);
    assert!(receipt(&evidence, ReceiptClass::Page, &body).is_ok());
}

#[test]
fn legacy_error_witness_drops_the_expanded_target() {
    let identity = request_identity();
    let target = identity.target_owner();
    let witness = identity.direct().unwrap();
    drop(identity);
    let evidence = Evidence::new();
    let error = evidence
        .screen_public_error(crate::Error::new(ErrorClass::NotFound).with_outer_detail(witness));
    assert!(
        error
            .internal_detail::<absence::CleanRequest>()
            .unwrap()
            .matches("test.guard", "GET", "items/{}")
    );
    assert!(
        target.upgrade().is_none(),
        "a public witness kept the expanded target alive"
    );
}

#[test]
fn sparse_membership_and_declared_rechecks_meter_setup() {
    use crate::wire::product::{
        evidence::SigninManifest, guard::receipt_test_counts::LEGACY_SETUP,
        response::index::MAX_ROOTS,
    };

    let values = selected(&["sparse-canary"]);
    let manifest = SigninManifest::new(&values).unwrap();
    let mut imported = sender::SentCredentials::default();
    imported.import_manifest(&manifest).unwrap();
    let index = imported.shared_index();
    let budget = ScanBudget::new(0);
    assert!(budget.charge(budget.remaining() - MAX_ROOTS));
    assert!(
        imported.receipt_membership(&index, &budget).is_none(),
        "sparse membership bypassed its traversal charge"
    );
    let evidence = Evidence::from_credentials(&imported);
    let guard = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    let before = LEGACY_SETUP.with(std::cell::Cell::get);
    assert!(recheck(&guard, &imported));
    assert_eq!(LEGACY_SETUP.with(std::cell::Cell::get), before);
}
