use super::{ApiError, BodyTooLarge, CauseChain, Detail, Error, ErrorClass, SafeText};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiProvenance {
    Response,
    Transport,
    BareOverflow,
    Local,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodeOrigin {
    Local,
    Provider,
}

impl ApiProvenance {
    pub(super) fn from_fields(operation: &str, status: Option<u16>) -> Self {
        if operation.is_empty() && status.is_none() {
            Self::Local
        } else {
            Self::Response
        }
    }
}

impl ApiError {
    pub(crate) fn is_invalid_response(&self) -> bool {
        self.invalid_response
    }

    pub(crate) fn is_local_invalid_response(&self) -> bool {
        self.invalid_response && self.code_origin == CodeOrigin::Local
    }

    pub(crate) fn is_provider_invalid_response(&self) -> bool {
        self.invalid_response && self.code_origin == CodeOrigin::Provider
    }

    pub(crate) fn with_provider_code(mut self) -> Self {
        self.code_origin = CodeOrigin::Provider;
        self
    }

    pub(crate) fn provenance(&self) -> ApiProvenance {
        self.provenance
    }

    /// Returns the public status of a classified HTTP response, when available.
    /// An observed status carried only as evidence for a bare body-limit failure is omitted.
    pub fn response_status(&self) -> Option<u16> {
        self.status()
            .filter(|_| self.provenance != ApiProvenance::BareOverflow)
    }

    pub(crate) fn observed_response_status(&self) -> Option<u16> {
        self.observed_status()
            .filter(|_| self.provenance != ApiProvenance::BareOverflow)
    }

    pub(crate) fn http_class(&self) -> Option<ErrorClass> {
        match self.observed_response_status()? {
            401 if !self.public_route => Some(ErrorClass::Auth),
            403 => Some(ErrorClass::PermissionDenied),
            404 => Some(ErrorClass::NotFound),
            429 => Some(ErrorClass::RateLimited),
            _ => None,
        }
    }

    pub(crate) fn fallback_code(status: Option<u16>) -> &'static str {
        match status {
            Some(400) => "BadRequest",
            Some(401) => "Unauthorized",
            Some(403) => "Forbidden",
            Some(404) => "NotFound",
            Some(409) => "Conflict",
            Some(429) => "Throttled",
            Some(500..) => "ServerError",
            Some(400..) => "ClientError",
            _ => "",
        }
    }
}

impl Error {
    pub(crate) fn copying_api(source: &ApiError, message: &str) -> Self {
        let mut api = ApiError::new_copying(
            source,
            source.operation,
            source.status,
            SafeText::new(message, &[]),
            false,
        );
        api.operation_withheld = source.operation_withheld;
        api.status_withheld = source.status_withheld;
        Self::from_api(api)
    }

    pub(crate) fn completed_output_withheld(class: ErrorClass) -> Self {
        Self {
            output_withheld_after_completion: true,
            ..Self::new(class)
        }
    }

    /// Reports that the operation succeeded at the SDK boundary and its result was withheld.
    /// For S3 GET this means the response headers were accepted and the body was closed.
    pub fn output_withheld_after_completion(&self) -> bool {
        self.chain()
            .any(|error| error.output_withheld_after_completion)
    }

    pub(crate) fn copy_classified(&self) -> Self {
        let mut head = self.copy_classified_layer();
        let mut tail = &mut head;
        for layer in self.chain().skip(1) {
            tail = tail.cause.0.insert(Box::new(layer.copy_classified_layer()));
        }
        head
    }

