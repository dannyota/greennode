use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Evidence, GuardReads, GuardRecord};
use crate::wire::product::exit::RetainedReceipt;

#[derive(Default)]
pub(super) struct GuardReceipts(Arc<Mutex<Vec<GuardRecord>>>);

impl GuardReceipts {
    pub(super) fn lock(&self) -> MutexGuard<'_, Vec<GuardRecord>> {
        lock(&self.0)
    }
}

fn lock(records: &Mutex<Vec<GuardRecord>>) -> MutexGuard<'_, Vec<GuardRecord>> {
    records.lock().unwrap_or_else(PoisonError::into_inner)
}

fn live_end(records: &[GuardRecord]) -> usize {
    records
        .iter()
        .rposition(GuardRecord::is_live)
        .map_or(0, |index| index + 1)
}

pub(crate) struct PollReceipts {
    receipts: Arc<Mutex<Vec<GuardRecord>>>,
    start: usize,
    latest_end: usize,
    _guard_reads: GuardReads,
}

impl PollReceipts {
    pub(crate) fn advance(&mut self) {
        let mut records = lock(&self.receipts);
        let end = live_end(&records);
        if end > self.latest_end {
            let start = self.start.min(end);
            let superseded = self.latest_end.min(end);
            records.drain(start..superseded);
            self.latest_end = live_end(&records);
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
            receipts: Arc::clone(&self.guards.0),
            start: checkpoint,
            latest_end: checkpoint,
            _guard_reads: self.guard_reads(),
        }
    }

    pub(crate) fn guard_checkpoint(&self) -> usize {
        live_end(&self.guards.lock())
    }

    pub(crate) fn discard_guards_after(&mut self, checkpoint: usize) {
        self.guards.lock().truncate(checkpoint);
    }

    pub(in crate::wire::product) fn guards_after(&self, checkpoint: usize) -> Vec<RetainedReceipt> {
        self.guards
            .lock()
            .iter()
            .skip(checkpoint)
            .filter_map(GuardRecord::proof)
            .collect()
    }

    pub(in crate::wire::product) fn carried_guards(&self) -> Vec<RetainedReceipt> {
        self.guards
            .lock()
            .iter()
            .filter(|record| record.carried())
            .filter_map(GuardRecord::proof)
            .collect()
    }

    pub(in crate::wire::product) fn last_guard(&self) -> Option<RetainedReceipt> {
        self.guards.lock().last().and_then(GuardRecord::proof)
    }

    pub(in crate::wire::product) fn price_proof(
        &mut self,
        price: crate::wire::product::guard::DecisionPrice,
    ) -> Option<RetainedReceipt> {
        let proof = self.last_guard()?;
        proof.attach_price(price).then_some(proof)
    }

    pub(in crate::wire::product) fn recheck_guards(
        &self,
        credentials: &super::SentCredentials,
    ) -> Option<Box<crate::Error>> {
        crate::wire::product::guard::check_proofs(&self.guards_after(0), credentials)
    }
}
