use super::*;

impl Response {
    pub(crate) fn classify_with_source(
        &self,
        operation: &'static str,
        success: &[http::StatusCode],
        rules: (bool, bool, redirect::Retry),
        allowed_server_errors: &[http::StatusCode],
        evidence: &crate::wire::product::evidence::Evidence,
    ) -> Result<(), Box<crate::Error>> {
        self.classify(operation, success, rules, false)
            .map_err(|mut error| {
                if error.receipt_refused() {
                    return Box::new((*error).without_authorizing_receipts());
                }
                match self.classified_source(operation, allowed_server_errors, evidence) {
                    Some(Ok(source)) => {
                        error.remove_classified_proofs();
                        Box::new(error.with_classified_source(source))
                    }
                    Some(Err(refusal)) => {
                        error.remove_classified_proofs();
                        Box::new(refusal.with_cause((*error).without_authorizing_receipts()))
                    }
                    None => {
                        error.remove_classified_proofs();
                        error
                    }
                }
            })
    }

    fn classified_source(
        &self,
        operation: &'static str,
        allowed_server_errors: &[http::StatusCode],
        evidence: &crate::wire::product::evidence::Evidence,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        self.capture_classified(
            Some(operation),
            allowed_server_errors,
            evidence.receipt_pool(),
        )
    }

    pub(in crate::wire::product) fn not_found_source(
        &self,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        let pool = self.receipt.pool.clone().or_else(|| {
            self.approval
                .as_ref()
                .and_then(|(index, _)| index.receipt_pool())
        });
        self.capture_classified(None, &[], pool)
    }

    fn capture_classified(
        &self,
        operation: Option<&'static str>,
        allowed_server_errors: &[http::StatusCode],
        pool: Option<crate::wire::product::exit::ReceiptPool>,
    ) -> Option<Result<absence::ClassifiedSource, Box<crate::Error>>> {
        if self.body.len() > self.body_cap
            || !(absence::is_not_found_status(self.status)
                || self
                    .failure_rule
                    .is_some_and(|rule| rule.permits(self.status))
                || self.status.is_server_error() && allowed_server_errors.contains(&self.status))
        {
            return None;
        }
        let (policy, screen) = match self.receipt_policy {
            guard::ReceiptPolicy::Guard => (guard::ReceiptPolicy::Guard, self.reflection),
            guard::ReceiptPolicy::Transport
                if operation.is_some()
                    && self
                        .failure_rule
                        .is_some_and(|rule| rule.screens_transport_only()) =>
            {
                (guard::ReceiptPolicy::Transport, self.receipt_screen)
            }
            _ => (guard::ReceiptPolicy::All, self.reflection),
        };
        self.clean_request_with(screen)?;
        let request =
            self.request.as_ref()?.direct_identity().filter(|request| {
                operation.is_none_or(|operation| request.operation() == operation)
            })?;
        let body = guard::CleanReceipt::new(&self.body, screen.clean()?, request.clone(), policy)
            .with_slot(pool, &self.receipt, &self.work);
        let proof = self
            .approval
            .as_ref()
            .and_then(|(index, generation)| index.at_generation(*generation, || body.classified()))
            .unwrap_or_else(|| Err(guard::guard_refusal(request.operation())));
        let proof = proof.and_then(|proof| {
            if operation.is_some() && self.failure_rule.is_some() {
                proof.recheck_with(&self.credentials, &self.work)?;
                return self
                    .approval
                    .as_ref()
                    .and_then(|(index, generation)| index.at_generation(*generation, || proof))
                    .ok_or_else(|| guard::guard_refusal(request.operation()));
            }
            Ok(proof)
        });
        Some(proof.map(|proof| {
            absence::ClassifiedSource::new(
                request,
                self.status,
                proof,
                &self.body,
                self.headers
                    .get(http::header::CONTENT_TYPE)
                    .map_or("", |value| value.to_str().unwrap_or("\u{fffd}")),
                operation.and(self.failure_rule),
            )
        }))
    }

    pub(in crate::wire::product) fn failure_declared(&self) -> bool {
        self.failure_rule.is_some()
    }

    pub(in crate::wire::product) fn with_declared_failure(
        &self,
        mut error: crate::Error,
    ) -> crate::Error {
        if !self
            .failure_rule
            .is_some_and(|rule| rule.permits(self.status))
        {
            return error;
        }
        if error.local_receipt_refusal() {
            return error.without_authorizing_receipts();
        }
        let already = if error.receipt_refused() {
            false
        } else {
            match error.classified_source() {
                Ok(Some(source)) => source.declared_for(self.status),
                Ok(None) => false,
                Err(_) => return error.into_terminal(),
            }
        };
        if error.api_error().is_none_or(|api| {
            api.is_local_invalid_response()
                || api.provenance() != crate::error::ApiProvenance::Response
                || api.observed_response_status() != Some(self.status.as_u16())
        }) || already
        {
            return error;
        }
        let operation = self
            .request
            .as_ref()
            .map_or("", absence::RequestIdentity::operation);
        let pool = self.receipt.pool.clone().or_else(|| {
            self.approval
                .as_ref()
                .and_then(|(index, _)| index.receipt_pool())
        });
        let refusal_error = |mut error: crate::Error, refusal: crate::Error| {
            if self
                .failure_rule
                .is_some_and(|rule| rule.preserves_response_error())
            {
                error.remove_receipt_handles();
                error.with_cause(refusal)
            } else {
                refusal.with_cause(error.without_authorizing_receipts())
            }
        };
        match self.capture_classified(Some(operation), &[], pool) {
            Some(Ok(source)) => {
                if absence::is_not_found_status(self.status) {
                    error.remove_absence();
                }
                error.with_classified_source(source)
            }
            Some(Err(refusal)) => refusal_error(error, *refusal),
            None => refusal_error(error, operation::unsafe_guard_response(operation)),
        }
    }
}
