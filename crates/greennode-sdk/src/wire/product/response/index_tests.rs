use super::index::{Candidate, Index, Selector, Source};
use super::matching::{BLOCK, MatchContext};
use super::{Screen, matching::BodyMatcher};
use crate::{Secret, wire::product::sender::SentCredentials};

mod property;

const WORK: usize = 1 << 29;

fn ample_work() -> usize {
    WORK
}

fn seeded_index() -> Index {
    Index::with_entropy(|seed| {
        for (index, byte) in seed.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(71).wrapping_add(31);
        }
        Ok(())
    })
    .unwrap()
}

fn raw_index(values: &[&str]) -> Index {
    let mut index = seeded_index();
    for value in values {
        index.append(&[Candidate::new(value, Source::Raw)]).unwrap();
    }
    index
}

fn compare(values: &[&str], cases: &[(&[u8], bool, bool)]) {
    let index = raw_index(values);
    let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let view = index.view(&view_selection);
    for (case, &(input, decoded, strict)) in cases.iter().enumerate() {
        let expected = Some(property::reference(input, values, decoded, strict));
        assert_eq!(
            view.forms(input, decoded, strict, &mut ample_work()),
            expected,
            "case {case}"
        );
        let exact = values.iter().any(|value| {
            !value.is_empty()
                && input
                    .windows(value.len())
                    .any(|window| window == value.as_bytes())
        });
        assert_eq!(
            view.raw(input, &mut ample_work()),
            Some(exact),
            "exact case {case}"
        );
    }
}

#[test]
fn index_agrees_at_body_ends_and_old_block_boundaries() {
    let mut body = vec![b'x'; 3 * BLOCK];
    compare(&["toy-secret"], &[(&body, false, false)]);
    for spelling in [
        "toy-secret",
        "TOY-SECRET",
        "746f792d736563726574",
        "dG95LXNlY3JldA==",
    ] {
        for start in [0, 2 * BLOCK - 2, body.len() - spelling.len()] {
            let end = start + spelling.len();
            body[start..end].copy_from_slice(spelling.as_bytes());
            compare(&["toy-secret"], &[(&body, false, false)]);
            body[start..end].fill(b'x');
        }
    }
}

#[test]
fn index_agrees_on_error_text_and_exact_numeric_spelling() {
    let value = "1E3";
    let credentials = SentCredentials::for_test(vec![Secret::new(value)]);
    let matcher = BodyMatcher::with_work(&credentials, WORK);
    for (text, expected) in [
        ("1E3", true),
        ("1000", false),
        ("CLİENT_SECRET: x", true),
        ("Unauthorized", false),
    ] {
        assert_eq!(
            matcher.scan_context(text.as_bytes(), MatchContext::ErrorText),
            if expected {
                Screen::Reflected
            } else {
                Screen::Clean
            },
        );
    }
}

#[test]
fn index_agrees_on_short_encodings_and_decoded_literal_eligibility() {
    compare(
        &["jkl"],
        &[
            (b"6A6b6C", false, false),
            (b"id=6A6b6C;", false, false),
            (b"prefix-6A6b6C-suffix", false, false),
            (b"prefix6A6b6Csuffix", false, false),
            (b"prefix6A6b6Csuffix", false, true),
            (b"1236A6b6C9", false, false),
            (b"jkl", true, false),
            (b"jkl", true, true),
        ],
    );
    compare(
        &["1"],
        &[
            (b"AMQP connection failed", false, false),
            (b"code=MQ;", false, false),
            (b"code=MQ==;", false, false),
        ],
    );
    compare(
        &["ab>de"],
        &[
            (b"group-YWI+ZGU-tail", false, false),
            (b"group-YWI-ZGU-tail", false, false),
            (b"path/YWI-ZGU/next", false, false),
            (b"path/YWI+ZGU/next", false, false),
            (b"groupYWI+ZGU=tail", false, false),
            (b"ab>de", true, false),
        ],
    );
    for secret in ["abcde", "abcd"] {
        let encoded = data_encoding::BASE64.encode(format!("xyz{secret}").as_bytes());
        compare(&[secret], &[(encoded.as_bytes(), false, false)]);
    }
}

