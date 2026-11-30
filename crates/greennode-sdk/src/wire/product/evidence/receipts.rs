#[cfg(test)]
use super::Screen;
use super::{CachedCheck, Evidence, ScanBudget, SentCredentials};
use crate::wire::product::{exit::RetainedReceipt, guard::CleanReceipt};

use std::sync::{Arc, Mutex};

pub(super) enum GuardRecord {
    Retained(RetainedReceipt),
    Pending(Arc<Mutex<PendingGuard>>),
}

impl GuardRecord {
    pub(super) fn proof(&self) -> Option<RetainedReceipt> {
        match self {
            Self::Retained(proof) => Some(proof.clone()),
            Self::Pending(guard) => guard.lock().ok()?.proof.clone(),
        }
    }

    fn accept_matching(&self, expected: &RetainedReceipt) -> bool {
        match self {
            Self::Retained(proof) => proof.same_receipt(expected),
            Self::Pending(guard) => guard.lock().is_ok_and(|mut guard| {
                if guard
                    .proof
                    .as_ref()
                    .is_some_and(|proof| proof.same_receipt(expected))
                {
                    guard.accepted = true;
                    return true;
                }
                false
            }),
        }
    }
}

pub(super) struct PendingGuard {
    proof: Option<RetainedReceipt>,
    accepted: bool,
}

pub(in crate::wire::product) struct PendingRead(Arc<Mutex<PendingGuard>>);

impl PendingRead {
    pub(in crate::wire::product) fn accept(&self) {
        if let Ok(mut guard) = self.0.lock() {
            guard.accepted = true;
        }
    }
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock()
            && !guard.accepted
        {
            guard.proof.take();
        }
    }
}

impl Evidence {
    fn push_guard(&mut self, record: GuardRecord) {
        self.discard_guards_after(self.guard_checkpoint());
        self.guards.push(record);
    }

    pub(in crate::wire::product) fn keep_proof(&mut self, proof: &RetainedReceipt) -> bool {
        if self
            .guards
            .iter()
            .any(|record| record.accept_matching(proof))
        {
            return true;
        }
        let Some(attached) = self.receipt_pool().and_then(|pool| proof.attach(&pool)) else {
            return false;
        };
        self.push_guard(GuardRecord::Retained(attached));
        true
    }

    pub(in crate::wire::product) fn keep_read_receipt(
        &mut self,
        receipt: CleanReceipt<'_>,
    ) -> Result<PendingRead, Box<crate::Error>> {
        let pool = self
            .receipt_pool()
            .ok_or_else(|| crate::wire::product::guard::guard_refusal(""))?;
        let guard = Arc::new(Mutex::new(PendingGuard {
            proof: Some(receipt.retain(&pool)?),
            accepted: false,
        }));
        self.push_guard(GuardRecord::Pending(guard.clone()));
        Ok(PendingRead(guard))
    }

    pub(crate) fn keep_decoded_operands(
        &mut self,
        operation: &'static str,
        value: &impl crate::wire::product::output::PublicOutput,
    ) -> Result<(), Box<crate::Error>> {
        let invalid = || crate::wire::product::guard::guard_refusal(operation);
        let proof = self
            .last_guard()
            .filter(|proof| proof.can_add_operands(operation))
            .ok_or_else(invalid)?;
        let budget = ScanBudget::for_decision(proof.input_bytes());
        if proof
            .keep_decoded_operands(operation, value, &budget)
            .is_none()
        {
            self.guards.pop();
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn keep_cached_check<F>(
        &mut self,
        id: &'static str,
        bytes: usize,
        copy: impl FnOnce() -> F,
    ) -> Result<(), Box<crate::Error>>
    where
        F: Fn(&SentCredentials, &ScanBudget) -> Option<Box<crate::Error>> + Send + Sync + 'static,
    {
        let (charge, check) = self
            .receipt_pool()
            .and_then(|pool| pool.capture_bytes(bytes, copy))
            .ok_or_else(|| crate::wire::product::guard::guard_refusal(id))?;
        self.cached.push(CachedCheck {
            bytes,
            check: Arc::new(check),
            _charge: charge,
        });
        Ok(())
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
        self.push_guard(GuardRecord::Retained(proof));
        true
    }
}

impl super::SentCredentials {
    pub(in crate::wire::product) fn receipt_work_bytes(&self) -> usize {
        let roots_per_value = crate::wire::product::response::index::MAX_ROOTS.div_ceil(12);
        self.values.iter().fold(0usize, |bytes, value| {
            bytes
                .saturating_add(value.expose_secret().len())
                .saturating_add(roots_per_value)
        })
    }

    pub(in crate::wire::product) fn receipt_filter_work(&self) -> Option<usize> {
        let imported = if self.imported.is_empty() {
            0
        } else {
            2 * crate::wire::product::response::index::MAX_ROOTS
        };
        self.values.len().checked_add(imported)?.checked_add(1)
    }
}
