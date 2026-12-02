use super::{Disposition, Producer, active};
use std::sync::Arc;

#[derive(Default)]
pub(in crate::wire::product) struct ReplyDisposition {
    pub(in crate::wire::product) typed: bool,
    pub(in crate::wire::product) producer: Option<Arc<Producer>>,
}

impl Drop for ReplyDisposition {
    fn drop(&mut self) {
        if let Some(producer) = &self.producer {
            let mut disposition = producer.disposition.lock().expect("flow disposition lock");
            if matches!(*disposition, Disposition::Unopened) {
                *disposition = Disposition::Discarded;
            }
        }
    }
}

impl Producer {
    pub(in crate::wire::product) fn expose_body(&self) {
        let mut disposition = self.disposition.lock().expect("flow disposition lock");
        if matches!(*disposition, Disposition::Unopened) {
            *disposition = Disposition::Pending;
        }
    }
}

#[derive(Clone)]
pub(crate) struct CachedIdentifier(Arc<Producer>);

impl CachedIdentifier {
    pub(crate) fn new(operation: &'static str) -> Self {
        Self(Arc::new(Producer::new(operation)))
    }

    pub(crate) fn register(&self, value: &str) {
        if active() {
            if !self.0.is_decoded() {
                self.0.record_identifier(value, "cached identifier");
            }
            self.0.register_cached();
        }
    }
}
