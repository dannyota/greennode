use crate::error::SafeText;
use crate::wire::product::{
    operation::{Operation, RefusedGuard},
    response,
    sender::SentCredentials,
};
use crate::{ApiError, Error, ErrorClass, LoginError, ServiceAccountLoginError};
use http::StatusCode;

pub(super) const HISTORY_WITHHELD: &str = "billing history response withheld";
const AUTH_WITHHELD: &str = "billing history authentication failed";
const REDACTED: &str = "[redacted]";

pub(super) fn response_error(
    operation: &Operation,
    status: Option<StatusCode>,
    code: &str,
    message: &str,
    retryable: bool,
) -> Error {
    Error::from_api(ApiError::without_fallback(
        operation.id,
        status.map(|value| value.as_u16()),
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        retryable,
    ))
}

pub(super) fn invalid_response(operation: &Operation, status: Option<StatusCode>) -> Error {
    response_error(
        operation,
        status,
        "InvalidResponse",
        HISTORY_WITHHELD,
        false,
    )
}

pub(super) fn status_error(
    operation: &Operation,
    status: StatusCode,
    message: &'static str,
) -> Error {
    let classified = response::classify(
        operation.id,
        status,
        bytes::Bytes::new(),
        &[],
        (true, true, operation.retry),
        &SentCredentials::default(),
    )
    .err();
    let api = classified.as_deref().and_then(Error::api_error);
    let code = if status.is_success() || status.is_redirection() && message == HISTORY_WITHHELD {
        "InvalidResponse"
    } else {
        api.map(ApiError::code)
            .filter(|code| !code.is_empty())
            .unwrap_or("RequestFailed")
    };
    response_error(
        operation,
        Some(status),
        code,
        message,
        api.is_some_and(ApiError::retryable),
    )
}

pub(super) fn safe_request_error(
    operation: &Operation,
    error: Error,
    message: &'static str,
) -> Error {
    let api = error.api_error();
    if error.detail::<RefusedGuard>().is_some() || api.is_some_and(|api| api.message() == message) {
        return error;
    }
    if let Some(login) = error.login_error() {
        return Error::new(error.class()).with_login(LoginError::new(
            AUTH_WITHHELD,
            login.status(),
            login.captcha_suspected(),
        ));
    }
    if let Some(login) = error.service_account_login_error() {
        return Error::new(error.class())
            .with_service_login(ServiceAccountLoginError::new(AUTH_WITHHELD, login.status()));
    }
    if api.is_none() {
        return error;
    }
    let status = api.and_then(|api| StatusCode::from_u16(api.observed_status()?).ok());
    let overflow = error.is_body_too_large();
    let mut safe = match status {
        Some(status) => status_error(operation, status, message),
        None => response_error(
            operation,
            None,
            "RequestFailed",
            message,
            api.is_some_and(ApiError::retryable),
        ),
    }
    .retain_status_visibility(api);
    if overflow {
        safe = safe.with_body_too_large();
    }
    if matches!(
        error.class(),
        ErrorClass::Cancelled | ErrorClass::DeadlineExceeded
    ) {
        return Error::new(error.class()).with_cause(safe);
    }
    safe
}

pub(super) struct Redactor<'a>(response::BodyMatcher<'a>);

impl<'a> Redactor<'a> {
    pub(super) fn new(credentials: &'a SentCredentials, bytes: usize) -> Self {
        Self(response::BodyMatcher::new(credentials, bytes))
    }

    pub(super) fn redact(&self, text: &mut String) -> bool {
        let matcher = &self.0;
        let withheld = !matcher.reflects(REDACTED.as_bytes(), false);
        let fallback = |text: &mut String| {
            if withheld {
                *text = REDACTED.to_owned();
            }
            withheld
        };
        if !matcher.budget().charge(text.len()) || response::has_credential_marker(text) {
            return fallback(text);
        }
        let Some(response::index::HistoryMatch::Spans(spans)) = matcher.history_spans(text) else {
            return fallback(text);
        };
        if spans.is_empty() {
            return !matcher.reflects(text.as_bytes(), false) || fallback(text);
        }
        let mut output = String::new();
        let mut copied = 0;
        for span in spans {
            let kept = &text[copied..span.start];
            if !matcher.budget().charge(kept.len() + REDACTED.len()) {
                return fallback(text);
            }
            output.push_str(kept);
            output.push_str(REDACTED);
            copied = span.end;
        }
        if !matcher.budget().charge(text.len() - copied) {
            return fallback(text);
        }
        output.push_str(&text[copied..]);
        if matcher.reflects(output.as_bytes(), false) {
            return fallback(text);
        }
        *text = output;
        true
    }
}

#[cfg(test)]
mod encoded_redaction_tests {
    use super::*;
    use crate::Secret;

    #[test]
    fn short_history_reflection_does_not_consume_the_page_budget() {
        let credentials = SentCredentials::for_test(vec![Secret::new("toy")]);
        let redactor = Redactor::new(&credentials, 128);
        let mut reflected = String::from("toy");
        let mut clean = String::from("ordinary payment");
        assert!(redactor.redact(&mut reflected));
        assert!(reflected == REDACTED);
        assert!(redactor.redact(&mut clean));
        assert!(clean == "ordinary payment");
    }

    #[test]
    fn history_withholds_encoded_credentials_outside_literal_spans() {
        let credentials = SentCredentials::for_test(vec![Secret::new("toy-history")]);
        let redactor = Redactor::new(&credentials, 48);
        let mut text = String::from("prefix toy%2Dhistory suffix");
        assert!(redactor.redact(&mut text));
        assert!(text == REDACTED);
        let mut clean = String::from("ordinary payment");
        assert!(redactor.redact(&mut clean));
        assert_eq!(clean, "ordinary payment");
    }

    #[test]
    fn history_keeps_neighbors_of_unicode_and_go_escaped_matches() {
        let credentials = SentCredentials::for_test(vec![
            Secret::new("toy-history-ſ"),
            Secret::new("toy<\"\npath\u{2028}"),
        ]);
        let redactor = Redactor::new(&credentials, 128);
        for input in ["éTOY-HISTORY-S雪", "éTOY\\u003C\\\"\\NPATH\\u2028雪"] {
            let mut text = input.to_owned();
            assert!(redactor.redact(&mut text));
            assert!(text == "é[redacted]雪");
        }
    }
}
