use super::{Call, error_class};
use crate::error::SafeText;
use crate::{ApiError, Error, ErrorClass};

impl Call {
    pub(super) fn key_error(&self, status: u16, error: &Error, message: &str) -> Error {
        let source = error
            .chain()
            .filter_map(Error::api_error)
            .find(|api| api.observed_status() == Some(status));
        let api = match source {
            Some(source) => ApiError::new_copying(
                source,
                self.id,
                Some(status),
                SafeText::new(message, &[]),
                false,
            ),
            None => ApiError::new(
                self.id,
                Some(status),
                SafeText::new("", &[]),
                SafeText::new(message, &[]),
                false,
            ),
        };
        wrap_api(api, error_class(status))
    }
}

pub(super) fn explains_write_401(operation: &str) -> bool {
    matches!(
        operation,
        "cdn.DeleteWebAccelerator"
            | "cdn.EnableWebAccelerator"
            | "cdn.DisableWebAccelerator"
            | "cdn.UpdateWebAccelerator"
    )
}

pub(super) fn key_message(status: u16) -> Option<&'static str> {
    match status {
        401 => Some("vCDN API key rejected: check the key and its expiry"),
        403 => Some("vCDN API key not allowed to call this API"),
        _ => None,
    }
}

pub(in crate::cdn) fn api_error(
    operation: &'static str,
    status: u16,
    code: &str,
    message: &str,
    class: ErrorClass,
    retryable: bool,
) -> Error {
    wrap_api(
        ApiError::new(
            operation,
            Some(status),
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            retryable,
        ),
        class,
    )
}

pub(super) fn wrap_api(api: ApiError, class: ErrorClass) -> Error {
    let api = Error::from_api(api);
    if class == ErrorClass::Api {
        api
    } else {
        Error::new(class).with_cause(api)
    }
}
