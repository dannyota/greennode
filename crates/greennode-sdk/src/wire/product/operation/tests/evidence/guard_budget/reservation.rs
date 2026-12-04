use super::*;
use crate::wire::product::guard::receipt_test_counts::MASK;
use std::cell::Cell;

#[tokio::test]
async fn failed_guard_decode_releases_its_receipt_slot() {
    let server = Server::start(vec![response("200 OK", b""), response("200 OK", b"{}")]);
    let mut operation = declaration();
    operation.reflection = Reflection::Guard;
    let mut evidence = Evidence::new();
    let _held: Vec<_> = (0..511)
        .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
        .collect();
    let empty = SourceSet::default();
    let failure = call_evidence(
        &server,
        &operation,
        &Options::with_sources(&empty),
        "first",
        "fixture-bearer",
        &mut evidence,
    )
    .await
    .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<super::super::DecodeFailure>()
            .is_some()
    );
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    assert!(
        call_evidence(
            &server,
            &operation,
            &Options::with_sources(&empty),
            "second",
            "fixture-bearer",
            &mut evidence,
        )
        .await
        .is_ok()
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn cached_receipt_imports_charge_once_per_operation() {
    let original = Evidence::new();
    let cached = original
        .retain_test_receipt("test.guard", &vec![b' '; (32 << 20) + 1])
        .unwrap()
        .into_cached_proof()
        .unwrap();
    drop(original);
    exit::scope(async {
        let left = Evidence::new();
        let right = Evidence::new();
        let left_sources = cached.sources(&left).unwrap();
        let right_sources = cached
            .sources(&right)
            .expect("the same cached receipt was charged twice in this scope");
        assert!(receipt(&right, ReceiptClass::Page, &vec![b' '; 32 << 20]).is_err());
        drop(left_sources);
        drop(left);
        assert!(receipt(&right, ReceiptClass::Page, &vec![b' '; 32 << 20]).is_err());
        drop(right_sources);
        drop(right);
        assert!(receipt(&Evidence::new(), ReceiptClass::Page, &vec![b' '; 32 << 20]).is_ok());
    })
    .await;
}

#[tokio::test]
async fn detached_cache_releases_the_producing_scopes_last_reference() {
    exit::scope(async {
        let producer = Evidence::new();
        let held = producer
            .retain_test_receipt("test.guard", &vec![b' '; 8 << 20])
            .unwrap();
        let cached = held.clone().into_cached_proof().unwrap();
        let consumer = Evidence::new();
        let body = vec![b' '; 8 << 20];
        let mut pages: Vec<_> = (0..7)
            .map(|_| receipt(&consumer, ReceiptClass::Page, &body).unwrap())
            .collect();
        assert!(receipt(&consumer, ReceiptClass::Page, &body).is_err());
        drop(held);
        drop(producer);
        pages.push(receipt(&consumer, ReceiptClass::Page, &body).unwrap());
        assert!(cached.sources(&Evidence::new()).is_err());
        drop(pages.pop());
        assert!(cached.sources(&Evidence::new()).is_ok());
    })
    .await;
}

#[test]
fn source_setup_debits_before_initializing_the_index_or_masks() {
    use crate::wire::product::response::index::MAX_ROOTS;

    let evidence = Evidence::new();
    let guard = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    let credentials = evidence.credentials();
    let index = credentials.shared_index();
    let budget = ScanBudget::new(0);
    assert!(!budget.charge(budget.remaining() + 1));
    let generation = index.generation();
    assert!(exit::check_sources(guard.sources().unwrap(), credentials, &budget).is_err());
    let index_untouched = index.generation() == generation;

    let index = crate::wire::product::evidence::SharedIndex::seeded();
    let budget = ScanBudget::new(0);
    assert!(budget.charge(budget.remaining() - MAX_ROOTS));
    let before = MASK.with(Cell::get);
    let refused = credentials.receipt_membership(&index, &budget).is_none();
    let masks_untouched = MASK.with(Cell::get) == before;
    assert_eq!(
        (index_untouched, refused, masks_untouched),
        (true, true, true)
    );
}

#[tokio::test]
async fn the_live_guard_receipt_limit_fails_closed_and_retirement_frees_space() {
    let server = Server::start(vec![response("200 OK", b"{}"), response("200 OK", b"{}")]);
    let mut evidence = Evidence::new();
    let kept = evidence.retain_test_receipt("test", b"{}").unwrap();
    let mut retired: Vec<_> = (1..512)
        .map(|_| evidence.retain_test_receipt("test", b"{}").unwrap())
        .collect();
    let mut op = declaration();
    op.reflection = Reflection::Guard;
    let first = raw_receipt(&server, &mut evidence, &op).await.unwrap();
    let refused = first
        .clean_receipt()
        .unwrap()
        .guard_source((), ReceiptClass::Ordinary, &evidence)
        .err()
        .unwrap();
    assert!(refused.detail::<RefusedGuard>().is_some());
    retired.clear();
    assert!(evidence.credentials().text_reflects("toy-initial"));
    let second = raw_receipt(&server, &mut evidence, &op).await.unwrap();
    let retained =
        second
            .clean_receipt()
            .unwrap()
            .guard_source((), ReceiptClass::Ordinary, &evidence);
    assert!(retained.is_ok());
    drop(kept);
    assert_eq!(server.requests(), 2);
}
