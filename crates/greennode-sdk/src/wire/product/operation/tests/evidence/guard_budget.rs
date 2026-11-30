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
        evidence.keep_cached_check(
            if keep_receipt { 0 } else { RECEIPT.len() },
            move |_, budget| {
                allowance
                    .lock()
                    .unwrap()
                    .push(budget.spent() + budget.remaining());
                None
            },
        );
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
    guard::{Guarded, Proof, ReceiptClass, SourceSet},
    response::{ScanBudget, Screen},
};

fn receipt(
    evidence: &Evidence,
    class: ReceiptClass,
    body: &[u8],
) -> Result<Guarded<()>, Box<crate::Error>> {
    Guarded::from_source(
        (),
        Proof::new("test.guard", body, Screen::Clean.clean().unwrap()),
        class,
        evidence,
    )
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
    use crate::wire::product::guard::{CleanReceipt, ReceiptPolicy};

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
        &target,
        &target,
        absence::ClassifiedMode::Json,
    )
    .direct()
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
    let clients = sender::Clients {
        pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
        one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone())).unwrap(),
    };
    let (ctx, _) = crate::RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let base = crate::endpoint::Base::parse(&server.origin).unwrap();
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
        &Options::DEFAULT,
        &["first"],
        &[("page", "2")],
        RouteAuth::Bearer(&EvidenceSource::Token("toy-initial")),
        bytes::Bytes::new(),
        evidence,
    )
    .await;
    match reply {
        Ok(reply) => *reply
            .classify_with_source(op.id, op.success, (true, false, op.retry), allow, evidence)
            .unwrap_err(),
        Err(failure) => failure.into_parts().0,
    }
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
