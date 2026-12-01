#[cfg(test)]
use super::Screen;
use super::{CachedCheck, Evidence, ScanBudget};
use crate::wire::product::response::ReceiptMatcher;
use crate::wire::product::{exit::RetainedReceipt, guard::CleanReceipt};

use std::sync::{Arc, Mutex};

pub(super) enum GuardRecord {
    Retained(RetainedReceipt),
    Carried(RetainedReceipt),
    Pending(Arc<Mutex<PendingGuard>>),
}

impl GuardRecord {
    pub(super) fn proof(&self) -> Option<RetainedReceipt> {
        match self {
            Self::Retained(proof) | Self::Carried(proof) => Some(proof.clone()),
            Self::Pending(guard) => guard.lock().ok()?.proof.clone(),
        }
    }

    pub(super) fn is_live(&self) -> bool {
        match self {
            Self::Retained(_) | Self::Carried(_) => true,
            Self::Pending(guard) => guard.lock().is_ok_and(|guard| guard.proof.is_some()),
        }
    }

    pub(super) fn carried(&self) -> bool {
        matches!(self, Self::Carried(_))
    }

    fn carry(&mut self) {
        if let Self::Retained(proof) = self {
            *self = Self::Carried(proof.clone());
        }
    }

    fn merge_matching(&mut self, expected: &RetainedReceipt, carried: bool) -> bool {
        let merge = |proof: &mut RetainedReceipt| {
            if !proof.same_receipt(expected) {
                return false;
            }
            proof.merge_policies(expected);
            true
        };
        match self {
            Self::Retained(proof) | Self::Carried(proof) => {
                if !merge(proof) {
                    return false;
                }
                if carried {
                    self.carry();
                }
                true
            }
            Self::Pending(guard) => {
                let Some(proof) = guard.lock().ok().and_then(|mut guard| {
                    let proof = guard.proof.as_mut()?;
                    if !merge(proof) {
                        return None;
                    }
                    let proof = proof.clone();
                    guard.accepted = true;
                    Some(proof)
                }) else {
                    return false;
                };
                if carried {
                    *self = Self::Carried(proof);
                }
                true
            }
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
        self.guards.lock().push(record);
    }

    pub(in crate::wire::product) fn keep_proof(&mut self, proof: &RetainedReceipt) -> bool {
        self.keep_record(proof, false)
    }

    pub(in crate::wire::product) fn keep_carried(&mut self, proof: &RetainedReceipt) -> bool {
        self.keep_record(proof, true)
    }

    fn keep_record(&mut self, proof: &RetainedReceipt, carried: bool) -> bool {
        if self
            .guards
            .lock()
            .iter_mut()
            .any(|record| record.merge_matching(proof, carried))
        {
            return true;
        }
        let Some(attached) = self.receipt_pool().and_then(|pool| proof.attach(&pool)) else {
            return false;
        };
        self.push_guard(if carried {
            GuardRecord::Carried(attached)
        } else {
            GuardRecord::Retained(attached)
        });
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
            self.guards.lock().pop();
            return Err(invalid());
        }
        Ok(())
    }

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

    pub(crate) fn keep_cached_check<F>(
        &mut self,
        id: &'static str,
        retained_bytes: usize,
        bytes: usize,
        copy: impl FnOnce() -> F,
    ) -> Result<(), Box<crate::Error>>
    where
        F: Fn(&ReceiptMatcher<'_>) -> Option<Box<crate::Error>> + Send + Sync + 'static,
    {
        let (charge, check) = self
            .receipt_pool()
            .and_then(|pool| pool.capture_bytes(retained_bytes, copy))
            .ok_or_else(|| crate::wire::product::guard::guard_refusal(id))?;
        self.cached.push(CachedCheck {
            id,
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
        }) else {
            return false;
        };
        self.push_guard(GuardRecord::Retained(proof));
        true
    }
}

impl super::SentCredentials {
    pub(in crate::wire::product) fn receipt_work_bytes(&self) -> usize {
        self.values
            .iter()
            .map(|value| value.expose_secret().len())
            .sum()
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
