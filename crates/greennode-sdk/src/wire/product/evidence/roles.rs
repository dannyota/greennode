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
