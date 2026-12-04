use std::sync::{Arc, atomic::Ordering};

use super::{AcknowledgedId, BoundId, SourceSet};
use crate::Error;
use crate::wire::product::{evidence::Evidence, exit::CachedReceipt};

#[derive(Clone)]
pub(crate) struct DetachedAcknowledgement {
    id: Arc<BoundId>,
    proof: CachedReceipt,
    #[cfg(any(test, feature = "test-support"))]
    secret: bool,
}

impl DetachedAcknowledgement {
    pub(crate) fn attach(&self, evidence: &Evidence) -> Result<AcknowledgedId, Box<Error>> {
        let Some(proof) = evidence
            .receipt_pool()
            .and_then(|pool| self.proof.attach(&pool))
        else {
            self.id.revoked.store(true, Ordering::Relaxed);
            return Err(self.proof.proof().refusal());
        };
        #[cfg(any(test, feature = "test-support"))]
        if super::super::exit::flow::active() {
            proof.record_cached_flow();
        }
        Ok(AcknowledgedId {
            id: self.id.clone(),
            proof,
            #[cfg(any(test, feature = "test-support"))]
            secret: self.secret,
        })
    }

    pub(crate) fn recheck<'a>(&'a self, evidence: &Evidence) -> Result<&'a str, Box<Error>> {
        if let Err(error) = self
            .attach(evidence)
            .and_then(|acknowledged| acknowledged.recheck(evidence).map(drop))
        {
            self.id.revoked.store(true, Ordering::Relaxed);
            return Err(error);
        }
        Ok(self.id.value.as_str())
    }
}

impl AcknowledgedId {
    pub(crate) fn sources(&self) -> SourceSet {
        SourceSet::one(self.proof.clone())
    }

    pub(crate) fn detach(&self) -> Option<DetachedAcknowledgement> {
        Some(DetachedAcknowledgement {
            id: self.id.clone(),
            proof: self.proof.detach()?,
            #[cfg(any(test, feature = "test-support"))]
            secret: self.secret,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Secret,
        wire::product::{
            absence::{ClassifiedMode, RequestIdentity},
            guard::{CleanReceipt, ReceiptPolicy, decide_with_sources},
            response::Screen,
        },
    };

    #[tokio::test]
    async fn declared_refusal_revokes_only_acknowledgements_from_its_receipt() {
        let ack = crate::wire::product::exit::scope(async {
            let clean = Evidence::new();
            let mut rotated = Evidence::new();
            let pool = clean.receipt_pool().unwrap();
            let target = url::Url::parse("https://example.invalid/v2/projects").unwrap();
            let bind = |body: &[u8], id: &str| {
                let request = RequestIdentity::new(
                    ("test.create", "v2/projects"),
                    &http::Method::POST,
                    (&target, &[], false),
                    &target,
                    ClassifiedMode::Json,
                );
                CleanReceipt::new(
                    body,
                    Screen::Clean.clean().unwrap(),
                    request,
                    ReceiptPolicy::All,
                )
                .with_pool(Some(pool.clone()))
                .bind_id(id)
                .unwrap()
            };
            let dirty = bind(br#"{"ignored":"synthetic-late-acknowledgement"}"#, "item-1");
            let unrelated = bind(br#"{}"#, "item-2");
            assert!(dirty.recheck(&clean).is_ok());
            rotated.add_secret(&Secret::new("synthetic-late-acknowledgement"));
            assert!(decide_with_sources(&rotated, &dirty.sources(), |_| ()).is_err());
            assert!(unrelated.recheck(&clean).is_ok());
            dirty.detach().unwrap()
        })
        .await;
        crate::wire::product::exit::scope(async {
            assert!(ack.recheck(&Evidence::new()).is_err());
        })
        .await;
    }
}
