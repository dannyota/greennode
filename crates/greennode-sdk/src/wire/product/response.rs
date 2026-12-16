#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Screen {
    Clean,
    CleanNotFound,
    Reflected,
    Indeterminate,
}

#[derive(Clone, Copy)]
pub(crate) struct Clean {
    pub(super) not_found_stream: bool,
}

impl Screen {
    pub(crate) fn clean(self) -> Option<Clean> {
        match self {
            Self::Clean => Some(Clean {
                not_found_stream: false,
            }),
            Self::CleanNotFound => Some(Clean {
                not_found_stream: true,
            }),
            Self::Reflected | Self::Indeterminate => None,
        }
    }

    pub(crate) fn is_clean(self) -> bool {
        self.clean().is_some()
    }

    pub(super) fn diagnostic_status(
        self,
        status: Option<http::StatusCode>,
    ) -> Option<http::StatusCode> {
        match self {
            Self::Clean | Self::CleanNotFound | Self::Indeterminate => status,
            Self::Reflected => None,
        }
    }

    pub(super) fn then(self, next: impl FnOnce() -> Self) -> Self {
        if self.is_clean() { next() } else { self }
    }

    fn from_match(result: Option<bool>) -> Self {
        match result {
            Some(false) => Self::Clean,
            Some(true) => Self::Reflected,
            None => Self::Indeterminate,
        }
    }
}

mod budget;
mod full_error;
pub(crate) mod index;
#[cfg(test)]
mod index_tests;
mod marker;
mod matching;
#[cfg(test)]
mod patterns;
#[cfg(test)]
pub(super) mod work_tests;

use super::{
    evidence::Evidence,
    operation::RefusedGuard,
    redirect::Retry,
    sender::{self, SentCredentials},
};
use crate::wire::send;
use bytes::Bytes;
use full_error::full_error;

pub(crate) use budget::{ScanBudget, ScanWriter, active_budget, monitor_projection, with_budget};
pub(super) use budget::{note_indeterminate_projection, reply_budget};
use http::StatusCode;
pub(crate) use marker::has_credential_marker;
pub(crate) use matching::{BodyMatcher, PreparedSelection, ReceiptMatcher, percent_decode};
use matching::{MatchContext, matches_credential_forms};
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

pub(crate) fn classify(
    operation: &'static str,
    status: StatusCode,
    body: Bytes,
    success: &[StatusCode],
    rules: (bool, bool, Retry),
    credentials: &SentCredentials,
) -> Result<Bytes, Box<crate::Error>> {
    classify_with_decoder(
        operation,
        status,
        body,
        success,
        rules,
        credentials,
        |body| decode(body, !credentials.is_empty()),
    )
}

pub(crate) fn classify_full(
    operation: &'static str,
    status: StatusCode,
    body: Bytes,
    success: &[StatusCode],
    rules: (bool, bool, Retry),
    credentials: &SentCredentials,
) -> Result<Bytes, Box<crate::Error>> {
    classify_with_decoder(
        operation,
        status,
        body,
        success,
        rules,
        credentials,
        |body| full_error(body).unwrap_or_default(),
    )
}

fn classify_with_decoder(
    operation: &'static str,
    status: StatusCode,
    body: Bytes,
    success: &[StatusCode],
    rules: (bool, bool, Retry),
    credentials: &SentCredentials,
    decode: impl FnOnce(&[u8]) -> (String, String),
) -> Result<Bytes, Box<crate::Error>> {
    if success.contains(&status) {
        return Ok(body);
    }
    let (fallback, sensitive, retry) = rules;
    let budget = active_budget().unwrap_or_else(|| ScanBudget::new(body.len()));
    let matcher = BodyMatcher::shared(credentials, &budget);
    let safe = |text: &str| sanitize_with(text, &matcher);
    let diagnostic = status_text(status);
    let fallback_message = safe(diagnostic);
    let diagnostic_approved = !fallback_message.as_str().is_empty();
    let (code, message) = if sensitive || !budget.charge(body.len().saturating_mul(4)) {
        (String::new(), String::new())
    } else {
        decode(&body)
    };
    let fallback = fallback
        || contains_address_marker(&code)
        || contains_address_marker(crate::error::SafeText::new(&code, &[]).as_str());
    let code = safe(&code);
    let message = if sensitive
        || message.is_empty()
        || (!credentials.is_empty() && unsafe_with(&message, &matcher))
    {
        fallback_message
    } else {
        let value = safe(message.trim());
        if value.as_str().is_empty() {
            fallback_message
        } else {
            value
        }
    };
    let retryable = retryable(status, retry);
    let api = if fallback {
        crate::ApiError::new(operation, Some(status.as_u16()), code, message, retryable)
    } else {
        crate::ApiError::without_fallback(
            operation,
            Some(status.as_u16()),
            code,
            message,
            retryable,
        )
    };
    let error = crate::Error::from_api(api.with_provider_code()).screen_api(&|text| {
        if text == diagnostic {
            return !diagnostic_approved;
        }
        !budget.credit(text.len()) || matcher.reflects(text.as_bytes(), false)
    });
    Err(Box::new(error))
}

