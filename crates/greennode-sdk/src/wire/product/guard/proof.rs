use super::{DecisionPrice, ReceiptPolicy, guard_refusal};
use crate::Error;
use crate::wire::product::{
    absence::{ClassifiedMode, RequestIdentity},
    evidence::Evidence,
    exit::{ReceiptCharge, ReceiptPool},
    output::Operands,
    response::{BodyMatcher, Clean},
};
use bytes::Bytes;
use std::sync::Arc;

#[derive(Clone)]
pub(in crate::wire::product) struct Proof {
    pub(super) id: &'static str,
    body: Bytes,
    not_found_stream: bool,
    discovery_stream: bool,
    classified_mode: Option<ClassifiedMode>,
    pub(super) request: Option<RequestIdentity>,
    pub(super) policy: ReceiptPolicy,
    price: Option<DecisionPrice>,
    operands: Option<Arc<Operands>>,
    legacy_charge: Option<Arc<ReceiptCharge>>,
    operand_charge: Option<Arc<ReceiptCharge>>,
    #[cfg(test)]
    checks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Proof {
    pub(in crate::wire::product) fn new(id: &'static str, body: &[u8], clean: Clean) -> Self {
        #[cfg(test)]
        super::receipt_test_counts::COPY.with(|count| count.set(count.get() + 1));
        Self {
            id,
            body: Bytes::from_owner(zeroize::Zeroizing::new(body.to_vec())),
            not_found_stream: clean.not_found_stream,
            discovery_stream: false,
            classified_mode: None,
            request: None,
            policy: ReceiptPolicy::Guard,
            price: None,
            operands: None,
            legacy_charge: None,
            operand_charge: None,
            #[cfg(test)]
            checks: std::sync::Arc::default(),
        }
    }

    pub(in crate::wire::product) fn catalogue(&self) -> bool {
        matches!(self.policy, ReceiptPolicy::Catalogue)
    }

    pub(in crate::wire::product) fn discovery_stream(&mut self) {
        self.discovery_stream = true;
    }

    pub(in crate::wire::product) fn same_receipt(&self, other: &Self) -> bool {
        self.body.as_ptr() == other.body.as_ptr()
            && self.body.len() == other.body.len()
            && match (&self.operands, &other.operands) {
                (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }

    pub(in crate::wire::product) fn reserve_legacy(&mut self, pool: &ReceiptPool) -> Option<()> {
        if !self
            .legacy_charge
            .as_ref()
            .is_some_and(|charge| charge.belongs_to(pool))
        {
            self.legacy_charge = Some(Arc::new(
                pool.reserve(None, self.checked_retained_bytes()?)?,
            ));
            self.operand_charge = None;
        }
        Some(())
    }

    pub(in crate::wire::product) fn keep_legacy_operands(
        &mut self,
        operands: Operands,
        charge: ReceiptCharge,
    ) {
        self.keep_operands(operands);
        self.operand_charge = Some(Arc::new(charge));
    }

    pub(in crate::wire::product) fn checked_retained_bytes(&self) -> Option<usize> {
        self.body
            .len()
            .checked_add(self.operands.as_deref().map_or(0, Operands::bytes))
    }

    pub(in crate::wire::product) fn classified_mode(&mut self, mode: ClassifiedMode) {
        self.classified_mode = Some(mode);
    }

    pub(in crate::wire::product) fn refusal(&self) -> Box<Error> {
        guard_refusal(self.id)
    }

    pub(in crate::wire::product) fn selection_policy(&self) -> (usize, u8) {
        self.policy.selection()
    }

    pub(in crate::wire::product) fn belongs_to(&self, id: &str) -> bool {
        self.id == id && self.operands.is_none()
    }

    pub(in crate::wire::product) fn keep_operands(&mut self, operands: Operands) {
        self.operands = Some(std::sync::Arc::new(operands));
    }

    pub(in crate::wire::product) fn attach_price(&mut self, price: DecisionPrice) -> bool {
        if self.price.is_some() {
            return false;
        }
        self.price = Some(price);
        true
    }

    pub(in crate::wire::product) fn input_bytes(&self) -> usize {
        self.body.len() + self.operands.as_deref().map_or(0, Operands::input_bytes)
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checks(&self) -> usize {
        self.checks.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(in crate::wire::product) fn check(&self, matcher: &BodyMatcher<'_>) -> Option<Box<Error>> {
        #[cfg(test)]
        self.checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let screen = if let Some(mode) = self.classified_mode {
            mode.screen(matcher, &self.body)
        } else if self.not_found_stream {
            Evidence::screen_not_found_with(matcher, &self.body)
        } else if self.catalogue() || self.discovery_stream {
            Evidence::screen_discovery_with(matcher, &self.body, true)
        } else {
            Evidence::screen_peer_with(matcher, &self.body, true)
        };
        (!screen.is_clean()
            || self
                .request
                .as_ref()
                .is_some_and(|request| !request.is_direct())
            || self.price.is_some_and(|price| price.reflects(matcher))
            || self
                .operands
                .as_deref()
                .is_some_and(|fields| !fields.screen(matcher).is_clean()))
        .then(|| self.refusal())
    }
}
