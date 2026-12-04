use super::*;

fn acknowledgement(evidence: &Evidence) -> crate::wire::product::guard::AcknowledgedId {
    CleanReceipt::new(
        b"{}",
        Screen::Clean.clean().unwrap(),
        request_identity(),
        ReceiptPolicy::Guard,
    )
    .with_pool(evidence.receipt_pool())
    .bind_id("order-1")
    .unwrap()
}

#[test]
fn a_kept_order_acknowledgement_releases_its_receipt_slot() {
    let evidence = Evidence::new();
    let _held: Vec<_> = (0..511)
        .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
        .collect();
    let acknowledged = acknowledgement(&evidence);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_err());
    let kept = acknowledged.detach().unwrap();
    drop(acknowledged);
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    assert_eq!(kept.recheck(&evidence).ok(), Some("order-1"));
}

#[test]
fn a_detached_acknowledgement_keeps_its_revocation() {
    let evidence = Evidence::new();
    let kept = acknowledgement(&evidence).detach().unwrap();
    let copy = kept.clone();
    let mut reflecting = Evidence::new();
    reflecting.add_secret(&Secret::new("order-1"));
    assert!(kept.recheck(&reflecting).is_err());
    assert!(copy.recheck(&Evidence::new()).is_err());
}

#[test]
fn a_recheck_without_a_receipt_slot_revokes_every_copy() {
    let evidence = Evidence::new();
    let kept = acknowledgement(&evidence).detach().unwrap();
    let copy = kept.clone();
    let mut held = Vec::new();
    while let Some(receipt) = evidence.retain_test_receipt("test.guard", b"{}") {
        held.push(receipt);
    }
    assert!(kept.recheck(&evidence).is_err());
    held.clear();
    assert!(receipt(&evidence, ReceiptClass::Ordinary, b"{}").is_ok());
    assert!(copy.recheck(&evidence).is_err());
}
