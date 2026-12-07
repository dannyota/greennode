use super::*;

#[test]
fn subnet_confirmation_refuses_terminal_receipt_failure() {
    let clean = Error::from_api(ApiError::without_fallback(
        "network.DeleteSubnet",
        None,
        SafeText::new("", &[]),
        SafeText::new("", &[]),
        true,
    ));
    assert!(can_confirm(&clean));
    let refused = clean.with_outer_detail(operation::DecodeFailure);
    assert!(!can_confirm(&refused));
}