pub(crate) fn error_message_matches(
    body: &[u8],
    credentials: &SentCredentials,
    predicate: impl FnOnce(&str) -> bool,
) -> bool {
    restricted_error_message(body).is_some_and(|message| {
        decision_text(&message, credentials).is_some_and(|text| predicate(text.as_str()))
    })
}

pub(super) fn complete_error_message_matches(
    body: &[u8],
    credentials: &SentCredentials,
    predicate: impl FnOnce(&str) -> bool,
) -> bool {
    restricted_error_message(body).is_some_and(|message| {
        !unsafe_with(&message, &BodyMatcher::new(credentials, message.len()))
            && predicate(message.trim())
    })
}

fn restricted_error_message(body: &[u8]) -> Option<Zeroizing<String>> {
    let fields = [crate::wire::strict_json::Field {
        name: "message",
        children: &[],
    }];
    let text = crate::model::wire::go_json(body);
    crate::wire::strict_json::validate(text.as_bytes(), &fields, text.len()).ok()?;
    let (_, message) = decode_text(&text, true);
    Some(Zeroizing::new(message))
}

pub(crate) fn inspect_error_message<T>(
    receipt: &super::guard::CleanReceipt<'_>,
    credentials: &SentCredentials,
    predicate: impl FnOnce(&str) -> T,
) -> Option<T> {
    inspect_error_body_message(receipt.body(), credentials, predicate)
}

pub(crate) fn inspect_error_body_message<T>(
    body: &[u8],
    credentials: &SentCredentials,
    predicate: impl FnOnce(&str) -> T,
) -> Option<T> {
    full_error::inspect_error_message(body, |message| {
        decision_text(message, credentials).map(|text| predicate(text.as_str()))
    })
    .flatten()
}

pub(crate) fn sanitize_error_text(
    text: &str,
    credentials: &SentCredentials,
) -> crate::error::SafeText {
    sanitize_with(text, &BodyMatcher::new(credentials, text.len()))
}

pub(crate) fn exact_safe_text(text: &str, credentials: &SentCredentials) -> crate::error::SafeText {
    let matcher = BodyMatcher::new(credentials, text.len());
    exact_safe_with(text, &matcher)
}

fn exact_safe_with(text: &str, matcher: &BodyMatcher<'_>) -> crate::error::SafeText {
    crate::error::SafeText::screened(text, |value| {
        !matcher.budget().charge(value.len()) || matcher.raw(value.as_bytes())
    })
}

fn sanitize_with(text: &str, matcher: &BodyMatcher<'_>) -> crate::error::SafeText {
    use crate::error::SafeText;
    if unsafe_with(text, matcher) {
        return SafeText::new("", &[]);
    }
    let sanitized = exact_safe_with(text, matcher);
    if unsafe_with(sanitized.as_str(), matcher) {
        SafeText::new("", &[])
    } else {
        sanitized
    }
}

pub(super) fn sanitize_billing_refusal_message(
    message: String,
    credentials: &SentCredentials,
) -> crate::error::SafeText {
    const REDACTED: &str = "[redacted]";
    let message = Zeroizing::new(message);
    let matcher = BodyMatcher::new(credentials, message.len());
    if !matcher.budget().charge(message.len())
        || (!credentials.is_empty() && !message.is_ascii())
        || contains_address_marker(&message)
        || marker::has_credential_marker(&message)
    {
        return crate::error::SafeText::new("", &[]);
    }
    let withheld = sanitize_with(REDACTED, &matcher);
    let Some(spans) = matcher.raw_spans(message.as_bytes(), 8) else {
        return withheld;
    };
    if spans.is_empty() {
        return sanitize_with(&message, &matcher);
    }
    let mut output = Zeroizing::new(String::new());
    let mut previous = 0;
    for span in spans {
        let kept = &message[previous..span.start];
        if !matcher.budget().charge(kept.len() + REDACTED.len()) {
            return crate::error::SafeText::new("", &[]);
        }
        output.push_str(kept);
        output.push_str(REDACTED);
        previous = span.end;
    }
    if !matcher.budget().charge(message.len() - previous) {
        return crate::error::SafeText::new("", &[]);
    }
    output.push_str(&message[previous..]);
    sanitize_with(&output, &matcher)
}

pub(crate) fn decision_text(
    text: &str,
    credentials: &SentCredentials,
) -> Option<crate::error::SafeText> {
    let safe = sanitize_error_text(text, credentials);
    (!safe.as_str().is_empty() && text.starts_with(safe.as_str())).then_some(safe)
}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md defines the ASCII www address marker"
)]
fn contains_address_marker(text: &str) -> bool {
    text.contains(['/', '@', '\\'])
        || text.to_ascii_lowercase().contains("www.")
        || text
            .chars()
            .zip(text.chars().skip(1))
            .any(|(current, next)| current == ':' && !next.is_whitespace())
}

#[cfg(test)]
fn unsafe_message(text: &str, credentials: &SentCredentials) -> bool {
    unsafe_with(text, &BodyMatcher::new(credentials, text.len()))
}

fn unsafe_with(text: &str, matcher: &BodyMatcher<'_>) -> bool {
    !matcher.budget().charge(text.len())
        || contains_address_marker(text)
        || matcher.error_text_reflects(text)
}

