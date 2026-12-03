use super::{DecisionPrice, guard_refusal};
use crate::Error;
use crate::wire::product::{
    absence::{ClassifiedMode, RequestIdentity},
    evidence::Evidence,
    output::Operands,
    response::{Clean, ReceiptMatcher},
};
use bytes::Bytes;
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};
use zeroize::Zeroizing;

pub(in crate::wire::product) struct BoundId {
    pub(in crate::wire::product) value: Zeroizing<String>,
    pub(in crate::wire::product) revoked: AtomicBool,
}

impl BoundId {
    pub(in crate::wire::product) fn bytes(value: &str) -> Option<usize> {
        value
            .len()
            .checked_add(2 * std::mem::size_of::<Arc<Self>>())
    }
}

pub(in crate::wire::product) struct Proof {
    pub(in crate::wire::product) id: &'static str,
    body: Bytes,
    not_found_stream: bool,
    discovery_stream: bool,
    billing_history: bool,
    classified_mode: Option<ClassifiedMode>,
    pub(super) request: Option<RequestIdentity>,
    price: OnceLock<DecisionPrice>,
    operands: OnceLock<Operands>,
    acknowledged_ids: Mutex<Vec<Arc<BoundId>>>,
    #[cfg(test)]
    checks: std::sync::atomic::AtomicUsize,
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
            billing_history: false,
            classified_mode: None,
            request: None,
            price: OnceLock::new(),
            operands: OnceLock::new(),
            acknowledged_ids: Mutex::default(),
            #[cfg(test)]
            checks: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(in crate::wire::product) fn discovery_stream(&mut self) {
        self.discovery_stream = true;
    }

    pub(super) fn billing_history(&mut self) {
        self.billing_history = true;
    }

    pub(in crate::wire::product) fn checked_retained_bytes(&self) -> Option<usize> {
        let bytes = self
            .body
            .len()
            .checked_add(self.operands.get().map_or(0, Operands::bytes))?;
        self.acknowledged_ids
            .lock()
            .ok()?
            .iter()
            .try_fold(bytes, |bytes, id| {
                bytes.checked_add(BoundId::bytes(&id.value)?)
            })
    }

    pub(in crate::wire::product) fn classified_mode(&mut self, mode: ClassifiedMode) {
        self.classified_mode = Some(mode);
    }

    pub(in crate::wire::product) fn refusal(&self) -> Box<Error> {
        if let Some(ids) = self.acknowledged_ids() {
            for id in ids.iter() {
                id.revoked.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        guard_refusal(self.id)
    }

    pub(in crate::wire::product) fn request(&self) -> Option<&RequestIdentity> {
        self.request.as_ref()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn record_cached_flow(&self) {
        if let Some(request) = &self.request {
            request.record_cached_flow(&self.body);
        }
    }

    pub(in crate::wire::product) fn can_add_operands(&self, id: &str) -> bool {
        self.id == id && self.operands.get().is_none()
    }

    pub(in crate::wire::product) fn keep_operands(&self, operands: Operands) -> Option<()> {
        self.operands.set(operands).ok()
    }

    pub(in crate::wire::product) fn acknowledged_ids(
        &self,
    ) -> Option<std::sync::MutexGuard<'_, Vec<Arc<BoundId>>>> {
        self.acknowledged_ids.lock().ok()
    }

    pub(in crate::wire::product) fn attach_price(&self, price: DecisionPrice) -> bool {
        self.price.set(price).is_ok()
    }

    pub(in crate::wire::product) fn with_price(&self, price: DecisionPrice) -> Option<Self> {
        if self.price.get().is_some() {
            return None;
        }
        let ids: Vec<_> = self
            .acknowledged_ids
            .lock()
            .ok()?
            .iter()
            .map(|id| {
                Arc::new(BoundId {
                    value: id.value.clone(),
                    revoked: AtomicBool::new(id.revoked.load(std::sync::atomic::Ordering::Relaxed)),
                })
            })
            .collect();
        let attached = OnceLock::new();
        let _ = attached.set(price);
        let operands = OnceLock::new();
        if let Some(fields) = self.operands.get() {
            let _ = operands.set(fields.clone());
        }
        Some(Self {
            id: self.id,
            body: self.body.clone(),
            not_found_stream: self.not_found_stream,
            discovery_stream: self.discovery_stream,
            billing_history: self.billing_history,
            classified_mode: self.classified_mode,
            request: self.request.clone(),
            price: attached,
            operands,
            acknowledged_ids: Mutex::new(ids),
            #[cfg(test)]
            checks: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    pub(in crate::wire::product) fn input_bytes(&self) -> usize {
        self.body.len() + self.operands.get().map_or(0, Operands::input_bytes)
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checks(&self) -> usize {
        self.checks.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(in crate::wire::product) fn acknowledgement_revoked(&self) -> bool {
        self.acknowledged_ids().is_none_or(|ids| {
            ids.iter()
                .any(|id| id.revoked.load(std::sync::atomic::Ordering::Relaxed))
        })
    }

    pub(in crate::wire::product) fn check(
        &self,
        matcher: &ReceiptMatcher<'_>,
    ) -> Option<Box<Error>> {
        if self.acknowledgement_revoked() {
            return Some(self.refusal());
        }
        #[cfg(test)]
        self.checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let screen = if let Some(mode) = self.classified_mode {
            mode.screen(matcher, &self.body)
        } else if self.not_found_stream {
            Evidence::screen_not_found_with(matcher, &self.body)
        } else if self.discovery_stream {
            Evidence::screen_discovery_with(matcher, &self.body, true)
        } else {
            Evidence::screen_peer_with(matcher, &self.body, true)
        };
        (!screen.is_clean()
            || (self.billing_history
                && !Evidence::screen_history_with(matcher, &self.body).is_clean())
            || self
                .request
                .as_ref()
                .is_some_and(|request| !request.is_direct())
            || self
                .price
                .get()
                .is_some_and(|price| price.reflects(matcher))
            || self
                .operands
                .get()
                .is_some_and(|fields| !fields.screen(matcher, self.billing_history).is_clean()))
        .then(|| self.refusal())
    }
}
