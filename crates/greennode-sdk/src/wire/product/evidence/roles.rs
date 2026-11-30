use super::{ScanBudget, SentCredentials, Source};

impl SentCredentials {
    pub(in crate::wire::product) fn transport_only(&self) -> Self {
        self.filtered(|_, source| {
            !matches!(source, Source::Issued | Source::Redaction | Source::Derived)
        })
    }

    pub(in crate::wire::product) fn wire_credentials(&self) -> Self {
        self.filtered(|_, source| {
            matches!(source, Source::Wire | Source::Credential | Source::Bearer)
        })
    }

    pub(in crate::wire::product) fn guard_credentials(&self) -> Self {
        self.filtered(|_, source| !matches!(source, Source::Redaction | Source::Derived))
    }
}

impl super::Evidence {
    pub(crate) fn add_diagnostic_redaction(&mut self, value: &crate::Secret, received: bool) {
        self.credentials.record_from(value, Source::Redaction);
        super::super::exit::admit_local(value, Source::Redaction, received);
    }

    pub(crate) fn mark_incomplete(&mut self) {
        self.credentials.mark_incomplete_signin();
    }

    pub(crate) fn first_bearer_failure(&self) -> Option<Self> {
        if !self.credentials.has_incomplete_signin()
            || !self.credentials.bearers().is_empty()
            || super::super::exit::incomplete_evidence()
        {
            return None;
        }
        let mut credentials = self.credentials.clone();
        credentials.incomplete_signin = false;
        Some(Self::from_credentials(&credentials))
    }

    pub(crate) fn add_issued_secret(&mut self, value: &crate::Secret) -> bool {
        self.add_issued_values(value, None)
    }

    pub(crate) fn add_issued_with_trimmed(&mut self, value: &crate::Secret) -> bool {
        let text = value.expose_secret();
        let trimmed = text.trim();
        self.add_issued_values(value, (trimmed.len() != text.len()).then_some(trimmed))
    }

    fn add_issued_values(&mut self, value: &crate::Secret, trimmed: Option<&str>) -> bool {
        let shared = self.credentials.index_owner();
        let mut batch = SentCredentials::default();
        if shared
            .issue(
                &[value.expose_secret(), trimmed.unwrap_or_default()],
                &mut batch,
            )
            .is_none()
        {
            return false;
        }
        self.credentials.record_from(value, Source::Issued);
        if let Some(trimmed) = trimmed {
            self.credentials
                .record_from(&crate::Secret::new(trimmed), Source::Issued);
        }
        super::super::exit::record(
            &batch,
            &SentCredentials::default(),
            crate::WriteDispatch::NotAWrite,
        );
        true
    }

    pub(crate) fn keep_acknowledgement(
        &mut self,
        id: &super::super::guard::AcknowledgedId,
    ) -> Result<(), Box<crate::Error>> {
        let id = id.attach(self)?;
        id.recheck(self)?;
        self.acknowledged = Some(id);
        Ok(())
    }

    pub(in crate::wire::product) fn check_attempt_proofs(
        &self,
        credentials: &SentCredentials,
        recheck_reads: bool,
    ) -> Option<Box<crate::Error>> {
        let carried = if recheck_reads {
            Vec::new()
        } else {
            self.carried_guards()
        };
        if self.acknowledged.is_none()
            && carried.is_empty()
            && (!recheck_reads || self.guards.lock().is_empty() && self.cached.is_empty())
        {
            return None;
        }
        let counted = if recheck_reads {
            self.guards_after(0)
        } else {
            carried.clone()
        };
        let mut bytes = credentials.receipt_work_bytes();
        if recheck_reads {
            bytes = bytes.saturating_add(self.read_proof_bytes(None));
        } else {
            bytes = carried
                .iter()
                .map(|proof| proof.input_bytes())
                .fold(bytes, usize::saturating_add);
        }
        if let Some(id) = &self.acknowledged {
            let already_counted = counted.iter().any(|proof| id.matches_receipt(proof));
            bytes = bytes.saturating_add(id.input_bytes(!already_counted));
        }
        let budget = ScanBudget::for_decision(bytes);
        self.acknowledged
            .as_ref()
            .and_then(|id| id.refusal(credentials, &budget))
            .or_else(|| {
                if recheck_reads {
                    self.check_read_proofs_with_budget(credentials, &budget)
                } else {
                    crate::wire::product::guard::check_proofs_with(&carried, credentials, &budget)
                }
            })
    }
}
