use super::{
    identifier_key,
    response::{BodyMatcher, Screen},
};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

pub(super) fn decoded_reflects(matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
    check_decoded(
        matcher,
        body,
        false,
        super::super::identifier::declared_wire,
        &|text, identifier, _| matcher.scan(text.as_bytes(), identifier),
    )
}

pub(super) fn history_decoded_reflects(matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
    check_decoded(matcher, body, false, |_| false, &|text, _, number| {
        use super::response::index::HistoryMatch;
        if number {
            return Screen::Clean;
        }
        match matcher.history_spans(text) {
            Some(HistoryMatch::Spans(spans)) if spans.is_empty() => Screen::Clean,
            Some(_) => Screen::Reflected,
            None => Screen::Indeterminate,
        }
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "Go net/http.NotFound uses an ASCII 404 body"
)]
pub(super) fn not_found_body_screen(matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
    if !matcher.budget().charge(body.len()) {
        return Screen::Indeterminate;
    }
    if body
        .trim_ascii()
        .eq_ignore_ascii_case(b"404 page not found")
    {
        return Screen::CleanNotFound;
    }
    stream_screen(matcher, body, false, true, decoded_reflects).then(|| Screen::CleanNotFound)
}

pub(super) fn discovery_stream_screen(
    matcher: &BodyMatcher<'_>,
    body: &[u8],
    require_json: bool,
) -> Screen {
    stream_screen(matcher, body, require_json, false, discovery_value_screen)
}

fn stream_screen(
    matcher: &BodyMatcher<'_>,
    body: &[u8],
    require_json: bool,
    strict_after_value: bool,
    screen_value: impl Fn(&BodyMatcher<'_>, &[u8]) -> Screen,
) -> Screen {
    if !matcher.budget().charge(body.len().saturating_mul(2)) {
        return Screen::Indeterminate;
    }
    let text = crate::model::wire::go_json(stream_start(body, require_json));
    screen_normalized_stream(
        matcher,
        text.as_bytes(),
        require_json,
        strict_after_value,
        screen_value,
    )
}

pub(super) fn discovery_normalized_stream_screen(
    matcher: &BodyMatcher<'_>,
    normalized: &str,
    require_json: bool,
) -> Screen {
    if !matcher.budget().charge(normalized.len()) {
        return Screen::Indeterminate;
    }
    let body = stream_start(normalized.as_bytes(), require_json);
    screen_normalized_stream(matcher, body, require_json, false, discovery_value_screen)
}

impl super::Evidence {
    pub(in crate::wire::product) fn normalized_discovery_body_screen(
        &self,
        body: &[u8],
        normalized: &str,
        accepted: bool,
        budget: &super::super::response::ScanBudget,
    ) -> Screen {
        let matcher = BodyMatcher::shared(&self.credentials, budget);
        matcher
            .scan(body, false)
            .then(|| discovery_normalized_stream_screen(&matcher, normalized, accepted))
    }
}

fn stream_start(body: &[u8], require_json: bool) -> &[u8] {
    if require_json {
        body
    } else {
        let trimmed = body.trim_ascii_start();
        trimmed.strip_prefix(b"\xef\xbb\xbf").unwrap_or(trimmed)
    }
}

fn screen_normalized_stream(
    matcher: &BodyMatcher<'_>,
    mut rest: &[u8],
    mut require_json: bool,
    strict_after_value: bool,
    screen_value: impl Fn(&BodyMatcher<'_>, &[u8]) -> Screen,
) -> Screen {
    if !matcher.budget().charge(rest.len()) {
        return Screen::Indeterminate;
    }
    for value in crate::go_json::stream_values(rest) {
        rest = rest.trim_ascii_start();
        require_json |= matches!(rest.first(), Some(b'{' | b'[' | b'"'));
        let value = match value {
            Ok(value) => value,
            Err(()) if require_json => return Screen::Indeterminate,
            Err(()) if strict_after_value => return matcher.scan(rest, false),
            Err(()) => return Screen::Clean,
        };
        require_json |= strict_after_value;
        let screen = screen_value(matcher, value);
        if !screen.is_clean() {
            return screen;
        }
        rest = &rest[value.len()..];
    }
    Screen::Clean
}

fn discovery_value_screen(matcher: &BodyMatcher<'_>, bytes: &[u8]) -> Screen {
    screen_tokens(
        bytes,
        false,
        usize::MAX,
        super::super::identifier::declared_wire,
        &|units| matcher.budget().charge(units),
        &|text, identifier, _| matcher.scan(text.as_bytes(), identifier),
    )
}

pub(crate) fn screen_tokens(
    bytes: &[u8],
    root_identifier: bool,
    depth_limit: usize,
    identifier_key: fn(&str) -> bool,
    charge: &impl Fn(usize) -> bool,
    matches: &impl Fn(&str, bool, bool) -> Screen,
) -> Screen {
    if !charge(bytes.len()) {
        return Screen::Indeterminate;
    }
    let mut frames: Vec<(bool, bool)> = Vec::new();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let identifier = frames.last().map_or(root_identifier, |frame| frame.1);
        let screen = match byte {
            b'{' | b'[' => {
                if frames.len() == depth_limit {
                    return Screen::Indeterminate;
                }
                frames.push((identifier, identifier));
                Screen::Clean
            }
            b'}' | b']' => {
                frames.pop();
                Screen::Clean
            }
            b',' => {
                if let Some(frame) = frames.last_mut() {
                    frame.1 = frame.0;
                }
                Screen::Clean
            }
            b'"' => {
                let start = index;
                index += 1;
                let mut escaped = false;
                loop {
                    index += crate::go_json::ordinary_string_prefix(&bytes[index..]);
                    match bytes.get(index) {
                        Some(b'"') => break,
                        Some(b'\\') if index + 1 < bytes.len() => {
                            escaped = true;
                            index += 2;
                        }
                        _ => return Screen::Indeterminate,
                    }
                }
                let decoded;
                let text = if escaped {
                    if !charge(index + 1 - start) {
                        return Screen::Indeterminate;
                    }
                    let Ok(value) = serde_json::from_slice::<String>(&bytes[start..=index]) else {
                        return Screen::Indeterminate;
                    };
                    decoded = Zeroizing::new(value);
                    decoded.as_str()
                } else {
                    let Ok(text) = std::str::from_utf8(&bytes[start + 1..index]) else {
                        return Screen::Indeterminate;
                    };
                    text
                };
                if bytes[index + 1..].trim_ascii_start().first() == Some(&b':')
                    && let Some(frame) = frames.last_mut()
                {
                    frame.1 = frame.0 || identifier_key(text);
                }
                matches(text, identifier, false)
            }
            b'-' | b'0'..=b'9' => {
                let start = index;
                while bytes.get(index + 1).is_some_and(|byte| {
                    matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                }) {
                    index += 1;
                }
                let Ok(text) = std::str::from_utf8(&bytes[start..=index]) else {
                    return Screen::Indeterminate;
                };
                matches(text, identifier, true)
            }
            b't' | b'f' | b'n' => {
                let text = match byte {
                    b't' => "true",
                    b'f' => "false",
                    _ => "null",
                };
                index += text.len() - 1;
                matches(text, false, false)
            }
            _ => Screen::Clean,
        };
        if !screen.is_clean() {
            return screen;
        }
        index += 1;
    }
    Screen::Clean
}

pub(super) fn request_identifier_key(key: &str) -> bool {
    super::super::request_roles::body_key(key)
}

pub(super) fn retained_request_reflects(matcher: &BodyMatcher<'_>, body: &[u8]) -> bool {
    if !matcher.budget().charge(body.len().saturating_mul(2)) {
        return true;
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return true;
    };
    let normalized = crate::model::wire::replace_surrogates(text);
    request_reflects(
        matcher,
        normalized.as_deref().unwrap_or(text).as_bytes(),
        false,
    )
}

pub(in crate::wire::product) fn request_reflects(
    matcher: &BodyMatcher<'_>,
    body: &[u8],
    identifier: bool,
) -> bool {
    !check_decoded(
        matcher,
        body,
        identifier,
        request_identifier_key,
        &|text, identifier, _| matcher.scan(text.as_bytes(), identifier),
    )
    .is_clean()
}

pub(super) fn output_with_matcher(matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
    matcher.scan(body, false).then(|| {
        check_output(
            body,
            false,
            false,
            &|units| matcher.budget().charge(units),
            &|text, identifier| matcher.scan(text.as_bytes(), identifier),
        )
    })
}

pub(super) fn output_identifier_reflects(matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
    check_output(
        body,
        true,
        false,
        &|units| matcher.budget().charge(units),
        &|text, identifier| matcher.scan(text.as_bytes(), identifier),
    )
}

pub(in crate::wire::product) fn raw_output_with(
    body: &str,
    identifiers: bool,
    charge: &impl Fn(usize) -> bool,
    matches: &impl Fn(&str, bool) -> Screen,
) -> Screen {
    matches(body, identifiers)
        .then(|| check_output(body.as_bytes(), identifiers, true, charge, matches))
}

fn check_output(
    body: &[u8],
    identifiers: bool,
    raw_numbers: bool,
    charge: &impl Fn(usize) -> bool,
    matches: &impl Fn(&str, bool) -> Screen,
) -> Screen {
    if !charge(body.len().saturating_mul(3)) {
        return Screen::Indeterminate;
    }
    let text = crate::model::wire::go_json(body);
    let Ok(value) = serde_json::from_str::<&RawValue>(&text) else {
        return Screen::Indeterminate;
    };
    screen_tokens(
        value.get().as_bytes(),
        identifiers,
        128,
        identifier_key,
        charge,
        &|text, identifier, number| {
            matches(text, identifier).then(|| {
                if number {
                    if !charge(text.len()) {
                        return Screen::Indeterminate;
                    }
                    output_number_reflects(text, identifier, raw_numbers, matches)
                } else {
                    Screen::Clean
                }
            })
        },
    )
}

fn output_number_reflects(
    text: &str,
    identifier: bool,
    raw_numbers: bool,
    matches: &impl Fn(&str, bool) -> Screen,
) -> Screen {
    let Some(number) = text.parse::<f64>().ok().filter(|number| number.is_finite()) else {
        return Screen::Clean;
    };
    if !raw_numbers
        && !identifier
        && text.parse::<i64>().is_err()
        && text.parse::<u64>().is_err()
        && serde_json::to_string(&number).is_ok_and(|canonical| canonical != text)
    {
        return Screen::Clean;
    }
    crate::output_number::rendered_screen(number, |spelling| matches(spelling, identifier))
}

fn check_decoded(
    matcher: &BodyMatcher<'_>,
    body: &[u8],
    root_identifier: bool,
    identifier_key: fn(&str) -> bool,
    matches: &impl Fn(&str, bool, bool) -> Screen,
) -> Screen {
    if !matcher.budget().charge(body.len()) {
        return Screen::Indeterminate;
    }
    serde_json::from_slice::<&RawValue>(body).map_or(Screen::Indeterminate, |value| {
        screen_tokens(
            value.get().as_bytes(),
            root_identifier,
            128,
            identifier_key,
            &|units| matcher.budget().charge(units),
            matches,
        )
    })
}
