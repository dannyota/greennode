#[cfg(test)]
use super::Screen;
use super::{Evidence, ScanBudget};
use crate::wire::product::response::ReceiptMatcher;

impl Evidence {
    pub(crate) fn cached_payload_reflects(
        &self,
        bytes: usize,
        reflects: impl FnOnce(&ReceiptMatcher<'_>) -> bool,
    ) -> bool {
        let credentials = self.credentials();
        let budget =
            ScanBudget::for_decision(bytes.saturating_add(credentials.receipt_work_bytes()));
        let matcher = super::BodyMatcher::for_receipt(credentials, &budget);
        matcher.selection().is_none() || reflects(&matcher)
    }

    #[cfg(test)]
    pub(crate) fn retain_test_receipt(
        &self,
        id: &'static str,
        body: &[u8],
    ) -> Option<crate::wire::product::guard::Guarded<()>> {
        let proof = self.receipt_pool().and_then(|pool| {
            pool.capture(
                crate::wire::product::exit::ReceiptClass::Ordinary,
                crate::wire::product::guard::ReceiptPolicy::Guard,
                body.len(),
                |_| {
                    Some(crate::wire::product::guard::Proof::new(
                        id,
                        body,
                        Screen::Clean.clean().unwrap(),
                    ))
                },
            )
        })?;
        Some(crate::wire::product::guard::Guarded::declared((), proof))
    }
}

impl super::SentCredentials {
    pub(in crate::wire::product) fn receipt_work_bytes(&self) -> usize {
        self.values
            .iter()
            .map(|value| value.expose_secret().len())
            .sum()
    }
}
