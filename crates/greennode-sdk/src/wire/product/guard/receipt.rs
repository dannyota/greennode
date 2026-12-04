use super::{AcknowledgedId, Guarded, Proof, ReceiptClass, guard_refusal};
use crate::Error;
use crate::wire::product::{
    absence::RequestIdentity,
    evidence::Evidence,
    exit::{ReceiptPool, RetainedReceipt},
    response::{Clean, ScanBudget},
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ReceiptPolicy {
    #[default]
    All,
    Transport,
    Guard,
    BillingHistory,
    PrivateIssuance(&'static [&'static str]),
}

#[derive(Default)]
pub(in crate::wire::product) struct ReceiptSlot {
    pub(in crate::wire::product) class: ReceiptClass,
    pub(in crate::wire::product) discovery: bool,
    pub(in crate::wire::product) classified: bool,
    pub(in crate::wire::product) pool: Option<ReceiptPool>,
    retained: std::sync::Mutex<Option<RetainedReceipt>>,
}

pub(crate) struct CleanReceipt<'a> {
    body: &'a [u8],
    clean: Clean,
    request: RequestIdentity,
    policy: ReceiptPolicy,
    pool: Option<ReceiptPool>,
    slot: Option<&'a ReceiptSlot>,
    work: Option<&'a ScanBudget>,
}

