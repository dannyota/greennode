use super::{go_equal_fold, go_lower, go_quote, go_upper, unescape_html};
use serde::Deserialize;

#[derive(Deserialize)]
struct Pair {
    #[serde(rename = "in")]
    input: String,
    out: String,
}

#[test]
fn case_mapping_matches_go() {
    assert_eq!(go_upper("straße"), "STRAßE");
    assert_eq!(go_lower("İK"), "ik");
    assert!(go_equal_fold("ſK", "Sk"));
    assert!(!go_equal_fold("ß", "ss"));
}

#[test]
fn ascii_lowercase_projection_matches_go_corpus() {
    for pair in pairs(include_str!("../../tests/fixtures/go_text/lower.json")) {
        let mut input = pair.input.chars();
        let Some(ch) = input.next() else { continue };
        if input.next().is_some() {
            continue;
        }
        let expected = pair.out.as_bytes();
        let expected = (expected.len() == 1 && expected[0].is_ascii()).then(|| expected[0]);
        assert_eq!(super::go_lower_ascii(ch), expected);
    }
    assert_eq!(super::ascii_lowercase_for_key('É'), 'É');
    assert_eq!(super::ascii_lowercase_for_key('K'), 'k');
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md requires testing the independent full-lowercase form"
)]
fn credential_key_forms_match_independent_corpus_normalizations() {
    for pair in pairs(include_str!("../../tests/fixtures/go_text/lower.json")) {
        let expected_full: String = pair
            .input
            .chars()
            .flat_map(char::to_lowercase)
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let expected_folded: String = pair
            .out
            .chars()
            .map(super::go_simple_fold)
            .map(super::go_lower_char)
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let (full, folded) = super::credential_key_forms(pair.input.as_bytes());
        assert!(
            full.as_str() == expected_full && folded.as_str() == expected_folded,
            "credential key forms differed"
        );
    }
    let (full, folded) = super::credential_key_forms(b"CLIENT\xffSECRET");
    assert!(
        full.as_str() == "clientsecret" && folded.as_str() == "clientsecret",
        "invalid UTF-8 handling differed"
    );
}

#[test]
fn case_corpus_matches_go() {
    for pair in pairs(include_str!("../../tests/fixtures/go_text/upper.json")) {
        assert_eq!(go_upper(&pair.input), pair.out);
    }
    for pair in pairs(include_str!("../../tests/fixtures/go_text/lower.json")) {
        assert_eq!(go_lower(&pair.input), pair.out);
    }
    for pair in pairs(include_str!("../../tests/fixtures/go_text/fold.json")) {
        assert!(go_equal_fold(&pair.input, &pair.out));
    }
}

fn pairs(text: &str) -> Vec<Pair> {
    serde_json::from_str(text).unwrap()
}

#[test]
fn html_unescape_matches_go() {
    let corpus = pairs(include_str!(
        "../../tests/fixtures/go_text/html_unescape.json"
    ));
    assert!(corpus.len() > 4000);
    for pair in corpus {
        assert_eq!(unescape_html(&pair.input), pair.out, "{:?}", pair.input);
    }
}

#[test]
fn quote_matches_go() {
    let corpus = pairs(include_str!("../../tests/fixtures/go_text/quote.json"));
    assert!(corpus.len() > 30);
    for pair in corpus {
        assert_eq!(go_quote(&pair.input), pair.out, "{:?}", pair.input);
    }
}

#[test]
fn equal_fold_corpus_matches_go() {
    #[derive(Deserialize)]
    struct Case {
        left: String,
        right: String,
        equal: bool,
    }
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../tests/fixtures/go_text/equal_fold.json")).unwrap();
    for case in cases {
        assert_eq!(go_equal_fold(&case.left, &case.right), case.equal);
    }
}
