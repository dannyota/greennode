use super::*;
use crate::wire::product::guard::receipt_test_counts::{COPY, MASK};
use std::cell::Cell;

#[test]
fn legacy_and_declared_receipts_share_ordinary_slots() {
    let mut evidence = Evidence::new();
    for _ in 0..511 {
        assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
    }
    let declared = receipt(&evidence, ReceiptClass::Ordinary, b"{}").unwrap();
    assert!(receipt(&evidence, ReceiptClass::Page, b"{}").is_ok());
    assert!(!evidence.keep_guard_for_test("test.guard", b"{}"));
    drop(declared);
    assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
}

#[tokio::test]
async fn legacy_guard_read_reserves_before_copying_the_body() {
    let server = Server::start(vec![response("200 OK", b"{}")]);
    let mut operation = declaration();
    operation.reflection = Reflection::Guard;
    exit::scope(async {
        let mut evidence = Evidence::new();
        let body = vec![b' '; 8 << 20];
        for _ in 0..8 {
            assert!(evidence.keep_guard_for_test("test.guard", &body));
        }
        let before = COPY.with(Cell::get);
        let error = call_evidence(
            &server,
            &operation,
            &Options::DEFAULT,
            "first",
            "fixture-bearer",
            &mut evidence,
        )
        .await
        .unwrap_err();
        assert!(error.error().detail::<RefusedGuard>().is_some());
        assert_eq!(
            COPY.with(Cell::get),
            before,
            "a refused legacy read copied its body"
        );
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn failed_guard_decode_releases_its_receipt_slot() {
    let server = Server::start(vec![response("200 OK", b""), response("200 OK", b"{}")]);
    let mut operation = declaration();
    operation.reflection = Reflection::Guard;
    let mut evidence = Evidence::new();
    for _ in 0..511 {
        assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
    }
    let failure = call_evidence(
        &server,
        &operation,
        &Options::DEFAULT,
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
    assert_eq!(evidence.guard_checkpoint(), 511);
    assert!(
        call_evidence(
            &server,
            &operation,
            &Options::DEFAULT,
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
async fn cached_legacy_receipt_imports_charge_once_per_operation() {
    let mut original = Evidence::new();
    assert!(original.keep_guard_for_test("test.guard", &vec![b' '; (32 << 20) + 1]));
    let cached = Guarded::latest((), &original)
        .unwrap()
        .into_cached_legacy()
        .unwrap();
    drop(original);
    exit::scope(async {
        let mut left = Evidence::new();
        let mut right = Evidence::new();
        assert!(cached.retain(&mut left).is_ok());
        assert!(
            cached.retain(&mut right).is_ok(),
            "the same cached receipt was charged twice in this scope"
        );
        assert!(receipt(&right, ReceiptClass::Page, &vec![b' '; 32 << 20]).is_err());
        drop(left);
        assert!(receipt(&right, ReceiptClass::Page, &vec![b' '; 32 << 20]).is_err());
        drop(right);
        assert!(receipt(&Evidence::new(), ReceiptClass::Page, &vec![b' '; 32 << 20]).is_ok());
    })
    .await;
}

#[tokio::test]
async fn detached_cache_releases_the_producing_scopes_last_reference() {
    exit::scope(async {
        let mut producer = Evidence::new();
        assert!(producer.keep_guard_for_test("test.guard", &vec![b' '; 8 << 20]));
        let cached = Guarded::latest((), &producer)
            .unwrap()
            .into_cached_legacy()
            .unwrap();
        let consumer = Evidence::new();
        let body = vec![b' '; 8 << 20];
        let mut pages: Vec<_> = (0..7)
            .map(|_| receipt(&consumer, ReceiptClass::Page, &body).unwrap())
            .collect();
        assert!(receipt(&consumer, ReceiptClass::Page, &body).is_err());
        drop(producer);
        pages.push(receipt(&consumer, ReceiptClass::Page, &body).unwrap());
        assert!(cached.retain(&mut Evidence::new()).is_err());
        drop(pages.pop());
        assert!(cached.retain(&mut Evidence::new()).is_ok());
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
async fn receipt_regression_failed_raw_projection_releases_the_pending_slot() {
    let server = Server::start(vec![response("200 OK", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        for _ in 0..511 {
            assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
        }
        let mut op = declaration();
        op.reflection = Reflection::Guard;
        let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_err());
        let decoded =
            reply.decode_projection(|_| Err::<(), _>(Box::new(crate::Error::new(ErrorClass::Api))));
        assert!(decoded.is_err());
        drop(reply);
        assert_eq!(evidence.guard_checkpoint(), 511);
        assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn receipt_regression_failed_preflight_releases_untransferred_reads() {
    let mut evidence = Evidence::new();
    for _ in 0..511 {
        assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
    }
    let failed = Guarded::<()>::read_preflight(
        &mut evidence,
        async |evidence| {
            assert!(evidence.keep_guard_for_test("test.guard", b"{}"));
            Err(Box::new(crate::Error::new(ErrorClass::NotFound)))
        },
        std::convert::identity,
    )
    .await;
    assert!(
        failed
            .err()
            .is_some_and(|error| error.class() == ErrorClass::NotFound)
    );
    assert_eq!(evidence.guard_checkpoint(), 511);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
}
