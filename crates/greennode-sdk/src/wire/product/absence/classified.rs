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

impl Error {
    pub(in crate::wire::product) fn without_authorizing_receipts(mut self) -> Self {
        let exhausted = self.is_credential_exhaustion();
        self.remove_private_details();
        if exhausted {
            self.with_private_detail(crate::error::CredentialExhaustion)
        } else {
            self
        }
    }
}

fn failure_refused(error: &Error) -> bool {
    error.receipt_refused()
}

pub(super) fn preserve_failure_markers(mut error: Error, original: &Error) -> Error {
    if failure_refused(original)
        && error
            .internal_detail::<super::super::operation::RefusedGuard>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::RefusedGuard);
    }
    if original
        .internal_detail::<super::super::operation::BodyReadFailure>()
        .is_some()
        && error
            .internal_detail::<super::super::operation::BodyReadFailure>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::BodyReadFailure);
    }
    if original
        .internal_detail::<super::super::operation::DecodeFailure>()
        .is_some()
        && error
            .internal_detail::<super::super::operation::DecodeFailure>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::DecodeFailure);
    }
    if original
        .internal_detail::<super::super::operation::TerminalGuardRedirect>()
        .is_some()
        && error
            .internal_detail::<super::super::operation::TerminalGuardRedirect>()
            .is_none()
    {
        error = error.with_outer_detail(super::super::operation::TerminalGuardRedirect);
    }
    if original.is_credential_exhaustion() && !error.is_credential_exhaustion() {
        error = error.with_private_detail(crate::error::CredentialExhaustion);
    }
    if original.is_body_too_large() && !error.is_body_too_large() {
        error = error.with_body_too_large();
    }
    error
}

impl Error {
    pub(crate) fn no_response_allows(
        &self,
        target: &super::super::operation::RequestTarget,
        context: &crate::RequestContext,
        clock: &dyn crate::Clock,
    ) -> Result<bool, crate::error::terminal::LookupFailure> {
        let proof = self.receipt_detail::<NoResponseProof>()?;
        if let Some(end) = context.check(clock) {
            return Err(crate::error::terminal::LookupFailure::Fresh(Box::new(
                end.into(),
            )));
        }
        Ok(proof.is_some_and(|proof| {
            proof.rule.permits_no_response()
                && proof.request.matches_target(
                    target.operation,
                    target.method.as_str(),
                    target.route,
                    &target.url,
                )
        }))
    }

    pub(crate) fn declared_failure_sources(
        &self,
        status: StatusCode,
        target: &super::super::operation::RequestTarget,
        predicate: impl FnOnce(&[u8]) -> bool,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        self.check_receipt_refusal()?;
        let Some(source) = self.classified_source()? else {
            return Ok(None);
        };
        if !source.failure_rule.is_some_and(|rule| rule.permits(status))
            || source.status != status
            || !source.request.matches_target(
                target.operation,
                target.method.as_str(),
                target.route,
                &target.url,
            )
        {
            return Ok(None);
        }
        let sources = source.proof.sources()?;
        let mut receipts = sources.receipts();
        let (Some(receipt), None) = (receipts.next(), receipts.next()) else {
            return Err(crate::error::terminal::LookupFailure::Refused);
        };
        if !predicate(receipt.body()) {
            return Ok(None);
        }
        Ok(Some(sources.clone()))
    }

    pub(in crate::wire::product) fn declared_status_sources(
        &self,
        status: u16,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Ok(status) = StatusCode::from_u16(status) else {
            return Ok(None);
        };
        self.check_receipt_refusal()?;
        let Some(source) = self.classified_source()? else {
            return Ok(None);
        };
        if !source.declared_for(status) {
            return Ok(None);
        }
        Ok(Some(source.proof.sources()?.clone()))
    }
}
