use std::sync::{Arc, Mutex, MutexGuard};

use super::{Evidence, GUARD_BYTES, GuardReads, SentCredentials};
use crate::wire::product::{
    guard::{self, Proof},
    operation::unsafe_guard_response,
    output::{FieldScan, PublicOutput},
};

#[derive(Default)]
pub(super) struct GuardReceipts(Arc<Mutex<ReceiptList>>);

#[derive(Default)]
pub(super) struct ReceiptList {
    pub(super) proofs: Vec<Proof>,
    bytes: usize,
}

impl GuardReceipts {
    pub(super) fn lock(&self) -> MutexGuard<'_, ReceiptList> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ReceiptList {
    fn discard(&mut self, range: std::ops::Range<usize>) {
        for proof in self.proofs.drain(range) {
            self.bytes -= proof.retained_bytes();
        }
    }
}

pub(crate) struct PollReceipts {
    receipts: GuardReceipts,
    start: usize,
    latest_end: usize,
    _guard_reads: GuardReads,
}

impl PollReceipts {
    pub(crate) fn advance(&mut self) {
        let mut receipts = self.receipts.lock();
        if receipts.proofs.len() > self.latest_end {
            receipts.discard(self.start..self.latest_end);
            self.latest_end = receipts.proofs.len();
        }
    }
}

impl Drop for PollReceipts {
    fn drop(&mut self) {
        self.advance();
    }
}

impl Evidence {
    pub(crate) fn poll_receipts(&mut self) -> PollReceipts {
        let checkpoint = self.guard_checkpoint();
        PollReceipts {
            receipts: GuardReceipts(Arc::clone(&self.guards.0)),
            start: checkpoint,
            latest_end: checkpoint,
            _guard_reads: self.guard_reads(),
        }
    }

    pub(crate) fn guard_checkpoint(&self) -> usize {
        self.guards.lock().proofs.len()
    }

    pub(crate) fn discard_guards_after(&mut self, checkpoint: usize) {
        let mut receipts = self.guards.lock();
        let end = receipts.proofs.len();
        receipts.discard(checkpoint..end);
    }

    pub(in crate::wire::product) fn keep_proof(&mut self, proof: Proof) -> bool {
        let mut receipts = self.guards.lock();
        let Some(total) = receipts.bytes.checked_add(proof.retained_bytes()) else {
            return false;
        };
        let max_receipts = if proof.catalogue() { 2000 } else { 512 };
        if total > GUARD_BYTES || receipts.proofs.len() >= max_receipts {
            return false;
        }
        receipts.bytes = total;
        receipts.proofs.push(proof);
        true
    }

    pub(in crate::wire::product) fn guards_after(&self, checkpoint: usize) -> Vec<Proof> {
        self.guards.lock().proofs[checkpoint..].to_vec()
    }

    pub(in crate::wire::product) fn retains_guard(&self, proof: &Proof) -> bool {
        self.guards
            .lock()
            .proofs
            .iter()
            .any(|candidate| proof.same_receipt(candidate))
    }

    pub(in crate::wire::product) fn last_guard(&self) -> Option<Proof> {
        self.guards.lock().proofs.last().cloned()
    }

    pub(crate) fn keep_decoded_operands(
        &mut self,
        operation: &'static str,
        value: &impl PublicOutput,
    ) -> Result<(), Box<crate::Error>> {
        let invalid = || Box::new(unsafe_guard_response(operation));
        let mut receipts = self.guards.lock();
        let fields = FieldScan::record(value, GUARD_BYTES - receipts.bytes).ok_or_else(invalid)?;
        let proof = receipts
            .proofs
            .last_mut()
            .filter(|proof| proof.belongs_to(operation))
            .ok_or_else(invalid)?;
        let bytes = fields.bytes();
        proof.keep_operands(fields);
        receipts.bytes += bytes;
        Ok(())
    }

    pub(in crate::wire::product) fn price_proof(
        &mut self,
        price: guard::DecisionPrice,
    ) -> Option<Proof> {
        let mut receipts = self.guards.lock();
        let proof = receipts.proofs.last_mut()?;
        proof.attach_price(price).then(|| proof.clone())
    }

    pub(in crate::wire::product) fn recheck_guards(
        &self,
        credentials: &SentCredentials,
    ) -> Option<Box<crate::Error>> {
        guard::check_proofs(&self.guards.lock().proofs, credentials)
    }
}