enum PendingOperands<'a> {
    None,
    Output(&'a dyn crate::wire::product::output::PublicOutput),
    Acknowledged(&'a str),
}

impl<'a> CleanReceipt<'a> {
    pub(in crate::wire::product) fn new(
        body: &'a [u8],
        clean: Clean,
        request: RequestIdentity,
        policy: ReceiptPolicy,
    ) -> Self {
        Self {
            body,
            clean,
            request,
            policy,
            pool: None,
            slot: None,
            work: None,
        }
    }

    pub(crate) fn body(&self) -> &[u8] {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(producer) = self.request.flow_producer() {
            producer.expose_body();
        }
        self.body
    }

    pub(crate) fn decode<T: super::super::operation::FlowOutput, E>(
        &self,
        decode: impl FnOnce(&[u8]) -> Result<T, E>,
    ) -> Result<T, E> {
        let result = decode(self.body());
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(value) = &result {
            super::super::exit::flow::record_projection(Some(&self.request), value);
        } else if let Some(producer) = self.request.flow_producer() {
            producer.discard();
        }
        result
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn with_pool(mut self, pool: Option<ReceiptPool>) -> Self {
        self.pool = pool;
        self
    }

    pub(in crate::wire::product) fn with_slot(
        mut self,
        pool: Option<ReceiptPool>,
        slot: &'a ReceiptSlot,
        work: &'a ScanBudget,
    ) -> Self {
        self.pool = pool;
        self.slot = Some(slot);
        self.work = Some(work);
        self
    }

    fn class(&self) -> ReceiptClass {
        self.slot.map_or(ReceiptClass::Ordinary, |slot| slot.class)
    }

    fn capture_fresh(
        &self,
        pool: &ReceiptPool,
        class: ReceiptClass,
        operands: PendingOperands<'_>,
        work: &ScanBudget,
    ) -> Option<RetainedReceipt> {
        pool.capture(class, self.policy, self.body.len(), |charge| {
            let fields = match operands {
                PendingOperands::Output(value) => Some(charge.capture_operands(value, work)?),
                _ => None,
            };
            let acknowledgement = match operands {
                PendingOperands::Acknowledged(id) => Some(charge.capture_id(id)?),
                _ => None,
            };
            let mut proof = Proof::new(self.request.operation(), self.body, self.clean);
            if matches!(self.policy, ReceiptPolicy::BillingHistory) {
                proof.billing_history();
            }
            if let Some(slot) = self.slot {
                if slot.discovery {
                    proof.discovery_stream();
                }
                if slot.classified {
                    proof.classified_mode(self.request.classified_mode());
                }
            }
            proof.request = Some(self.request.clone());
            if let Some(fields) = fields {
                proof.keep_operands(fields)?;
            }
            if let Some(acknowledgement) = acknowledgement {
                proof.acknowledged_ids()?.push(acknowledgement);
            }
            Some(proof)
        })
    }

    fn retain_with(
        &self,
        pool: &ReceiptPool,
        class: ReceiptClass,
        operands: PendingOperands<'_>,
    ) -> Result<RetainedReceipt, Box<Error>> {
        let refused = || guard_refusal(self.request.operation());
        let work = self
            .work
            .cloned()
            .unwrap_or_else(|| ScanBudget::for_decision(self.body.len()));
        if !work.charge(0) {
            return Err(refused());
        }
        let mut slot = self
            .slot
            .map(|slot| slot.retained.lock())
            .transpose()
            .map_err(|_| refused())?;
        if let Some(receipt) = slot.as_deref().and_then(Option::as_ref) {
            let receipt = receipt
                .attach(pool)
                .ok_or_else(refused)?
                .with_policy(self.policy);
            match operands {
                PendingOperands::None => {}
                PendingOperands::Output(value) => {
                    receipt
                        .keep_decoded_operands(self.request.operation(), value, &work)
                        .ok_or_else(refused)?;
                }
                PendingOperands::Acknowledged(id) => {
                    receipt.keep_acknowledged_id(id).ok_or_else(refused)?;
                }
            }
            return Ok(receipt);
        }
        let receipt = self
            .capture_fresh(pool, class, operands, &work)
            .ok_or_else(refused)?;
        if let Some(slot) = slot.as_deref_mut() {
            *slot = Some(receipt.clone());
        }
        Ok(receipt)
    }

    pub(in crate::wire::product) fn retain(
        &self,
        pool: &ReceiptPool,
    ) -> Result<RetainedReceipt, Box<Error>> {
        self.retain_with(pool, self.class(), PendingOperands::None)
    }

    fn direct_pool(&self) -> Result<&ReceiptPool, Box<Error>> {
        self.pool
            .as_ref()
            .ok_or_else(|| guard_refusal(self.request.operation()))
    }

    pub(crate) fn guard<T>(self, value: T) -> Result<Guarded<T>, Box<Error>> {
        Ok(Guarded::declared(value, self.retain(self.direct_pool()?)?))
    }

    pub(in crate::wire::product) fn classified(self) -> Result<Guarded<()>, Box<Error>> {
        let proof = self.retain(self.direct_pool()?)?;
        Ok(Guarded::declared((), proof))
    }

    pub(crate) fn guard_source<T: crate::wire::product::output::PublicOutput>(
        self,
        value: T,
        class: ReceiptClass,
        evidence: &Evidence,
    ) -> Result<Guarded<T>, Box<Error>> {
        let pool = evidence
            .receipt_pool()
            .ok_or_else(|| guard_refusal(self.request.operation()))?;
        let class = if self.slot.is_some() {
            self.class()
        } else {
            class
        };
        let proof = self.retain_with(&pool, class, PendingOperands::Output(&value))?;
        Ok(Guarded::declared(value, proof))
    }

    pub(crate) fn bind_id(self, id: &str) -> Result<AcknowledgedId, Box<Error>> {
        let proof = self.retain_with(
            self.direct_pool()?,
            self.class(),
            PendingOperands::Acknowledged(id),
        )?;
        AcknowledgedId::new(id, proof)
    }

    pub(crate) fn bind_secret_id(self, id: &crate::Secret) -> Result<AcknowledgedId, Box<Error>> {
        let value = id.expose_secret();
        let proof = self.retain_with(
            self.direct_pool()?,
            self.class(),
            PendingOperands::Acknowledged(value),
        )?;
        AcknowledgedId::new_secret(value, proof)
    }
}

impl<T> Guarded<T> {
    pub(crate) fn into_checked_parts(
        self,
        evidence: &Evidence,
    ) -> Result<(T, Guarded<()>), Box<Error>> {
        self.recheck(evidence)?;
        let Self { value, sources } = self;
        Ok((value, Guarded { value: (), sources }))
    }
}
