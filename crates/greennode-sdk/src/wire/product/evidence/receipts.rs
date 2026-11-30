use super::Evidence;
#[cfg(test)]
use super::Screen;
use crate::wire::product::{
    exit::{ReceiptClass, RetainedReceipt},
    guard::CleanReceipt,
};

impl Evidence {
    pub(in crate::wire::product) fn keep_proof(&mut self, proof: &RetainedReceipt) -> bool {
        if self
            .guards
            .iter()
            .any(|candidate| proof.same_receipt(candidate))
        {
            return true;
        }
        let Some(attached) = self.receipt_pool().and_then(|pool| proof.attach(&pool)) else {
            return false;
        };
        self.guards.push(attached);
        true
    }

    pub(in crate::wire::product) fn keep_read_receipt(
        &mut self,
        receipt: CleanReceipt<'_>,
        class: ReceiptClass,
        discovery: bool,
    ) -> bool {
        let Some(proof) = self
            .receipt_pool()
            .and_then(|pool| receipt.retain(&pool, class, discovery))
        else {
            return false;
        };
        self.guards.push(proof);
        true
    }

    #[cfg(test)]
    pub(crate) fn keep_guard_for_test(&mut self, id: &'static str, body: &[u8]) -> bool {
        let Some(proof) = self.receipt_pool().and_then(|pool| {
            pool.capture(
                crate::wire::product::exit::ReceiptClass::Ordinary,
                body.len(),
                |_| {
                    Some(crate::wire::product::guard::Proof::new(
                        id,
                        body,
                        Screen::Clean.clean().unwrap(),
                    ))
                },
            )
        }) else {
            return false;
        };
        self.guards.push(proof);
        true
    }
}

impl super::SentCredentials {
    pub(in crate::wire::product) fn receipt_filter_work(&self) -> Option<usize> {
        let imported = if self.imported.is_empty() {
            0
        } else {
            2 * crate::wire::product::response::index::MAX_ROOTS
        };
        self.values.len().checked_add(imported)?.checked_add(1)
    }
}
