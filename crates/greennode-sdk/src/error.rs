use std::any::Any;
use std::fmt;

#[path = "error/cause.rs"]
mod cause;
use cause::CauseChain;
#[path = "error/detail.rs"]
mod detail;
use detail::Detail;
pub(crate) use detail::debug_record;
pub(crate) use detail::{debug_reflects, write_debug};
#[path = "error/parts.rs"]
mod parts;
pub(crate) use parts::LoginFailureKind;
pub use parts::{ApiError, LoginError, ServiceAccountLoginError};
#[path = "error/display.rs"]
mod display;
#[path = "error/provenance.rs"]
mod provenance;
pub(crate) use provenance::ApiProvenance;
#[path = "error/recovery.rs"]
mod recovery;
pub use recovery::RecoveryAction;

/// Stable categories for operation failures.
#[derive(Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorClass {
    /// A write outcome could not be confirmed.
    NotSettled,
    /// A write failed.
    Failed,
    /// Authentication failed.
    Auth,
    /// Token cache or TOTP marker is unavailable.
    TokenCache,
    /// A service request failed.
    Api,
    /// A resource was not found.
    NotFound,
    /// Access was denied.
    PermissionDenied,
    /// The service rate-limited the request.
    RateLimited,
    /// Project discovery found no project in the region.
    ProjectNotFound,
    /// Project discovery found multiple matching projects.
    ProjectAmbiguous,
    /// A required project identifier is missing.
    MissingProjectId,
    /// Configuration is invalid.
    InvalidConfig,
    /// Operation input is invalid.
    InvalidInput,
    /// No credentials were found; also classified as invalid configuration.
    NoCredentials,
    /// The credentials file could not be used; also classified as invalid configuration.
    CredentialsFile,
    /// History completeness could not be confirmed.
    HistoryIncomplete,
    /// Pricing discovery returned partial results.
    DiscoveryIncomplete,
    /// The estimate exhausted a request, row, or response limit.
    EstimateLimit,
    /// Local estimate arithmetic produced a non-finite amount.
    EstimateOverflow,
    /// The quote exceeded the allowed price; nothing was ordered.
    PriceAboveMax,
    /// The paid resource quote was zero; nothing was ordered.
    Unpriced,
    /// The operation was cancelled.
    Cancelled,
    /// The operation deadline was reached.
    DeadlineExceeded,
}

crate::error::debug_record!(ErrorClass;
    NotSettled,
    Failed,
    Auth,
    TokenCache,
    Api,
    NotFound,
    PermissionDenied,
    RateLimited,
    ProjectNotFound,
    ProjectAmbiguous,
    MissingProjectId,
    InvalidConfig,
    InvalidInput,
    NoCredentials,
    CredentialsFile,
    HistoryIncomplete,
    DiscoveryIncomplete,
    EstimateLimit,
    EstimateOverflow,
    PriceAboveMax,
    Unpriced,
    Cancelled,
    DeadlineExceeded,
);

#[derive(Debug)]
pub(crate) struct SafeText(String);

impl SafeText {
    const LIMIT: usize = 512;

    #[allow(dead_code)]
    pub(crate) fn new(text: &str, credentials: &[&crate::Secret]) -> Self {
        Self::screened(text, |value| {
            credentials
                .iter()
                .any(|credential| value.contains(credential.expose_secret()))
        })
    }