pub(crate) fn reflects_credential_forms(text: &str, credentials: &SentCredentials) -> bool {
    matches_credential_forms(text.as_bytes(), credentials, MatchContext::ErrorText)
}

pub(super) fn reflects_credential(text: &str, credentials: &SentCredentials) -> bool {
    matches_credential_forms(text.as_bytes(), credentials, MatchContext::Text)
}

pub(super) fn reflects_identifier(value: &str, credentials: &SentCredentials) -> bool {
    matches_credential_forms(value.as_bytes(), credentials, MatchContext::Identifier)
}

pub(crate) fn reflects_bytes(bytes: &[u8], credentials: &SentCredentials) -> bool {
    matches_credential_forms(bytes, credentials, MatchContext::Text)
}

fn retryable(status: StatusCode, retry: Retry) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (matches!(retry, Retry::Repeatable) && matches!(status.as_u16(), 502..=504))
}

fn status_text(status: StatusCode) -> &'static str {
    match status.as_u16() {
        203 => "Non-Authoritative Information",
        413 => "Request Entity Too Large",
        414 => "Request URI Too Long",
        416 => "Requested Range Not Satisfiable",
        422 => "Unprocessable Entity",
        _ => status.canonical_reason().unwrap_or(""),
    }
}

#[derive(Default)]
struct Envelope {
    code: String,
    message: String,
    error: String,
    detail: String,
    title: String,
    errors: Option<Box<RawValue>>,
    invalid: bool,
}
impl Envelope {
    fn text(&self) -> &str {
        [&self.message, &self.error, &self.detail, &self.title]
            .into_iter()
            .find(|s| !s.is_empty())
            .map_or("", String::as_str)
    }
}
fn parse_envelope<'de, D: Deserializer<'de>>(
    deserializer: D,
    restricted: bool,
) -> Result<Envelope, D::Error> {
    struct EnvelopeVisitor(bool);
    impl<'de> Visitor<'de> for EnvelopeVisitor {
        type Value = Envelope;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an error object")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Envelope, E> {
            Ok(Envelope::default())
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Envelope, M::Error> {
            let mut result = Envelope::default();
            while let Some(key) = map.next_key::<String>()? {
                if equal_fold(&key, "code") {
                    let raw = map.next_value::<Box<RawValue>>()?;
                    let value = raw.get();
                    result.code = if value.starts_with('"') {
                        serde_json::from_str(value).unwrap_or_default()
                    } else if value.starts_with('-')
                        || value.starts_with(|c: char| c.is_ascii_digit())
                    {
                        value.to_owned()
                    } else {
                        String::new()
                    };
                } else if !self.0 && equal_fold(&key, "errors") {
                    result.errors = Some(map.next_value()?);
                } else if equal_fold(&key, "message")
                    || (!self.0
                        && (equal_fold(&key, "error")
                            || equal_fold(&key, "detail")
                            || equal_fold(&key, "title")))
                {
                    let raw = map.next_value::<Box<RawValue>>()?;
                    if let Ok(Some(value)) = serde_json::from_str::<Option<String>>(raw.get()) {
                        if equal_fold(&key, "message") {
                            result.message = value;
                        } else if equal_fold(&key, "error") {
                            result.error = value;
                        } else if equal_fold(&key, "detail") {
                            result.detail = value;
                        } else {
                            result.title = value;
                        }
                    } else if raw.get() != "null" {
                        result.invalid = true;
                    }
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_any(EnvelopeVisitor(restricted))
}
impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        parse_envelope(d, false)
    }
}
struct RestrictedEnvelope(Envelope);
impl<'de> Deserialize<'de> for RestrictedEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        parse_envelope(d, true).map(Self)
    }
}
fn parse_raw(raw: &str, restricted: bool) -> Option<Envelope> {
    if restricted {
        serde_json::from_str::<RestrictedEnvelope>(raw)
            .ok()
            .map(|e| e.0)
    } else {
        serde_json::from_str::<Envelope>(raw).ok()
    }
}
use crate::go_text::go_equal_fold as equal_fold;
pub(super) fn billing_envelope_fields(text: &str) -> Option<(String, String)> {
    let entry = parse_raw(text, true)?;
    if entry.invalid
        || entry.code.is_empty()
        || entry
            .code
            .parse::<i64>()
            .is_ok_and(|code| (200..300).contains(&code))
    {
        None
    } else {
        Some((entry.code, entry.message))
    }
}

pub(super) fn has_transport_error_entries(body: &[u8]) -> bool {
    let text = crate::model::wire::go_json(body);
    serde_json::from_str::<Vec<&RawValue>>(&text).is_ok_and(|entries| {
        !entries.is_empty()
            && entries
                .iter()
                .all(|entry| parse_raw(entry.get(), false).is_some_and(|entry| !entry.invalid))
    })
}

fn decode(body: &[u8], restricted: bool) -> (String, String) {
    decode_text(&crate::model::wire::go_json(body), restricted)
}

