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
        id.recheck(self)?;
        self.acknowledged = Some(id.clone());
        Ok(())
    }

    pub(in crate::wire::product) fn check_acknowledged(
        &self,
        credentials: &SentCredentials,
    ) -> Option<Box<crate::Error>> {
        self.acknowledged.as_ref()?.refusal(credentials)
    }
}