#[test]
fn index_agrees_on_aligned_base64_and_multiline_parts() {
    for secret in ["toy-token", "483920", "toy-ÿ-secret", "Basic toy-token"] {
        for encoding in [
            data_encoding::BASE64,
            data_encoding::BASE64_NOPAD,
            data_encoding::BASE64URL,
            data_encoding::BASE64URL_NOPAD,
        ] {
            for prefix in ["", "x", "xx"] {
                for suffix in ["", "suffix"] {
                    let encoded = encoding.encode(format!("{prefix}{secret}{suffix}").as_bytes());
                    let text = format!("token={encoded};");
                    compare(&[secret], &[(text.as_bytes(), false, false)]);
                }
            }
        }
    }
    compare(
        &["\r\n  toy-line-value\r\nother-line\r\n  tiny  \n"],
        &[
            (b"toy-line-value", false, false),
            (b"OTHER-LINE", false, false),
            (b"tiny", false, false),
            (b"6f746865722d6c696e65", false, false),
        ],
    );
}

#[test]
fn index_preserves_existing_normalized_form_matches() {
    for (value, body, expected) in [
        ("Toy-key", b"%54\\u006fy-key".as_slice(), Screen::Reflected),
        (
            "toy\u{2028}secret",
            b"toy\\u20\x0028secret".as_slice(),
            Screen::Reflected,
        ),
        (
            "a\\uD800b",
            b"\\u0061\\uD800\\u0062".as_slice(),
            Screen::Reflected,
        ),
        (
            "😀\nb",
            b"\\uD83D\\uDE00\\n\\u0062".as_slice(),
            Screen::Reflected,
        ),
        ("toy-token", b"%252541".as_slice(), Screen::Indeterminate),
        ("toy-token", b"Unauthorized".as_slice(), Screen::Clean),
    ] {
        check_transforms(value, body, expected);
    }
    let value = "toy-ÿ-secret";
    for encoding in [
        data_encoding::BASE64,
        data_encoding::BASE64_NOPAD,
        data_encoding::BASE64URL,
        data_encoding::BASE64URL_NOPAD,
    ] {
        for (input, expected) in [
            (value.as_bytes(), Screen::Reflected),
            (
                b"ordinary text of sufficient length".as_slice(),
                Screen::Clean,
            ),
        ] {
            let mut text = encoding.encode(input);
            for _ in 0..2 {
                text = encoding.encode(text.as_bytes());
            }
            check_transforms(value, text.as_bytes(), expected);
        }
    }
}

#[test]
fn unicode_spans_use_original_byte_offsets_and_go_escapes() {
    let mut index = seeded_index();
    index
        .append(&[
            Candidate::new("toy-history-ſ", Source::Raw),
            Candidate::new("toy<\"\npath\u{2028}", Source::Raw),
        ])
        .unwrap();
    let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let view = index.view(&view_selection);
    let text = "éTOY-HISTORY-S雪";
    let super::index::HistoryMatch::Spans(spans) =
        view.history_spans(text, &mut ample_work()).unwrap()
    else {
        panic!("expected spans")
    };
    assert_eq!(spans, std::slice::from_ref(&(2..15)));
    let escaped = "éTOY\\u003C\\\"\\NPATH\\u2028雪";
    let super::index::HistoryMatch::Spans(spans) =
        view.history_spans(escaped, &mut ample_work()).unwrap()
    else {
        panic!("expected spans")
    };
    assert_eq!(spans, std::slice::from_ref(&(2..escaped.len() - 3)));
}

#[test]
fn rejected_batch_preserves_published_roots_and_roles() {
    let mut index = seeded_index();
    let original = "Bearer toy-transport";
    index
        .append(&[Candidate::new(original, Source::Wire)])
        .unwrap();
    let full_raw = "x".repeat(262_144);
    assert!(
        index
            .append(&[
                Candidate::new(original, Source::Raw),
                Candidate::new(&full_raw, Source::Raw)
            ])
            .is_err()
    );
    let all_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let all = index.view(&all_selection);
    assert_eq!(all.raw(original.as_bytes(), &mut ample_work()), Some(true));
    assert_eq!(all.raw(full_raw.as_bytes(), &mut ample_work()), Some(false));
    let raw_selection = index
        .select(Selector::only(Source::Raw), &mut ample_work())
        .unwrap();
    let raw = index.view(&raw_selection);
    assert_eq!(raw.raw(original.as_bytes(), &mut ample_work()), Some(false));
    index
        .append(&[Candidate::new(&full_raw, Source::Raw)])
        .unwrap();
    let raw_selection = index
        .select(Selector::only(Source::Raw), &mut ample_work())
        .unwrap();
    let raw = index.view(&raw_selection);
    assert_eq!(raw.raw(full_raw.as_bytes(), &mut ample_work()), Some(true));
}

