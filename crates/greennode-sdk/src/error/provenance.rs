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
    DeclaredProvider,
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

    pub(super) fn declare_provider_code(&mut self) {
        if self.code_origin == CodeOrigin::Provider {
            self.code_origin = CodeOrigin::DeclaredProvider;
        }
    }

    pub(super) fn revoke_declared_provider_code(&mut self) {
        if self.code_origin == CodeOrigin::DeclaredProvider {
            self.code_origin = CodeOrigin::Provider;
        }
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
    pub(crate) fn with_declared_provider_code(self) -> Self {
        self.update_api(ApiError::declare_provider_code)
    }

    pub(super) fn revoke_declared_provider_codes(&mut self) {
        let mut layer = Some(self);
        while let Some(error) = layer {
            if let Some(api) = error.api.as_mut() {
                api.revoke_declared_provider_code();
            }
            layer = error.cause.0.as_deref_mut();
        }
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
            api: self.api.clone().map(|mut api| {
                api.revoke_declared_provider_code();
                api
            }),
            login: self.login.clone(),
            service_login: self.service_login.clone(),
            detail,
            cause: CauseChain::default(),
        }
    }

    pub(crate) fn with_api_diagnostic(self, code: SafeText, message: SafeText) -> Self {
        self.update_api(|api| {
            api.code = code.0;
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

    #[test]
    fn declared_proof_lifts_only_the_provider_code_refusal() {
        let provider = invalid_response(true).with_declared_provider_code();
        assert!(!provider.receipt_refused());
        assert!(
            invalid_response(false)
                .with_declared_provider_code()
                .receipt_refused()
        );
        let refusal = invalid_response(false)
            .with_outer_detail(crate::error::terminal::RefusedGuard)
            .with_cause(invalid_response(true).with_declared_provider_code());
        assert!(refusal.receipt_refused());
        assert!(
            invalid_response(true)
                .with_declared_provider_code()
                .into_terminal()
                .receipt_refused()
        );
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
