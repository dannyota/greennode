use super::*;

impl Error {
    pub(crate) fn with_receipt_detail<T: ReceiptDetail>(self, detail: T) -> Self {
        let mut error = self.with_private_detail(PrivateReceipt(detail));
        if let Some(detail) = &mut error.detail {
            detail.mark_receipt();
        }
        error
    }

    pub(crate) fn receipt_detail<T: ReceiptDetail>(&self) -> Result<Option<&T>, terminal::Refused> {
        if self.receipt_refused() {
            return Err(terminal::Refused);
        }
        Ok(self.chain().find_map(Self::unchecked_receipt_detail))
    }

    pub(crate) fn own_receipt_detail<T: ReceiptDetail>(
        &self,
    ) -> Result<Option<&T>, terminal::Refused> {
        if self.local_receipt_refusal() {
            return Err(terminal::Refused);
        }
        Ok(self.unchecked_receipt_detail())
    }

    pub(crate) fn unchecked_receipt_detail<T: ReceiptDetail>(&self) -> Option<&T> {
        self.own_detail::<PrivateReceipt<T>>()
            .map(|receipt| &receipt.0)
    }

    pub(super) fn holds_declared_receipt_for(&self, status: Option<u16>) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|detail| detail.covers_declared_status(status))
    }

    pub(crate) fn remove_receipt_details<T: ReceiptDetail>(&mut self) {
        self.remove_details::<PrivateReceipt<T>>(|_| true);
    }

    pub(crate) fn remove_receipt_handles(&mut self) {
        let mut error = Some(self);
        while let Some(node) = error {
            if node.detail.as_ref().is_some_and(Detail::is_receipt) {
                node.detail = None;
            }
            error = node.cause.0.as_deref_mut();
        }
    }

    #[cfg(test)]
    pub(crate) fn holds_response_sources(&self) -> bool {
        self.chain()
            .any(|layer| layer.detail.as_ref().is_some_and(Detail::is_receipt))
    }
}
