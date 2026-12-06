use super::*;

#[derive(Clone)]
pub(in crate::wire::product) struct NoResponseProof {
    request: RequestIdentity,
    rule: super::super::options::FailureRule,
}

crate::error::debug_record!(NoResponseProof unit);
impl crate::error::ReceiptDetail for NoResponseProof {}

impl NoResponseProof {
    pub(in crate::wire::product) fn new(
        request: RequestIdentity,
        rule: super::super::options::FailureRule,
    ) -> Self {
        Self { request, rule }
    }
}

fn failure_refused(error: &Error) -> bool {
    error
        .detail::<super::super::operation::RefusedGuard>()
        .is_some()
        || error
            .detail::<super::super::operation::BodyReadFailure>()
            .is_some()
        || super::super::operation::TerminalGuardRedirect::is_in(error)
        || error.is_body_too_large()
        || error.has_class(crate::ErrorClass::Cancelled)
        || error.has_class(crate::ErrorClass::DeadlineExceeded)
        || error
            .api_error()
            .is_some_and(crate::ApiError::is_invalid_response)
}

pub(super) fn preserve_failure_markers(mut error: Error, original: &Error) -> Error {
    if failure_refused(original)
        && error
            .detail::<super::super::operation::RefusedGuard>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::RefusedGuard);
    }
    if original
        .detail::<super::super::operation::BodyReadFailure>()
        .is_some()
        && error
            .detail::<super::super::operation::BodyReadFailure>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::BodyReadFailure);
    }
    if original.is_body_too_large() && !error.is_body_too_large() {
        error = error.with_body_too_large();
    }
    error
}

impl Error {
    pub(crate) fn no_response_allows(
        &self,
        operation: &str,
        method: &str,
        route: &str,
        target: &Url,
        context: &crate::RequestContext,
        clock: &dyn crate::Clock,
    ) -> bool {
        context.check(clock).is_none()
            && !failure_refused(self)
            && self
                .receipt_detail::<NoResponseProof>()
                .is_some_and(|proof| {
                    proof.rule.permits_no_response()
                        && proof
                            .request
                            .matches_target(operation, method, route, target)
                })
    }

    pub(crate) fn declared_failure_sources(
        &self,
        status: StatusCode,
        operation: &'static str,
        method: &str,
        route: &str,
        target: &Url,
        predicate: impl FnOnce(&[u8]) -> bool,
    ) -> Result<SourceSet, Box<Error>> {
        let refused = || super::super::guard::guard_refusal(operation);
        if failure_refused(self) {
            return Err(refused());
        }
        let source = self.classified_source().ok_or_else(refused)?;
        if !source.failure_rule.is_some_and(|rule| rule.permits(status))
            || source.status != status
            || !source
                .request
                .matches_target(operation, method, route, target)
        {
            return Err(refused());
        }
        let sources = source.proof.sources()?;
        let mut receipts = sources.receipts();
        let (Some(receipt), None) = (receipts.next(), receipts.next()) else {
            return Err(refused());
        };
        if !predicate(receipt.body()) {
            return Err(refused());
        }
        Ok(sources.clone())
    }
}
