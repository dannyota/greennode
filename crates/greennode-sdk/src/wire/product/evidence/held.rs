use super::{Evidence, SentCredentials, Source};

#[derive(Clone, Copy)]
pub(crate) enum HeldRoles {
    All,
    Transport,
    WithoutOperationPasswords,
}

pub(crate) struct HeldEvidence(Evidence);

impl Clone for HeldEvidence {
    fn clone(&self) -> Self {
        Self(Evidence::from_credentials(&self.0.credentials))
    }
}

impl std::fmt::Debug for HeldEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldEvidence([redacted])")
    }
}

pub(crate) trait Redactor {
    fn text_reflects(&self, text: &str) -> bool;
    fn id_reflects(&self, text: &str) -> bool;
    fn can_retain_partial(&self) -> bool;
}

impl Redactor for Evidence {
    fn text_reflects(&self, text: &str) -> bool {
        Evidence::text_reflects(self, text)
    }

    fn id_reflects(&self, text: &str) -> bool {
        Evidence::id_reflects(self, text)
    }

    fn can_retain_partial(&self) -> bool {
        Evidence::can_retain_partial(self)
    }
}

impl Redactor for HeldEvidence {
    fn text_reflects(&self, text: &str) -> bool {
        !self.complete() || self.0.text_reflects(text)
    }

    fn id_reflects(&self, text: &str) -> bool {
        !self.complete() || self.0.id_reflects(text)
    }

    fn can_retain_partial(&self) -> bool {
        self.complete() && self.0.can_retain_partial()
    }
}

impl Evidence {
    pub(crate) fn held(&self, roles: HeldRoles) -> HeldEvidence {
        let incomplete = self.credentials.has_incomplete_signin()
            || crate::wire::product::exit::incomplete_evidence()
            || self.credentials.shared_index().incomplete();
        let mut credentials = match roles {
            HeldRoles::All => self.credentials.detached(),
            HeldRoles::Transport => self.credentials.transport_only().detached(),
            HeldRoles::WithoutOperationPasswords => self
                .credentials
                .filtered(|_, source| source != Source::OperationPassword)
                .detached(),
        };
        if incomplete {
            credentials.mark_incomplete_signin();
        }
        HeldEvidence(Self::from_credentials(&credentials))
    }
}

impl HeldEvidence {
    pub(crate) fn isolated(record: impl FnOnce(&mut SentCredentials)) -> Self {
        let mut credentials = SentCredentials::isolated();
        record(&mut credentials);
        Self(Evidence::from_credentials(&credentials))
    }

    fn complete(&self) -> bool {
        !self.0.credentials.has_incomplete_signin()
    }

    pub(crate) fn complete_credentials(&self) -> Option<&SentCredentials> {
        self.complete().then(|| self.credentials())
    }

    pub(crate) fn credentials(&self) -> &SentCredentials {
        &self.0.credentials
    }

    pub(crate) fn credential_forms_reflect(&self, text: &str) -> bool {
        !self.complete()
            || crate::wire::product::response::reflects_credential_forms(text, self.credentials())
    }

    #[cfg(test)]
    pub(crate) fn holds_receipts(&self) -> bool {
        self.0.guard_checkpoint() != 0 || !self.0.cached_checks().is_empty()
    }

    #[cfg(test)]
    pub(crate) fn mark_incomplete(&mut self) {
        self.0.mark_incomplete();
    }
}

#[cfg(test)]
mod scan;
