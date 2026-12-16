use super::{BodyMatcher, ScanBudget, Screen, SentCredentials, classify};
use crate::{
    Secret, WriteDispatch,
    wire::product::{evidence::Evidence, exit, redirect::Retry},
};

pub(in crate::wire::product) const CAP: usize = 8 << 20;

pub(in crate::wire::product) fn credential_limit_fixture() -> SentCredentials {
    SentCredentials::matcher_limit_fixture()
}

pub(in crate::wire::product) fn bulk(len: usize, varied: bool) -> String {
    let pattern = if varied {
        "quiet public text !; ^=? ordinary public data"
    } else {
        "!"
    };
    let mut value = pattern.repeat(len / pattern.len());
    value.push_str(&pattern[..len % pattern.len()]);
    value
}

fn json_body() -> String {
    format!("{{\"payload\":\"{}\"}}", bulk(CAP - 14, true))
}

#[test]
fn capped_body_opaque_discovery_and_absence_are_clean() {
    let credentials = credential_limit_fixture();
    let evidence = Evidence::from_credentials(&credentials);
    let body = json_body();
    assert_eq!(body.len(), CAP);
    assert_eq!(evidence.peer_body_screen(body.as_bytes()), Screen::Clean);
    assert_eq!(
        evidence.not_found_body_screen(body.as_bytes()),
        Screen::CleanNotFound
    );
    let opaque = bulk(CAP, false);
    assert!(!evidence.text_reflects(&opaque));
    assert_eq!(
        evidence.opaque_body_screen(opaque.as_bytes()),
        Screen::Clean
    );
    let stream = format!("{{\"payload\":\"{}\"}}\n[]", bulk(CAP - 17, true));
    assert_eq!(stream.len(), CAP);
    assert_eq!(
        evidence.discovery_body_screen(stream.as_bytes(), true),
        Screen::Clean
    );
    let forbidden = classify(
        "test",
        http::StatusCode::FORBIDDEN,
        bytes::Bytes::from_static(br#"{"code":"Denied","message":"ordinary refusal"}"#),
        &[],
        (true, false, Retry::Once),
        &credentials,
    )
    .unwrap_err();
    assert!(forbidden.api_error().unwrap().message() == "ordinary refusal");
}

#[test]
fn capped_redaction_keeps_the_projection_after_verification() {
    let credentials = credential_limit_fixture();
    let evidence = Evidence::from_credentials(&credentials);
    let payload = bulk(CAP, true);
    let reflected = credentials.values()[0].expose_secret();
    let mut projection = serde_json::json!({"payload": payload, "reflected": reflected});
    assert!(evidence.redact(&mut projection));
    assert!(projection["reflected"] == "<redacted>");
    assert!(projection["payload"].as_str().unwrap().len() == CAP);
    assert!(!evidence.serialized_output_reflects(&projection));
}

#[tokio::test]
async fn capped_typed_output_passes_serialization_and_both_debug_forms() {
    let credentials = credential_limit_fixture();
    let text = bulk(CAP, true);
    let output = exit::finish!("", async {
        exit::observe_sent(&credentials);
        Ok(text)
    })
    .unwrap();
    assert_eq!(output.len(), CAP);
}

#[tokio::test]
async fn full_credential_index_allows_clean_error_detail_and_private_value() {
    let credentials = credential_limit_fixture();
    let failure = exit::finish!("", async {
        exit::observe_sent(&credentials);
        Err::<(), _>(crate::Failure::new(
            crate::Error::new(crate::ErrorClass::Api)
                .with_detail(crate::RecoveryAdvice::new("ordinary refusal")),
            None,
            WriteDispatch::NotSent,
        ))
    })
    .unwrap_err();
    assert!(
        failure
            .error()
            .detail::<crate::RecoveryAdvice>()
            .unwrap()
            .message()
            == "ordinary refusal"
    );
    super::super::exit::scope(async {
        exit::observe_sent(&credentials);
        assert!(exit::private_safe(&Secret::new("private result follows")));
    })
    .await;
}

#[test]
fn exhaustion_in_one_view_stops_later_views_even_on_empty_input() {
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-secret")]);
    let filtered = credentials.transport_only();
    let budget = ScanBudget::new(0);
    let first = BodyMatcher::shared(&credentials, &budget);
    let second = BodyMatcher::shared(&filtered, &budget);
    assert!(budget.charge(budget.remaining() - 1));
    assert_eq!(first.scan(b"ordinary", false), Screen::Indeterminate);
    assert_eq!(second.scan(b"", false), Screen::Indeterminate);
    assert!(!budget.credit(100));
    let empty = SentCredentials::default();
    super::with_budget(&budget, || assert!(empty.text_reflects("")));
}

#[test]
fn nested_transform_limit_withholds_the_input_without_exhausting_the_budget() {
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-secret")]);
    let bytes = b"%252541";
    let matcher = BodyMatcher::new(&credentials, bytes.len());
    assert_eq!(matcher.scan(bytes, false), Screen::Indeterminate);
    assert_eq!(matcher.scan(b"ordinary", false), Screen::Clean);
}

#[tokio::test]
async fn kept_indeterminate_field_prevents_projection_release() {
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-token")]);
    let failure = exit::finish!("", async {
        exit::observe_sent(&credentials);
        let mut body = serde_json::json!({"discarded": "toy-token", "kept": "%252541"});
        body.as_object_mut().unwrap().remove("discarded");
        Ok(body)
    })
    .unwrap_err();
    assert!(failure.partial().is_none());
}

fn boundary(allowance: usize, decide: impl Fn(&ScanBudget) -> bool) {
    let budget = ScanBudget::new(allowance);
    let before = budget.remaining();
    assert!(decide(&budget));
    let spent = before - budget.remaining();
    assert!(spent > 0);
    for short in [0, 1] {
        let budget = ScanBudget::new(allowance);
        assert!(budget.charge(before - spent + short));
        assert_eq!(decide(&budget), short == 0);
    }
}

#[test]
fn body_and_alternate_views_refuse_when_one_unit_short() {
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-token")]);
    let body = br#"{"projectId":"prj-public","count":123}"#;
    fn peer(matcher: &BodyMatcher<'_>, body: &[u8], value: bool) -> Screen {
        Evidence::screen_peer_with(matcher, body, body, value)
    }
    fn discovery(matcher: &BodyMatcher<'_>, body: &[u8], value: bool) -> Screen {
        Evidence::screen_discovery_with(matcher, body, body, value)
    }
    fn not_found(matcher: &BodyMatcher<'_>, body: &[u8], _: bool) -> Screen {
        Evidence::screen_not_found_with(matcher, body, body)
    }
    for decide in [
        peer as fn(&BodyMatcher<'_>, &[u8], bool) -> Screen,
        discovery,
        not_found,
    ] {
        boundary(body.len(), |budget| {
            decide(&BodyMatcher::shared(&credentials, budget), body, true).is_clean()
        });
    }
    boundary(body.len(), |budget| {
        let matcher = BodyMatcher::shared(&credentials, budget);
        matcher.scan(body, false).is_clean() && matcher.scan(b"123", true).is_clean()
    });
}

#[test]
fn guard_proof_and_operand_use_the_last_work_unit() {
    use crate::wire::product::{
        absence::{ClassifiedMode, RequestIdentity},
        guard::{CleanReceipt, ReceiptClass, ReceiptPolicy},
    };
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-token")]);
    let evidence = Evidence::from_credentials(&credentials);
    let body = br#"{"projectId":"prj-public"}"#;
    let field = "kept public value";
    let target = url::Url::parse("https://example.test/projects").unwrap();
    let request = RequestIdentity::new(
        ("test.guard", "projects"),
        &http::Method::GET,
        (&target, &[], false),
        &target,
        ClassifiedMode::Json,
    )
    .direct_identity()
    .unwrap();
    let guarded = CleanReceipt::new(
        body,
        Screen::Clean.clean().unwrap(),
        request,
        ReceiptPolicy::Guard,
    )
    .guard_source(field, ReceiptClass::Ordinary, &evidence)
    .unwrap();
    let proof = guarded.sources().unwrap().receipts().next().unwrap();
    assert!(credentials.prepare_matcher().is_some());
    boundary(body.len() + field.len(), |budget| {
        let filtered = credentials.guard_credentials();
        proof
            .check(&BodyMatcher::for_receipt(&filtered, budget))
            .is_none()
    });
}

#[test]
fn classifier_withholds_peer_text_after_shared_work_is_spent() {
    let credentials = SentCredentials::for_test(vec![Secret::new("toy-token")]);
    let body = bytes::Bytes::from_static(br#"{"code":"Denied","message":"ordinary refusal"}"#);
    let budget = ScanBudget::new(body.len());
    assert!(budget.charge(budget.remaining() - 16));
    let error = super::with_budget(&budget, || {
        classify(
            "test",
            http::StatusCode::FORBIDDEN,
            body,
            &[],
            (true, false, Retry::Once),
            &credentials,
        )
    })
    .unwrap_err();
    assert!(error.api_error().unwrap().message().is_empty());
}
