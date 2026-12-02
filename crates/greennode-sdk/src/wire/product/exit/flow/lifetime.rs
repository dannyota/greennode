use super::{Disposition, Producer};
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
