use std::sync::{Arc, atomic::Ordering};

use super::{AcknowledgedId, BoundId};
use crate::Error;
use crate::wire::product::{evidence::Evidence, exit::CachedReceipt};

#[derive(Clone)]
pub(crate) struct DetachedAcknowledgement {
    id: Arc<BoundId>,
    proof: CachedReceipt,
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
        Ok(AcknowledgedId {
            id: self.id.clone(),
            proof,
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
    pub(crate) fn detach(&self) -> Option<DetachedAcknowledgement> {
        Some(DetachedAcknowledgement {
            id: self.id.clone(),
            proof: self.proof.detach()?,
        })
    }
}
