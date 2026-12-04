use super::{Evidence, GuardReads};

pub(crate) struct PollReceipts(GuardReads);

impl PollReceipts {
    pub(crate) fn advance(&mut self) {}
}

impl Evidence {
    pub(crate) fn poll_receipts(&mut self) -> PollReceipts {
        let _ = &self;
        PollReceipts(self.guard_reads())
    }
}