#[test]
fn index_agrees_on_clean_repeated_transforms_and_adversarial_prefixes() {
    let mut block = b"\\uD800".repeat(BLOCK / 6);
    *block.last_mut().unwrap() = b'!';
    let repeated = block.repeat(3);
    compare(
        &["toy-secret"],
        &[(&block, false, false), (&repeated, false, false)],
    );

    let values = (0..10)
        .map(|i| format!("synthetic-credential-{i}-{}", "secret".repeat(12)))
        .collect::<Vec<_>>();
    let values = values.iter().map(String::as_str).collect::<Vec<_>>();
    let output = "ordinary output!".repeat(1 << 14);
    compare(&values, &[(output.as_bytes(), false, false)]);

    let old = super::budget_test_credentials();
    let values = old
        .values()
        .iter()
        .map(Secret::expose_secret)
        .collect::<Vec<_>>();
    let mut adversarial = vec![b'a'; 1 << 16];
    adversarial[0] = b'!';
    let clean = vec![b'!'; adversarial.len()];
    compare(
        &values,
        &[(&adversarial, false, false), (&clean, false, false)],
    );
}

#[test]
fn index_agrees_on_base64_decoder_and_json_escape_fixtures() {
    for (value, input, expected) in [
        ("ab", "YQ==Yg==", Screen::Clean),
        ("abcd", "YQ==YmNk", Screen::Clean),
        ("ab", "YWI", Screen::Reflected),
        ("unrelated", "//8=", Screen::Clean),
        ("unrelated", "__8", Screen::Clean),
        ("unrelated", "Yx", Screen::Clean),
        ("unrelated", "Ya==", Screen::Clean),
        ("unrelated", "YQ-_+/", Screen::Clean),
        ("unrelated", "plain", Screen::Clean),
        ("unrelated", "\\uD800\\uD801", Screen::Clean),
    ] {
        check_transforms(value, input.as_bytes(), expected);
    }
    check_transforms("toy-token", &b"YQ==YmNk".repeat(BLOCK / 4), Screen::Clean);
    check_transforms("xyxyxyxy", &b"\x1cxy".repeat(BLOCK), Screen::Reflected);
}

fn check_transforms(value: &str, input: &[u8], expected: Screen) {
    let credentials = SentCredentials::for_test(vec![Secret::new(value)]);
    assert_eq!(
        BodyMatcher::with_work(&credentials, WORK).scan(input, false),
        expected
    );
}

#[test]
fn stable_wire_fragment_matches_across_prefix_and_credential() {
    let value = "toy42";
    let alias = "Basic toy42";
    let mut index = raw_index(&[value]);
    index
        .append(&[Candidate::new(alias, Source::Wire)])
        .unwrap();
    let text = data_encoding::BASE64.encode(format!("x{alias}suffix").as_bytes());
    let raw_selection = index
        .select(Selector::only(Source::Raw), &mut ample_work())
        .unwrap();
    let raw = index.view(&raw_selection);
    let full_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let full = index.view(&full_selection);
    assert_eq!(
        raw.forms(text.as_bytes(), false, false, &mut ample_work()),
        Some(false)
    );
    assert_eq!(
        full.forms(text.as_bytes(), false, false, &mut ample_work()),
        Some(true)
    );
}