    pub(crate) fn screened(text: &str, reflects: impl Fn(&str) -> bool) -> Self {
        if reflects(text) {
            return Self(String::new());
        }
        let cleaned = zeroize::Zeroizing::new(text.chars().filter(|c| {
            !c.is_control() && !matches!(*c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
        }).collect::<String>());
        if reflects(&cleaned) {
            return Self(String::new());
        }
        let end = cleaned
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .take_while(|end| *end <= Self::LIMIT)
            .last()
            .unwrap_or(0);
        Self(cleaned[..end].to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Fixed diagnostic for a failure without a service response.
pub enum Diagnostic {
    /// No project quota matched the requested name.
    QuotaNotFound,
}

crate::error::debug_record!(Diagnostic; QuotaNotFound);

impl Diagnostic {
    /// Returns the fixed diagnostic.
    pub fn message(&self) -> &'static str {
        match self {
            Self::QuotaNotFound => "greennode: not found: quota",
        }
    }
}

/// Safe recovery guidance for a write failure.
pub struct RecoveryAdvice(SafeText);

crate::error::debug_record!(RecoveryAdvice(0));

impl RecoveryAdvice {
    pub(crate) fn new(message: &str) -> Self {
        Self(SafeText::new(message, &[]))
    }

    pub(crate) fn screened(candidates: &[&str], reflects: impl Fn(&str) -> bool) -> Option<Self> {
        candidates.iter().find_map(|message| {
            let advice = Self::new(message);
            (!message.is_empty() && advice.message() == *message && !reflects(message))
                .then_some(advice)
        })
    }

    pub(crate) fn screened_with_cause(
        candidates: &[&str],
        cause: &str,
        reflects: impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let cause = Self::screened(&[cause], &reflects)?;
        candidates.iter().find_map(|line| {
            let line = Self::screened(&[line], &reflects)?;
            let joined = format!("{}\n{}", line.message(), cause.message());
            (joined.len() <= SafeText::LIMIT && !reflects(&joined))
                .then_some(Self(SafeText(joined)))
        })
    }

    pub(crate) fn with_details(
        prefix: &str,
        details: impl IntoIterator<Item = SafeText>,
        advice: &str,
        reflects: impl Fn(&str) -> bool,
    ) -> Self {
        let fallback = format!("{prefix}; {advice}");
        let mut message = prefix.to_owned();
        for detail in details {
            let text = detail.as_str();
            let separator = if message.len() == prefix.len() {
                "; "
            } else {
                "\n"
            };
            let remaining =
                SafeText::LIMIT.saturating_sub(message.len() + separator.len() + 2 + advice.len());
            let text = &text[..text.floor_char_boundary(remaining)];
            if !text.is_empty() {
                message.push_str(separator);
                message.push_str(text);
            }
        }
        message.push_str("; ");
        message.push_str(advice);
        if message.len() <= SafeText::LIMIT && !reflects(&message) {
            Self(SafeText(message))
        } else if fallback.len() <= SafeText::LIMIT && !reflects(&fallback) {
            Self(SafeText(fallback))
        } else {
            Self::new("")
        }
    }

    /// Returns the recovery guidance, which can include a sanitized service reason.
    pub fn message(&self) -> &str {
        self.0.as_str()
    }
}

/// Full refusal text for a system tag key, without the generic length cap.
pub struct SystemTagText(pub(crate) String);

crate::error::debug_record!(SystemTagText(0));

impl SystemTagText {
    /// Returns the refusal text.
    pub fn message(&self) -> &str {
        &self.0
    }
}

/// HTTP response status retained in a screened SDK error.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct HttpStatus(http::StatusCode);

#[derive(Debug)]
struct ObservedHttpStatus(http::StatusCode);

impl HttpStatus {
    /// Returns the numeric HTTP response status.
    pub fn as_u16(self) -> u16 {
        self.0.as_u16()
    }
}

crate::error::debug_record!(HttpStatus => |self, formatter| {
    formatter.write_str(self.0.as_str())
});

const DIAGNOSTIC_FALLBACK: &str = "request failed";

/// A categorized failure with optional typed details and a cause chain.
pub struct Error {
    class: ErrorClass,
    identity: bool,
    output_withheld_after_completion: bool,
    fallback_message_reflected: bool,
    display_reflected: bool,
    debug_reflected: bool,
    api: Option<ApiError>,
    login: Option<LoginError>,
    service_login: Option<ServiceAccountLoginError>,
    detail: Option<Detail>,
    cause: CauseChain,
}

/// Returned through [`Error::detail`] when a service preserves the authentication
/// failure identity and withholds the underlying login diagnostic.
pub struct SanitizedAuthentication;

crate::error::debug_record!(SanitizedAuthentication unit);

#[derive(Debug)]
struct BodyTooLarge;

impl Error {
    /// Creates an authentication failure for a custom credential provider.
    pub fn provider_failed() -> Self {
        Self::new(ErrorClass::Auth)
    }

    pub(crate) fn new(class: ErrorClass) -> Self {
        Self {
            class,
            identity: true,
            output_withheld_after_completion: false,
            fallback_message_reflected: false,
            display_reflected: false,
            debug_reflected: false,
            api: None,
            login: None,
            service_login: None,
            detail: None,
            cause: if matches!(
                class,
                ErrorClass::NoCredentials | ErrorClass::CredentialsFile
            ) {
                CauseChain::from(Self::new(ErrorClass::InvalidConfig))
            } else {
                CauseChain::default()
            },
        }
    }
    pub(crate) fn from_public_api(mut api: ApiError) -> Self {
        api.public_route = true;
        Self::from_api(api)
    }
    pub(crate) fn from_api(api: ApiError) -> Self {
        let class = api.http_class().unwrap_or(ErrorClass::Api);
        Self {
            identity: false,
            api: Some(api),
            ..Self::new(class)
        }
    }
    pub(crate) fn with_http_identity(mut self, class: ErrorClass) -> Self {
        if matches!(
            class,
            ErrorClass::Auth
                | ErrorClass::NotFound
                | ErrorClass::PermissionDenied
                | ErrorClass::RateLimited
        ) && (self.class == ErrorClass::Api || self.class == class)
        {
            self.class = class;
            self.identity = true;
        }
        self
    }

    pub(crate) fn preserve_http_identity(self, source: &Self) -> Self {
        let class = source.class();
        if source.has_class(class) {
            self.with_http_identity(class)
        } else {
            self
        }
    }

    fn screen_layer(&mut self, reflects: &impl Fn(&str) -> bool) {
        self.fallback_message_reflected |= reflects(DIAGNOSTIC_FALLBACK);
        if let Some(api) = self.api.as_mut() {
            if api
                .status
                .is_some_and(|status| reflects(&status.to_string()))
            {
                api.status_withheld = true;
                self.identity = true;
            }
            if reflects(api.operation) {
                api.operation_withheld = true;
            }
            if reflects(&api.code) {
                api.code.clear();
            }
            if reflects(&api.message) {
                api.message.clear();
            }
            if api
                .request_cause
                .as_ref()
                .is_some_and(|cause| reflects(cause))
            {
                api.request_cause = None;
            }
            api.screen_display(reflects);
        }
        if let Some(login) = &mut self.login {
            login.screen(reflects);
        }
        if let Some(login) = &mut self.service_login {
            if reflects(login.reason) {
                login.reason = "";
            }
            if login
                .status
                .is_some_and(|status| reflects(&status.to_string()))
            {
                login.status = None;
            }
        }
        if let Some(detail) = &mut self.detail {
            detail.screen_fields(reflects);
        }
        self.screen_recovery(reflects);
        self.screen_service_display(reflects);
        self.display_reflected =
            self.display_reflected || reflects(&zeroize::Zeroizing::new(self.to_string()));
    }

    pub(crate) fn screen_public(self, reflects: &impl Fn(&str) -> bool) -> Self {
        let mut error = self.screen_api(reflects);
        let mut node = Some(&mut error);
        while let Some(current) = node {
            if let Some(detail) = &mut current.detail {
                detail.screen_public(reflects);
            }
            if let Some(api) = &mut current.api {
                api.screen_formatter(reflects);
            }
            if let Some(login) = &mut current.login {
                login.screen_formatter(reflects);
            }
            if let Some(login) = &mut current.service_login {
                login.screen_formatter(reflects);
            }
            current.debug_reflected |= debug_reflects(current, reflects);
            node = current.cause.0.as_deref_mut();
        }
        error
    }

    pub(crate) fn screen_diagnostic_fallback(mut self, reflects: impl Fn(&str) -> bool) -> Self {
        self.fallback_message_reflected |= reflects(DIAGNOSTIC_FALLBACK);
        self
    }

    /// Returns the diagnostic fallback after credential screening.
    pub fn diagnostic_fallback(&self) -> &'static str {
        if self.chain().any(|node| node.fallback_message_reflected) {
            ""
        } else {
            DIAGNOSTIC_FALLBACK
        }
    }

    pub(crate) fn with_cause(mut self, cause: Error) -> Self {
        let mut tail = &mut self.cause.0;
        while let Some(layer) = tail {
            tail = &mut layer.cause.0;
        }
        *tail = Some(Box::new(cause));
        self
    }
    pub(crate) fn with_login(mut self, detail: LoginError) -> Self {
        self.login = Some(detail);
        self
    }
    pub(crate) fn with_service_login(mut self, detail: ServiceAccountLoginError) -> Self {
        self.service_login = Some(detail);
        self
    }
    pub(crate) fn with_http_status(self, status: http::StatusCode) -> Self {
        self.with_outer_detail(HttpStatus(status))
    }

    pub(crate) fn http_status(&self) -> Option<http::StatusCode> {
        self.internal_detail::<HttpStatus>()
            .map(|status| status.0)
            .or_else(|| {
                self.internal_detail::<ObservedHttpStatus>()
                    .map(|status| status.0)
            })
    }

    pub(crate) fn with_observed_http_status(self, status: http::StatusCode) -> Self {
        self.with_outer_detail(ObservedHttpStatus(status))
    }

    pub(crate) fn internal_detail<T: Any>(&self) -> Option<&T> {
        self.chain().find_map(Self::own_detail)
    }

    pub(crate) fn own_detail<T: Any>(&self) -> Option<&T> {
        self.detail.as_ref()?.value().downcast_ref()
    }

    pub(crate) fn with_outer_detail<T: Any + Send + Sync + fmt::Debug>(self, detail: T) -> Self {
        Self {
            class: self.class,
            identity: false,
            output_withheld_after_completion: false,
            fallback_message_reflected: false,
            display_reflected: false,
            debug_reflected: false,
            api: None,
            login: None,
            service_login: None,
            detail: Some(Detail::new(detail)),
            cause: CauseChain::from(self),
        }
    }
    pub(crate) fn bare_body_limit() -> Self {
        Self::new(ErrorClass::Api)
            .with_detail("transport: response body exceeds limit".to_owned())
            .with_body_too_large()
            .with_service_display()
    }

    pub(crate) fn is_body_too_large(&self) -> bool {
        self.detail::<BodyTooLarge>().is_some()
    }
    pub(crate) fn with_body_too_large(self) -> Self {
        self.with_outer_detail(BodyTooLarge)
    }
    pub(crate) fn with_detail<T: Any + Send + Sync + fmt::Debug>(mut self, detail: T) -> Self {
        self.detail = Some(Detail::new(detail));
        self
    }
    pub(crate) fn remove_details<T: Any + Send + Sync>(&mut self, matches: impl Fn(&T) -> bool) {
        let mut error = Some(self);
        while let Some(node) = error {
            if node
                .detail
                .as_ref()
                .and_then(|detail| detail.value().downcast_ref())
                .is_some_and(&matches)
            {
                node.detail = None;
            }
            error = node.cause.0.as_deref_mut();
        }
    }
    /// Returns the outermost category.
    pub fn class(&self) -> ErrorClass {
        self.class
    }
    /// Reports an HTTP 401 from the first API error, including screened replies.
    pub fn is_http_unauthorized(&self) -> bool {
        self.api_error()
            .is_some_and(|api| api.observed_response_status() == Some(401))
    }

    /// Checks the cause chain and maps HTTP 401, 403, 404 and 429 to their categories.
    /// Public routes carry no credential for a 401 to reject. Any API error also matches `Api`.
    pub fn has_class(&self, class: ErrorClass) -> bool {
        self.has_identity(class)
            || self
                .api_error()
                .is_some_and(|api| class == ErrorClass::Api || api.http_class() == Some(class))
    }
    /// Checks explicit category identities in the cause chain without HTTP status mapping.
    pub fn has_identity(&self, class: ErrorClass) -> bool {
        self.chain()
            .any(|layer| layer.identity && layer.class == class)
    }
    /// Returns the first service error in the cause chain, if present.
    pub fn api_error(&self) -> Option<&ApiError> {
        self.chain().find_map(|layer| layer.api.as_ref())
    }
    /// Returns the first IAM login detail in the cause chain, if present.
    pub fn login_error(&self) -> Option<&LoginError> {
        self.chain().find_map(|layer| layer.login.as_ref())
    }
    /// Returns the first service-account login detail in the cause chain, if present.
    pub fn service_account_login_error(&self) -> Option<&ServiceAccountLoginError> {
        self.chain().find_map(|layer| layer.service_login.as_ref())
    }
    /// Returns the first matching typed detail in the cause chain, if present.
    pub fn detail<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.chain()
            .find_map(|layer| layer.detail.as_ref().and_then(Detail::public))
    }
}
impl From<crate::ContextEnd> for Error {
    fn from(end: crate::ContextEnd) -> Self {
        Self::new(match end {
            crate::ContextEnd::Cancelled => ErrorClass::Cancelled,
            crate::ContextEnd::DeadlineExceeded => ErrorClass::DeadlineExceeded,
        })
    }
}

crate::error::debug_record!(Error => |self, f| {
    if self.debug_reflected {
        return f.write_str("");
    }
    f.debug_struct("Error")
        .field("class", &self.class)
        .finish_non_exhaustive()
});
impl std::error::Error for Error {}

/// Whether a failed operation may have dispatched a write.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum WriteDispatch {
    /// No write was attempted.
    NotAWrite,
    /// The write was not sent.
    NotSent,
    /// The write may have reached the service; its outcome is uncertain.
    MayHaveBeenSent,
}

