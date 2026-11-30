use super::{SentCredentials, Source};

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

    pub(in crate::wire::product) fn check_acknowledged(
        &self,
        credentials: &SentCredentials,
    ) -> Option<Box<crate::Error>> {
        self.acknowledged.as_ref()?.refusal(credentials)
    }
}
