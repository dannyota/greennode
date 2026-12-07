use super::{ApiError, BodyTooLarge, CredentialExhaustion, Detail, Error, ErrorClass};

#[derive(Debug)]
pub(crate) struct RefusedGuard;
impl super::DetailValue for RefusedGuard {}

#[derive(Debug)]
pub(crate) struct BodyReadFailure;
impl super::DetailValue for BodyReadFailure {}

#[derive(Debug)]
pub(crate) struct DecodeFailure;
impl super::DetailValue for DecodeFailure {}

#[derive(Debug)]
pub(crate) struct TerminalGuardRedirect;
impl super::DetailValue for TerminalGuardRedirect {}

impl TerminalGuardRedirect {
    pub(crate) fn is_in(error: &Error) -> bool {
        error.internal_detail::<Self>().is_some()
    }

    pub(crate) fn mark(error: Error, terminal: bool) -> Error {
        if terminal && !Self::is_in(&error) {
            error.with_outer_detail(Self)
        } else {
            error
        }
    }

    pub(crate) fn preserve(error: Error, original: &Error) -> Error {
        Self::mark(error, Self::is_in(original))
    }
}

#[must_use]
#[derive(Debug)]
pub(crate) struct Refused;

#[derive(Debug)]
pub(crate) enum LookupFailure {
    Refused,
    Fresh(Box<Error>),
}

impl From<Refused> for LookupFailure {
    fn from(_: Refused) -> Self {
        Self::Refused
    }
}

impl From<Box<Error>> for LookupFailure {
    fn from(error: Box<Error>) -> Self {
        Self::Fresh(error)
    }
}

impl LookupFailure {
    pub(crate) fn map_terminal(
        self,
        original: Error,
        mapper: impl FnOnce(Error) -> Error,
    ) -> Error {
        match self {
            Self::Refused => mapper(original.into_terminal()),
            Self::Fresh(error) => *error,
        }
    }

    pub(crate) fn map_preflight(
        self,
        original: Error,
        mapper: impl FnOnce(Error) -> Error,
    ) -> Error {
        let original = original.into_terminal();
        match self {
            Self::Refused => mapper(original),
            Self::Fresh(error) => mapper(original.with_cause(*error)),
        }
    }

    pub(crate) fn into_error(self, original: Error) -> Box<Error> {
        match self {
            Self::Refused => Box::new(original.into_terminal()),
            Self::Fresh(error) => error,
        }
    }
}

impl Error {
    pub(crate) fn into_terminal(mut self) -> Self {
        self.remove_receipt_handles();
        self
    }

    pub(crate) fn check_receipt_refusal(&self) -> Result<(), Refused> {
        if self.receipt_refused() {
            Err(Refused)
        } else {
            Ok(())
        }
    }

    pub(crate) fn receipt_refused(&self) -> bool {
        self.local_receipt_refusal() || self.uncovered_provider_code()
    }

    fn uncovered_provider_code(&self) -> bool {
        let mut receipts: Vec<&Error> = Vec::new();
        for layer in self.chain() {
            if layer.detail.as_ref().is_some_and(Detail::is_receipt) {
                receipts.push(layer);
            }
            let Some(api) = layer.api.as_ref() else {
                continue;
            };
            if api.is_provider_invalid_response()
                && !receipts
                    .iter()
                    .any(|holder| holder.holds_declared_receipt_for(api.observed_status()))
            {
                return true;
            }
            receipts.clear();
        }
        false
    }

    pub(crate) fn local_receipt_refusal(&self) -> bool {
        self.chain().any(|layer| {
            layer.own_detail::<RefusedGuard>().is_some()
                || layer.own_detail::<BodyReadFailure>().is_some()
                || layer.own_detail::<DecodeFailure>().is_some()
                || layer.own_detail::<TerminalGuardRedirect>().is_some()
                || layer.own_detail::<BodyTooLarge>().is_some()
                || layer.own_detail::<CredentialExhaustion>().is_some()
                || (layer.identity
                    && matches!(
                        layer.class,
                        ErrorClass::Cancelled | ErrorClass::DeadlineExceeded
                    ))
                || layer
                    .api
                    .as_ref()
                    .is_some_and(ApiError::is_local_invalid_response)
        })
    }
}
