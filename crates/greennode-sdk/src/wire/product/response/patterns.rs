#[test]
fn pinned_spellings_match_at_input_boundaries() {
    let credentials = super::SentCredentials::for_test(vec![crate::Secret::new("toy-secret")]);
    for spelling in [
        "toy-secret",
        "TOY-SECRET",
        "746f792d736563726574",
        "dG95LXNlY3JldA==",
    ] {
        for input in [
            format!("{spelling}!"),
            format!("!{spelling}"),
            format!("!{spelling}!"),
        ] {
            assert_eq!(
                super::BodyMatcher::new(&credentials, input.len()).scan(input.as_bytes(), false),
                super::Screen::Reflected
            );
        }
    }
    assert_eq!(
        super::BodyMatcher::new(&credentials, 13).scan(b"ordinary text", false),
        super::Screen::Clean
    );
}