#[test]
fn normalized_anchor_miss_does_not_hide_later_eligible_match() {
    let index = raw_index(&["CaseSensitive", "long-prefix-SAMEEND!", "jkl", "\u{ffff}"]);
    let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let view = index.view(&view_selection);
    let spans = view
        .raw_spans(b"casesensitive CaseSensitive", 0, &mut ample_work())
        .unwrap();
    assert_eq!(spans, std::slice::from_ref(&(14..27)));
    assert_eq!(
        view.forms(
            b"SAMEEND! long-prefix-SAMEEND!",
            false,
            false,
            &mut ample_work()
        ),
        Some(true)
    );
    assert_eq!(
        view.forms(
            b"prefix6A6b6Csuffix;6A6b6C;",
            false,
            false,
            &mut ample_work()
        ),
        Some(true)
    );
    assert_eq!(
        view.forms(b"!77+_!", false, true, &mut ample_work()),
        Some(false)
    );
    assert_eq!(
        view.forms(b"!77+/!", false, false, &mut ample_work()),
        Some(true)
    );
    assert_eq!(
        view.forms(b"!77-_!", false, false, &mut ample_work()),
        Some(true)
    );
}

#[test]
fn packed_collisions_verify_exact_anchors_and_charge_every_chain_record() {
    let mut index = Index::with_entropy(|bytes| {
        bytes.fill(0);
        Ok(())
    })
    .unwrap();
    index
        .append(&[
            Candidate::new("prefix-tail-end", Source::Raw),
            Candidate::new("another-tail-end", Source::Wire),
        ])
        .unwrap();
    let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let view = index.view(&view_selection);
    assert_eq!(
        view.forms(b"missing-tail-end", false, false, &mut ample_work()),
        Some(false)
    );
    assert_eq!(
        view.forms(
            b"missing-tail-end prefix-tail-end",
            false,
            false,
            &mut ample_work()
        ),
        Some(true)
    );
    assert_eq!(view.forms(b"prefix-tail-end", false, false, &mut 15), None);
}

#[test]
fn failure_after_reservation_keeps_old_bytes_and_chains() {
    use super::index::AdmissionError;
    let original = "Bearer preceding-value";
    let pending = "s".repeat(8 << 10);
    let mut index = seeded_index();
    index
        .append(&[Candidate::new(original, Source::Wire)])
        .unwrap();
    let old_bound = index.bound();
    let attempted = [
        Candidate::new(&pending, Source::Raw),
        Candidate::new(original, Source::Raw),
    ];
    let refused = index.append_before_publish(&attempted, || Err(AdmissionError::Allocation));
    assert_eq!(refused, Err(AdmissionError::Allocation));
    assert_eq!(index.bound(), old_bound);
    let all_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let all = index.view(&all_selection);
    let raw_selection = index
        .select(Selector::only(Source::Raw), &mut ample_work())
        .unwrap();
    let raw = index.view(&raw_selection);
    assert_eq!(all.raw(original.as_bytes(), &mut ample_work()), Some(true));
    assert_eq!(all.raw(pending.as_bytes(), &mut ample_work()), Some(false));
    assert!(raw.is_empty());
    index.append(&attempted).unwrap();
    let raw_selection = index
        .select(Selector::only(Source::Raw), &mut ample_work())
        .unwrap();
    let raw = index.view(&raw_selection);
    assert_eq!(raw.raw(original.as_bytes(), &mut ample_work()), Some(true));
    assert_eq!(raw.raw(pending.as_bytes(), &mut ample_work()), Some(true));
}

#[test]
fn index_initialization_propagates_seed_failure() {
    use super::index::AdmissionError;
    assert!(matches!(
        Index::with_entropy(|_| Err(AdmissionError::Seed)),
        Err(AdmissionError::Seed)
    ));
    let index = Index::new().unwrap();
    assert!(
        index
            .view(&index.select(Selector::all(), &mut ample_work()).unwrap())
            .is_empty()
    );
}

#[test]
fn index_admits_values_beyond_the_old_automaton_storage_cap() {
    let small = "x".repeat(8 << 10);
    let large = "x".repeat(64 << 10);
    let index = raw_index(&[&large]);
    let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
    let view = index.view(&view_selection);
    assert_eq!(view.raw(large.as_bytes(), &mut ample_work()), Some(true));
    assert_eq!(
        view.forms(small.as_bytes(), false, false, &mut ample_work()),
        Some(false)
    );
}