    fn copy_classified_layer(&self) -> Self {
        let detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.value().is::<BodyTooLarge>())
            .map(|_| Detail::new(BodyTooLarge));
        Self {
            class: self.class,
            identity: self.identity,
            output_withheld_after_completion: self.output_withheld_after_completion,
            fallback_message_reflected: self.fallback_message_reflected,
            display_reflected: self.display_reflected,
            debug_reflected: self.debug_reflected,
            api: self.api.clone(),
            login: self.login.clone(),
            service_login: self.service_login.clone(),
            detail,
            cause: CauseChain::default(),
        }
    }

    pub(crate) fn with_api_diagnostic(self, code: SafeText, message: SafeText) -> Self {
        self.update_api(|api| {
            api.invalid_response = code.as_str() == "InvalidResponse";
            api.code = code.0;
            api.code_origin = CodeOrigin::Local;
            api.message = message.0;
        })
    }

    pub(crate) fn without_retryable_api(self) -> Self {
        self.update_api(|api| api.retryable = false)
    }

    pub(crate) fn with_api_operation(self, operation: &'static str) -> Self {
        self.update_api(|api| {
            if !api.operation.is_empty() {
                api.operation = operation;
            }
        })
    }

    fn update_api(mut self, update: impl FnOnce(&mut ApiError)) -> Self {
        let mut layer = Some(&mut self);
        while let Some(error) = layer {
            if let Some(api) = error.api.as_mut() {
                update(api);
                break;
            }
            layer = error.cause.0.as_deref_mut();
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid_response(provider: bool) -> Error {
        let api = ApiError::without_fallback(
            "test.get",
            Some(500),
            SafeText::new("InvalidResponse", &[]),
            SafeText::new("", &[]),
            false,
        );
        Error::from_api(if provider {
            api.with_provider_code()
        } else {
            api
        })
    }

    #[test]
    fn provider_and_local_invalid_response_codes_are_distinct() {
        let local = invalid_response(false);
        let provider = invalid_response(true);
        let (local_api, provider_api) = (local.api_error().unwrap(), provider.api_error().unwrap());
        assert!(local_api.is_local_invalid_response() && !local_api.is_provider_invalid_response());
        assert!(
            provider_api.is_provider_invalid_response()
                && !provider_api.is_local_invalid_response()
        );
        assert!(local_api.is_invalid_response() && provider_api.is_invalid_response());
        assert_eq!(local_api.code(), provider_api.code());
        assert!(local.receipt_refused() && provider.receipt_refused());
        assert!(local.local_receipt_refusal() && !provider.local_receipt_refusal());
    }

    fn copy_of(source: &Error, text_status: Option<u16>) -> Error {
        Error::from_api(ApiError::new_copying(
            source.api_error().unwrap(),
            "test.get",
            text_status,
            SafeText::new("", &[]),
            false,
        ))
    }

    #[test]
    fn explicit_copies_keep_provider_origin_and_text_constructors_stay_local() {
        let provider = invalid_response(true);
        let local = invalid_response(false);
        let copied = copy_of(&provider, Some(500));
        let api = copied.api_error().unwrap();
        assert!(api.is_provider_invalid_response() && !api.is_local_invalid_response());
        let copied_local = copy_of(&local, Some(500));
        assert!(
            copied_local
                .api_error()
                .unwrap()
                .is_local_invalid_response()
        );
        let text = Error::from_api(ApiError::new(
            "test.get",
            Some(500),
            SafeText::new("InvalidResponse", &[]),
            SafeText::new("", &[]),
            false,
        ));
        assert!(text.api_error().unwrap().is_local_invalid_response());
        assert!(copied.receipt_refused() && text.receipt_refused());
        assert!(!copied.local_receipt_refusal() && text.local_receipt_refusal());
    }

    #[test]
    fn copy_keeps_a_blanked_code_and_its_refusal() {
        let source = Error::from_api(
            ApiError::without_fallback(
                "test.get",
                Some(500),
                SafeText::new("InvalidResponse", &[]),
                SafeText::new("", &[]),
                false,
            )
            .with_provider_code(),
        )
        .screen_public(&|text| text == "InvalidResponse");
        let api = source.api_error().unwrap();
        assert!(api.code().is_empty() && api.is_provider_invalid_response());
        assert!(source.receipt_refused());
        let copied = Error::copying_api(api, "withheld");
        let copy = copied.api_error().unwrap();
        assert!(copy.code().is_empty() && copy.is_provider_invalid_response());
        assert!(copied.receipt_refused());
    }

    #[test]
    fn copying_api_keeps_withheld_operation_and_status() {
        let build = || {
            ApiError::without_fallback(
                "test.get",
                Some(500),
                SafeText::new("ServerError", &[]),
                SafeText::new("", &[]),
                false,
            )
        };
        let mut source = build();
        source.operation_withheld = true;
        source.status_withheld = true;
        let copied = Error::copying_api(&source, "withheld");
        let copy = copied.api_error().unwrap();
        assert!(copy.operation().is_empty() && copy.status().is_none());
        assert_eq!(copy.observed_status(), Some(500));
        let plain = Error::copying_api(&build(), "kept");
        let plain = plain.api_error().unwrap();
        assert_eq!((plain.operation(), plain.status()), ("test.get", Some(500)));
    }

    #[test]
    fn api_diagnostic_leaves_no_provider_origin_on_the_new_code() {
        let provider = invalid_response(true);
        assert!(provider.receipt_refused());
        let replaced = provider.with_api_diagnostic(
            SafeText::new("ServerError", &[]),
            SafeText::new("withheld", &[]),
        );
        let api = replaced.api_error().unwrap();
        assert!(!api.is_invalid_response() && !api.is_provider_invalid_response());
        assert!(!replaced.receipt_refused());
        let local = invalid_response(true).with_api_diagnostic(
            SafeText::new("InvalidResponse", &[]),
            SafeText::new("withheld", &[]),
        );
        assert!(local.api_error().unwrap().is_local_invalid_response());
        assert!(local.local_receipt_refusal());
    }

    #[test]
    fn completion_state_survives_screening_and_classified_copies() {
        let error = Error::completed_output_withheld(ErrorClass::Api)
            .with_outer_detail("private diagnostic".to_owned())
            .screen_public(&|_| true)
            .copy_classified()
            .without_metadata();
        assert!(error.output_withheld_after_completion());
        assert!(!Error::new(ErrorClass::Api).output_withheld_after_completion());
        assert!(format!("{error:?}").is_empty());
    }
}
