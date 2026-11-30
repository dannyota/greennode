use super::Evidence;

impl Evidence {
    pub(crate) fn guard_checkpoint(&self) -> usize {
        self.guards.len()
    }

    pub(crate) fn discard_guards_after(&mut self, checkpoint: usize) {
        self.discard_guards_in(checkpoint..self.guards.len());
    }

    pub(crate) fn advance_poll_receipts(&mut self, start: usize, latest_end: &mut usize) {
        if self.guard_checkpoint() > *latest_end {
            self.discard_guards_in(start..*latest_end);
            *latest_end = self.guard_checkpoint();
        }
    }

    fn discard_guards_in(&mut self, range: std::ops::Range<usize>) {
        for proof in self.guards.drain(range) {
            self.guard_bytes -= proof.retained_bytes();
        }
    }
}
