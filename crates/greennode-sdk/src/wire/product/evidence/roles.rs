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
        self.add_issued_values(&[value])
    }

    pub(crate) fn add_issued_with_trimmed(&mut self, value: &crate::Secret) -> bool {
        let text = value.expose_secret();
        let trimmed = text.trim();
        if trimmed.len() != text.len() {
            self.add_issued_values(&[value, &crate::Secret::new(trimmed)])
        } else {
            self.add_issued_secret(value)
        }
    }

    fn add_issued_values(&mut self, values: &[&crate::Secret]) -> bool {
        let mut batch = SentCredentials::default();
        for value in values {
            batch.record_from(value, Source::Issued);
        }
        if !super::super::exit::admit_registered(&batch, true) {
            return false;
        }
        self.credentials.extend(&batch);
        for value in values {
            super::super::exit::record_redaction(value, false);
        }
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