fn decode_text(text: &str, restricted: bool) -> (String, String) {
    let trimmed = text.bytes().find(|b| !b.is_ascii_whitespace());
    let envelope = if trimmed == Some(b'[') {
        serde_json::from_str::<Vec<Box<RawValue>>>(text)
            .ok()
            .and_then(|items| {
                let mut parsed = Vec::new();
                for item in items {
                    let raw = item.get().trim_start();
                    if raw != "null" && !raw.starts_with('{') {
                        return None;
                    }
                    let entry = parse_raw(raw, restricted)?;
                    if entry.invalid {
                        return None;
                    }
                    parsed.push(entry);
                }
                parsed.into_iter().next()
            })
            .unwrap_or_default()
    } else {
        parse_raw(text, restricted).unwrap_or_default()
    };
    if !restricted
        && envelope.code.is_empty()
        && envelope.text().is_empty()
        && let Some(raw) = envelope.errors.as_ref()
        && let Ok(entries) = serde_json::from_str::<Vec<Box<RawValue>>>(raw.get())
    {
        let mut first = None;
        let mut messages = Vec::new();
        for entry in entries {
            if !entry.get().trim_start().starts_with('{') {
                continue;
            }
            let item: Envelope = serde_json::from_str(entry.get()).unwrap_or_default();
            if first.is_none() {
                first = Some(item.code.clone());
            }
            if !item.text().is_empty() {
                messages.push(item.text().to_owned());
            }
        }
        return (first.unwrap_or_default(), messages.join("; "));
    }
    let message = if restricted {
        envelope.message.clone()
    } else {
        envelope.text().to_owned()
    };
    (envelope.code, message)
}

#[derive(Clone, Copy)]
pub(crate) struct ProjectDiscovery {
    pub(crate) id: &'static str,
    pub(crate) accepted: &'static [StatusCode],
}

impl sender::Operation<'_> {
    pub(super) fn consumes_json(&self, opaque: bool, status: StatusCode) -> bool {
        !opaque
            || self.project_discovery.is_some()
            || super::absence::is_not_found_status(status)
            || self.catalogue_stream
    }

    pub(super) fn screen_reply(
        &self,
        opaque: bool,
        reply: &send::Reply,
        known: &SentCredentials,
        sent: &SentCredentials,
        budget: &ScanBudget,
        original_body: Option<&[u8]>,
    ) -> Screen {
        let mut evidence = Evidence::from_credentials(known);
        evidence.absorb(sent);
        let guard;
        let credentials = if self.guard.is_some() {
            guard = evidence.credentials().guard_credentials();
            &guard
        } else {
            evidence.credentials()
        };
        let matcher = BodyMatcher::shared(credentials, budget);
        let original = original_body.unwrap_or(&reply.body);
        if !self.consumes_json(opaque, reply.status) {
            matcher.scan(original, false)
        } else if let Some(project) = self.project_discovery {
            Evidence::screen_discovery_with(
                &matcher,
                original,
                &reply.body,
                project.accepted.contains(&reply.status),
            )
        } else if super::absence::is_not_found_status(reply.status) {
            Evidence::screen_not_found_with(&matcher, original, &reply.body)
        } else if self.catalogue_stream {
            super::screened_discovery_stream_with(original, &reply.body, known, sent, true, budget)
                .map_or(Screen::Indeterminate, |_| Screen::Clean)
        } else {
            Evidence::screen_peer_with(&matcher, original, &reply.body, true)
        }
    }

    pub(super) fn receipt_screen(
        &self,
        reply: &send::Reply,
        diagnostic_screen: Screen,
        known: &SentCredentials,
        sent: &SentCredentials,
        budget: &ScanBudget,
        original_body: Option<&[u8]>,
    ) -> Screen {
        if self.project_discovery.is_some() && super::absence::is_not_found_status(reply.status) {
            let mut evidence = Evidence::from_credentials(known);
            evidence.absorb(sent);
            Evidence::screen_not_found_with(
                &BodyMatcher::shared(evidence.credentials(), budget),
                original_body.unwrap_or(&reply.body),
                &reply.body,
            )
        } else {
            diagnostic_screen
        }
    }

    pub(super) fn refuse_before_retry(
        &self,
        reply: &send::Reply,
        screen: Screen,
        known: &SentCredentials,
        sent: &SentCredentials,
        budget: &ScanBudget,
    ) -> Option<Box<crate::Error>> {
        if let Some(project) = self.project_discovery
            && !screen.is_clean()
        {
            return Some(project_discovery_error(project.id, reply.status));
        }
        let (id, guard) = self.response_guard?;
        guard(id, reply.status, &reply.body, known, sent, screen, budget)
    }
}

pub(crate) fn project_discovery_error(id: &'static str, status: StatusCode) -> Box<crate::Error> {
    Box::new(
        crate::Error::from_api(crate::ApiError::without_fallback(
            id,
            Some(status.as_u16()),
            crate::error::SafeText::new("InvalidResponse", &[]),
            crate::error::SafeText::new("invalid discovery response; body withheld", &[]),
            false,
        ))
        .with_detail(RefusedGuard)
        .with_http_status(status),
    )
}

