use super::*;

pub(super) fn error_text(error: &Error) -> &str {
    if let Some(message) = error
        .api_error()
        .map(ApiError::message)
        .filter(|value| !value.is_empty())
    {
        return message;
    }
    match error.class() {
        ErrorClass::Cancelled => "canceled",
        ErrorClass::DeadlineExceeded => "timed out",
        _ => "request failed",
    }
}

pub(super) fn withhold(error: Error, request: Request) -> Error {
    if let Some(message) = request.withheld
        && let Some(api_error) = error.api_error()
        && api_error.is_for_operation(request.id)
        && api_error.observed_response_status().is_some()
    {
        let code = SafeText::new(api_error.code(), &[]);
        return error.with_api_diagnostic(code, SafeText::new(message, &[]));
    }
    error
}

