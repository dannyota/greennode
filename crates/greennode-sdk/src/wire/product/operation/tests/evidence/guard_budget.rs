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