#[cfg(test)]
pub(super) fn budget_test_credentials() -> SentCredentials {
    SentCredentials::for_test(
        (0..32)
            .map(|i| crate::Secret::new(format!("toy{i:02}aaaaaaaa")))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn billing_refusal_checks_the_rendered_marker_without_rewriting_it() {
        let credentials = SentCredentials::for_test(vec![
            crate::Secret::new("long-token"),
            crate::Secret::new("x[redacted]y"),
        ]);
        let message = sanitize_billing_refusal_message("xlong-tokeny".into(), &credentials);
        assert!(message.as_str().is_empty());
    }

    use super::*;

    fn error(
        status: u16,
        body: &'static [u8],
        fallback: bool,
        sensitive: bool,
        credentials: &SentCredentials,
    ) -> crate::Error {
        *classify(
            "test",
            StatusCode::from_u16(status).unwrap(),
            Bytes::from_static(body),
            &[StatusCode::OK],
            (
                fallback,
                sensitive,
                super::super::redirect::Retry::Repeatable,
            ),
            credentials,
        )
        .unwrap_err()
    }

    #[test]
    fn provider_invalid_response_code_is_marked_as_provider_text() {
        let failure = error(
            500,
            br#"{"code":"InvalidResponse"}"#,
            false,
            false,
            &SentCredentials::default(),
        );
        let api = failure.api_error().unwrap();
        assert_eq!(api.code(), "InvalidResponse");
        assert!(api.is_provider_invalid_response());
        assert!(!api.is_local_invalid_response());
    }

    #[test]
    fn decision_text_is_sanitized_and_bounded() {
        let raw = format!("{} is updating", "x".repeat(600));
        let safe = decision_text(&raw, &SentCredentials::default()).unwrap();
        let chosen = safe.as_str();
        assert!(decision_text("is updat\ting", &SentCredentials::default()).is_none());
        assert_eq!(chosen.len(), 512);
        assert!(!chosen.contains("is updating"));
    }

    macro_rules! withheld_peer_text {
        ($name:ident, $body:expr) => {
            #[test]
            fn $name() {
                let failure = error(403, $body, false, false, &SentCredentials::default());
                let detail = failure.api_error().unwrap();
                assert!(detail.code() == "Forbidden");
                assert!(detail.message() == "Forbidden");
            }
        };
    }
    withheld_peer_text!(
        withholds_mailto,
        br#"{"code":"mailto:ops@example.test","message":"mailto:ops@example.test"}"#
    );
    withheld_peer_text!(withholds_urn, br#"{"code":"urn:x","message":"urn:x"}"#);
    withheld_peer_text!(withholds_email, br#"{"code":"a@b","message":"a@b"}"#);
    withheld_peer_text!(
        withholds_windows_path,
        br#"{"code":"C:\\x","message":"C:\\x"}"#
    );

    #[test]
    fn preserves_colon_followed_by_space() {
        let failure = error(
            403,
            br#"{"code":"Denied","message":"Error: not found"}"#,
            false,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(failure.api_error().unwrap().message(), "Error: not found");
    }

    #[test]
    fn redacts_partial_and_casefolded_urls() {
        for url in ["//example.test/p", "https:/example.test", "HTTPS://X"] {
            assert!(contains_address_marker(url));
        }
        assert!(!contains_address_marker("access denied"));
        for body in [
            br#"{"code":"//example.test/p","message":"//example.test/p"}"#.as_slice(),
            br#"{"code":"https:/example.test","message":"https:/example.test"}"#,
            br#"{"code":"HTTPS://X","message":"HTTPS://X"}"#,
        ] {
            let failure = error(403, body, false, false, &SentCredentials::default());
            let detail = failure.api_error().unwrap();
            assert_eq!(detail.code(), "Forbidden");
            assert_eq!(detail.message(), "Forbidden");
        }
    }

    #[test]
    fn peer_urls_are_withheld() {
        for body in [
            br#"{"code":"https://example.test/private","message":"www.example.test/private"}"#
                .as_slice(),
            br#"{"message":"visit example.test/private"}"#,
        ] {
            let e = error(403, body, true, false, &SentCredentials::default());
            assert_eq!(e.api_error().unwrap().code(), "Forbidden");
            assert_eq!(e.api_error().unwrap().message(), "Forbidden");
        }
        let e = error(
            403,
            br#"{"code":"Denied","message":"access denied"}"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "access denied");
    }

    #[test]
    fn status_classes_are_derived() {
        for (status, class) in [
            (404, crate::ErrorClass::NotFound),
            (403, crate::ErrorClass::PermissionDenied),
            (429, crate::ErrorClass::RateLimited),
            (401, crate::ErrorClass::Auth),
            (500, crate::ErrorClass::Api),
        ] {
            let e = error(status, b"{}", true, false, &SentCredentials::default());
            assert_eq!(e.class(), class);
            assert!(!e.has_identity(class));
        }
    }

    #[test]
    fn fallback_is_optional() {
        for body in [b"{}".as_slice(), b"{\"code\":null}", b"{\"code\":404}"] {
            let e = error(404, body, true, false, &SentCredentials::default());
            assert_eq!(e.api_error().unwrap().code(), "NotFound");
        }
        let e = error(404, b"{}", false, false, &SentCredentials::default());
        assert_eq!(e.api_error().unwrap().code(), "");
    }

    #[test]
    fn peer_fields_are_withheld_for_sensitive_paths() {
        let e = error(
            403,
            br#"{ "code":"custom", "message":"private" }"#,
            true,
            true,
            &SentCredentials::default(),
        );
        let api = e.api_error().unwrap();
        assert_eq!(api.code(), "Forbidden");
        assert_eq!(api.message(), "Forbidden");
    }

    #[test]
    fn reflected_credentials_are_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-secret")]);
        for body in [
            br#"{"message":"toy-secret"}"#.as_slice(),
            br#"{"message":"toy%2dsecret"}"#,
            br#"{"message":"toy%2d\u0000secret"}"#,
            br#"{"code":"toy%2Dsecret"}"#,
        ] {
            let e = error(403, body, true, false, &credentials);
            let api = e.api_error().unwrap();
            assert!(!api.message().contains("toy"));
            assert!(!api.code().contains("toy"));
        }
        let e = error(
            403,
            br#"{"code":"custom","message":"allowed"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "allowed");
    }

    #[test]
    fn safe_text_removes_control_characters() {
        let e = error(
            403,
            br#"{"message":"hello\u0000world"}"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "helloworld");
    }

    #[test]
    fn case_insensitive_fields() {
        let e = error(
            403,
            br#"{"Message":"denied"}"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "denied");
    }

    #[test]
    fn invalid_array_entry_discards_envelope() {
        let e = error(
            403,
            br#"[{"message":"denied"},42]"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn numeric_code_keeps_original_token() {
        let e = error(
            403,
            br#"{"code":1E3}"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().code(), "1E3");
    }

    #[test]
    fn credential_marker_is_withheld() {
        let e = error(
            403,
            br#"{"message":"client_secret: private"}"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert!(!e.api_error().unwrap().message().contains("private"));
    }

    #[test]
    fn json_escaped_credentials_are_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy<secret")]);
        let e = error(
            403,
            br#"{"message":"toy\\u003csecret"}"#,
            true,
            false,
            &credentials,
        );
        assert!(!e.api_error().unwrap().message().contains("toy"));
    }

    #[test]
    fn sanitized_escaped_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy<secret")]);
        let e = error(
            403,
            br#"{"message":"toy\\u00\u00003csecret"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn sanitized_case_insensitive_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-key")]);
        let e = error(
            403,
            br#"{"message":"TOY\u0000-KEY"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn sanitized_unicode_escape_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy\u{2028}secret")]);
        let e = error(
            403,
            br#"{"message":"toy\\u20\u000028secret"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn encoded_uppercase_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("Toy-key")]);
        let e = error(
            403,
            br#"{"message":"%54oy-key"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn mixed_encoded_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("Toy-key")]);
        let e = error(
            403,
            br#"{"message":"%54\\u006fy-key"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn encoded_literal_percent_credential_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("tok%41end")]);
        let e = error(
            403,
            br#"{"message":"tok%2541end"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn credential_trimmed_line_is_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("  toy-key-value  ")]);
        let e = error(
            403,
            br#"{"message":"toy-key-value"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn matching_budget_exhaustion_withholds_message() {
        let credentials = budget_test_credentials();
        let message = "a".repeat(40_000);
        let body = serde_json::json!({"message": message}).to_string();
        let e = classify(
            "test",
            StatusCode::FORBIDDEN,
            Bytes::from(body),
            &[StatusCode::OK],
            (true, false, Retry::Repeatable),
            &credentials,
        )
        .unwrap_err();
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn large_clean_error_message_remains_visible() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-token")]);
        let message = format!("ordinary {}", "z".repeat(650 * 1024));
        assert!(!unsafe_message(&message, &credentials));
        let body = serde_json::json!({"message": message}).to_string();
        let failure = classify(
            "test",
            StatusCode::FORBIDDEN,
            Bytes::from(body),
            &[StatusCode::OK],
            (true, false, Retry::Repeatable),
            &credentials,
        )
        .unwrap_err();
        assert!(failure.api_error().unwrap().message() == &message[..512]);
    }

    #[test]
    fn short_base64_matches_require_token_boundaries() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("1")]);
        let failure = error(
            403,
            br#"{"message":"AMQP connection failed"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(
            failure.api_error().unwrap().message(),
            "AMQP connection failed"
        );
        for encoding in [
            data_encoding::BASE64,
            data_encoding::BASE64_NOPAD,
            data_encoding::BASE64URL,
            data_encoding::BASE64URL_NOPAD,
        ] {
            let text = format!("code={};", encoding.encode(b"1"));
            assert!(reflects_credential(&text, &credentials));
            assert!(sanitize_error_text(&text, &credentials).as_str().is_empty());
        }
    }

    #[test]
    fn short_base64_boundaries_follow_the_matching_variant() {
        let bearer = "ab>de";
        let credentials = SentCredentials::for_test(vec![crate::Secret::new(bearer)]);
        let standard = data_encoding::BASE64_NOPAD.encode(bearer.as_bytes());
        let url_safe = data_encoding::BASE64URL_NOPAD.encode(bearer.as_bytes());
        assert!(reflects_credential_forms(
            &format!("group-{standard}-tail"),
            &credentials
        ));
        assert!(reflects_credential_forms(
            &format!("path/{url_safe}/next"),
            &credentials
        ));
        assert!(!reflects_credential_forms(
            &format!("group-{url_safe}-tail"),
            &credentials
        ));
        assert!(!reflects_credential_forms(
            &format!("path/{standard}/next"),
            &credentials
        ));
    }

    #[test]
    fn embedded_complete_short_base64_credentials_are_withheld() {
        for secret in ["a?bcd", "123456"] {
            let credentials = SentCredentials::for_test(vec![crate::Secret::new(secret)]);
            for encoding in [
                data_encoding::BASE64,
                data_encoding::BASE64_NOPAD,
                data_encoding::BASE64URL,
                data_encoding::BASE64URL_NOPAD,
            ] {
                let encoded = encoding.encode(secret.as_bytes());
                let text = format!("prefix {encoded} suffix");
                assert!(reflects_credential(&text, &credentials));
                let body = serde_json::json!({"message": text}).to_string();
                let failure = classify(
                    "test",
                    StatusCode::FORBIDDEN,
                    Bytes::from(body),
                    &[StatusCode::OK],
                    (true, false, Retry::Repeatable),
                    &credentials,
                )
                .unwrap_err();
                assert_eq!(failure.api_error().unwrap().message(), "Forbidden");
            }
            assert!(!reflects_credential("ordinary text", &credentials));
            assert_eq!(
                sanitize_error_text("ordinary text", &credentials).as_str(),
                "ordinary text"
            );
        }
    }

    #[test]
    fn embedded_base64_credentials_are_withheld_at_each_alignment() {
        let secret = "toy-token";
        let credentials = SentCredentials::for_test(vec![crate::Secret::new(secret)]);
        for encoding in [
            data_encoding::BASE64,
            data_encoding::BASE64_NOPAD,
            data_encoding::BASE64URL,
            data_encoding::BASE64URL_NOPAD,
        ] {
            for prefix in ["", "x", "xx"] {
                let encoded = encoding.encode(format!("{prefix}{secret}suffix").as_bytes());
                assert!(reflects_credential(
                    &format!("token={encoded};"),
                    &credentials
                ));
                let body = format!("{{\"message\":\"token={encoded};\"}}");
                let error = classify(
                    "test",
                    StatusCode::FORBIDDEN,
                    Bytes::from(body),
                    &[StatusCode::OK],
                    (true, false, Retry::Repeatable),
                    &credentials,
                )
                .unwrap_err();
                assert_eq!(error.api_error().unwrap().message(), "Forbidden");
            }
        }
    }

    #[test]
    fn short_hex_credential_matches_between_token_boundaries() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("jkl")]);
        assert!(reflects_credential("6A6b6C", &credentials));
        assert!(reflects_credential("id=6A6b6C;", &credentials));
        assert!(reflects_credential("prefix-6A6b6C-suffix", &credentials));
        assert!(!reflects_credential("prefix6A6b6Csuffix", &credentials));
        assert!(!reflects_credential("1236A6b6C9", &credentials));
    }

    #[test]
    fn padded_whole_value_base64_of_a_short_credential_matches_anywhere() {
        for secret in ["abcde", "abcd"] {
            let credentials = SentCredentials::for_test(vec![crate::Secret::new(secret)]);
            let whole = data_encoding::BASE64.encode(secret.as_bytes());
            let embedded = data_encoding::BASE64.encode(format!("xyz{secret}").as_bytes());
            assert!(embedded.contains(&whole));
            assert!(reflects_credential(
                &format!("data {embedded} end"),
                &credentials
            ));
        }
    }

    #[test]
    fn dotted_capital_i_client_secret_marker_is_withheld_from_error_text() {
        let credentials = SentCredentials::default();
        assert!(reflects_credential_forms(
            "CL\u{130}ENT_SECRET: x",
            &credentials
        ));
        assert!(reflects_credential_forms(
            "CLIE\u{b2}NT_SECRET: x",
            &credentials
        ));
        assert!(!reflects_credential_forms("client id", &credentials));
    }

    #[test]
    fn identifier_checks_match_short_hex_anywhere() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("jkl")]);
        assert!(reflects_identifier("prefix6A6b6Csuffix", &credentials));
        assert!(!reflects_credential("prefix6A6b6Csuffix", &credentials));
    }

    #[test]
    fn six_byte_code_is_withheld_at_each_base64_alignment() {
        let secret = "483920";
        let credentials = SentCredentials::for_test(vec![crate::Secret::new(secret)]);
        for encoding in [data_encoding::BASE64_NOPAD, data_encoding::BASE64URL_NOPAD] {
            for prefix in ["", "x", "xx"] {
                let encoded = encoding.encode(format!("{prefix}{secret}").as_bytes());
                assert!(reflects_credential(
                    &format!("token={encoded};"),
                    &credentials
                ));
                let embedded = encoding.encode(format!("{prefix}{secret}suffix").as_bytes());
                assert!(reflects_credential(
                    &format!("token={embedded};"),
                    &credentials
                ));
            }
        }
    }

    #[test]
    fn binary_base64_error_text_remains_visible() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-token")]);
        let e = error(
            401,
            br#"{"message":"Unauthorized"}"#,
            true,
            false,
            &credentials,
        );
        assert_eq!(e.api_error().unwrap().message(), "Unauthorized");
    }

    #[test]
    fn percent_decode_pass_limit_still_fails_closed() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-token")]);
        assert!(reflects_credential("%252541", &credentials));
    }

    #[test]
    fn base64_forms_and_pass_limit_are_withheld() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("toy-ÿ-secret")]);
        for encoding in [
            data_encoding::BASE64,
            data_encoding::BASE64_NOPAD,
            data_encoding::BASE64URL,
            data_encoding::BASE64URL_NOPAD,
        ] {
            let encoded = encoding.encode("toy-ÿ-secret".as_bytes());
            assert!(reflects_credential(&encoded, &credentials));
            let nested = encoding.encode(encoding.encode(encoded.as_bytes()).as_bytes());
            assert!(reflects_credential(&nested, &credentials));
            let ordinary = encoding.encode(
                encoding
                    .encode(
                        encoding
                            .encode(b"ordinary text of sufficient length")
                            .as_bytes(),
                    )
                    .as_bytes(),
            );
            let matcher = BodyMatcher::new(&credentials, ordinary.len());
            assert_eq!(matcher.scan(ordinary.as_bytes(), false), Screen::Clean);
        }
        assert!(!reflects_credential("glb-1", &credentials));
    }

    #[test]
    fn output_matching_caps_work_and_fails_closed_on_pathological_input() {
        let credentials = budget_test_credentials();
        let text = format!("!{}", "a".repeat(256 << 10));
        let matcher = BodyMatcher::new(&credentials, text.len());
        assert_eq!(matcher.scan(text.as_bytes(), false), Screen::Indeterminate);
    }

    #[test]
    fn long_prefix_search_is_charged_within_budget() {
        let mut input = vec![b'a'; 1 << 20];
        input[0] = b'!';
        let credentials =
            SentCredentials::for_test(vec![crate::Secret::new(format!("{}b", "a".repeat(8191)))]);
        let matcher = BodyMatcher::with_work(&credentials, 8 << 20);
        assert!(!matcher.reflects(&input, false));
        assert!(matcher.budget().remaining() > 0);
    }

    #[test]
    fn go_status_text_is_used() {
        let e = error(413, b"{}", true, false, &SentCredentials::default());
        assert_eq!(e.api_error().unwrap().message(), "Request Entity Too Large");
    }

    #[test]
    fn retries_follow_operation_policy() {
        for policy in [
            super::super::redirect::Retry::Once,
            super::super::redirect::Retry::NonIdempotent,
        ] {
            assert!(!retryable(StatusCode::SERVICE_UNAVAILABLE, policy));
            assert!(retryable(StatusCode::TOO_MANY_REQUESTS, policy));
        }
        assert!(retryable(
            StatusCode::SERVICE_UNAVAILABLE,
            super::super::redirect::Retry::Repeatable
        ));
    }

    #[test]
    fn object_code_is_not_a_number() {
        let e = error(
            403,
            br#"{"code":{"$serde_json::private::Number":"123"}}"#,
            false,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().code(), "");
    }

    #[test]
    fn large_unknown_field_is_ignored() {
        let body = format!(
            "{{\"unknown\":\"{}\",\"message\":\"denied\"}}",
            "x".repeat(1_000_000)
        );
        let result = classify(
            "test",
            StatusCode::FORBIDDEN,
            Bytes::from(body),
            &[StatusCode::OK],
            (true, false, Retry::Repeatable),
            &SentCredentials::default(),
        )
        .unwrap_err();
        assert_eq!(result.api_error().unwrap().message(), "denied");
    }

    #[test]
    fn invalid_array_field_discards_envelope() {
        let e = error(
            403,
            br#"[{"message":"denied"},{"message":42}]"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn credential_message_non_ascii_is_fixed() {
        let creds = SentCredentials::for_test(vec![crate::Secret::new("toy-key")]);
        let e = error(
            403,
            "{\"message\":\"CLİENT_SECRET\"}".as_bytes(),
            true,
            false,
            &creds,
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn credential_message_ascii_case_insensitive() {
        let creds = SentCredentials::for_test(vec![crate::Secret::new("toy-key")]);
        let e = error(403, br#"{"message":"TOY-KEY"}"#, true, false, &creds);
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn credential_response_only_reads_code_and_message() {
        let creds = SentCredentials::for_test(vec![crate::Secret::new("toy-key")]);
        let e = error(403, br#"{"detail":"peer detail"}"#, true, false, &creds);
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn decimal_array_entry_is_rejected() {
        let e = error(
            403,
            br#"[{"message":"denied"},1.0]"#,
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "Forbidden");
    }

    #[test]
    fn go_203_reason_is_used() {
        let e = error(203, b"{}", true, false, &SentCredentials::default());
        assert_eq!(
            e.api_error().unwrap().message(),
            "Non-Authoritative Information"
        );
    }

    #[test]
    fn unicode_equal_fold_field_names() {
        let e = error(
            403,
            "{\"meſſage\":\"denied\"}".as_bytes(),
            true,
            false,
            &SentCredentials::default(),
        );
        assert_eq!(e.api_error().unwrap().message(), "denied");
    }

    #[test]
    fn success_returns_body() {
        let body = Bytes::from_static(b"result");
        assert_eq!(
            classify(
                "test",
                StatusCode::OK,
                body.clone(),
                &[StatusCode::OK],
                (true, false, super::super::redirect::Retry::Repeatable),
                &SentCredentials::default()
            )
            .unwrap(),
            body
        );
    }
}