crate::error::debug_record!(WriteDispatch; NotAWrite, NotSent, MayHaveBeenSent);

/// A failure that may retain partial output and write-dispatch state.
pub struct Failure<T> {
    error: Error,
    partial: Option<T>,
    dispatch: WriteDispatch,
    private_delivery: Option<Box<crate::Secret>>,
    debug_reflected: bool,
}
impl<T> Failure<T> {
    pub(crate) fn new(error: Error, partial: Option<T>, dispatch: WriteDispatch) -> Self {
        Self {
            error,
            partial,
            dispatch,
            private_delivery: None,
            debug_reflected: false,
        }
    }
    pub(crate) fn with_private_delivery(mut self, secret: crate::Secret) -> Self {
        self.private_delivery = Some(Box::new(secret));
        self
    }
    pub(crate) fn private_delivery(&self) -> Option<&crate::Secret> {
        self.private_delivery.as_deref()
    }
    pub(crate) fn wrap<U>(
        error: Error,
        partial: Option<T>,
        dispatch: WriteDispatch,
        inner: Failure<U>,
    ) -> Self {
        let dispatch = if inner.dispatch == WriteDispatch::MayHaveBeenSent {
            WriteDispatch::MayHaveBeenSent
        } else {
            dispatch
        };
        Self::new(error.with_cause(inner.error), partial, dispatch)
    }
    pub(crate) fn screen_exit(
        mut self,
        screen_error: impl FnOnce(Error) -> Error,
        reflects: impl FnOnce(&T) -> bool,
        private_reflects: impl FnOnce(&crate::Secret) -> bool,
        reflects_debug: impl Fn(&str) -> bool,
    ) -> Self {
        self.error = screen_error(self.error);
        if self.partial.as_ref().is_some_and(reflects) {
            self.partial = None;
        }
        if self
            .private_delivery
            .as_deref()
            .is_some_and(private_reflects)
        {
            self.private_delivery = None;
        }
        self.debug_reflected |= debug_reflects(&self, &reflects_debug);
        self
    }
    /// Returns the categorized error.
    pub fn error(&self) -> &Error {
        &self.error
    }
    /// Returns partial output when the operation produced it before failing.
    pub fn partial(&self) -> Option<&T> {
        self.partial.as_ref()
    }
    /// Reports whether a write may have been sent.
    pub fn write_dispatch(&self) -> WriteDispatch {
        self.dispatch
    }
    /// Consumes the failure and returns its error, partial output, and dispatch state.
    /// Any separate private delivery is dropped.
    pub fn into_parts(self) -> (Error, Option<T>, WriteDispatch) {
        (self.error, self.partial, self.dispatch)
    }
}
crate::error::debug_record!(Failure<T> => |self, f| {
    if self.debug_reflected {
        return f.write_str("");
    }
    f.debug_struct("Failure")
        .field("error", &self.error)
        .field("has_partial", &self.partial.is_some())
        .field("write_dispatch", &self.dispatch)
        .finish()
});
