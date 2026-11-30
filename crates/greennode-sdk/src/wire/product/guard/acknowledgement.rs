use std::sync::Arc;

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
        let proof = evidence
            .receipt_pool()
            .and_then(|pool| self.proof.attach(&pool))
            .ok_or_else(|| self.proof.proof().refusal())?;
        Ok(AcknowledgedId {
            id: self.id.clone(),
            proof,
        })
    }

    pub(crate) fn recheck<'a>(&'a self, evidence: &Evidence) -> Result<&'a str, Box<Error>> {
        self.attach(evidence)?.recheck(evidence)?;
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
