use super::{Evidence, Guarded, ScanBudget, SourceSet, guard_refusal};
use crate::Error;
use crate::wire::product::{
    evidence::SentCredentials,
    exit::{CachedReceipt, ReceiptPool, RetainedReceipt},
};

#[derive(Clone)]
pub(crate) struct CachedProof(CachedReceipt);

#[derive(Clone, Default)]
pub(crate) struct CachedSources(Vec<CachedReceipt>);

impl SourceSet {
    pub(crate) fn into_cached(self) -> Result<CachedSources, Box<Error>> {
        if self.is_empty() {
            return Ok(CachedSources::default());
        }
        self.detach()
            .map(CachedSources)
            .ok_or_else(|| guard_refusal(""))
    }
}

impl CachedSources {
    pub(crate) fn sources(&self, evidence: &Evidence) -> Result<SourceSet, Box<Error>> {
        if self.0.is_empty() {
            return Ok(SourceSet::default());
        }
        let sources = SourceSet::import(&self.0, evidence)?;
        #[cfg(any(test, feature = "test-support"))]
        if crate::wire::product::exit::flow::active() {
            for receipt in &self.0 {
                receipt.proof().record_cached_flow();
            }
        }
        Ok(sources)
    }
}

pub(crate) struct CachedValue<T> {
    value: T,
    proof: CachedProof,
}

impl<T> CachedValue<T> {
    pub(crate) fn new(value: T, proof: CachedProof) -> Self {
        Self { value, proof }
    }

    pub(crate) fn get(&self) -> (&T, &CachedProof)
    where
        T: crate::wire::product::operation::FlowOutput,
    {
        #[cfg(any(test, feature = "test-support"))]
        if crate::wire::product::exit::flow::active() {
            crate::wire::product::exit::flow::record_cached_projection(
                self.proof.0.proof().request(),
                &self.value,
            );
            self.proof.register_flow();
        }
        (&self.value, &self.proof)
    }
}

impl Guarded<()> {
    pub(crate) fn into_cached_proof(self) -> Result<CachedProof, Box<Error>> {
        self.into_cached().map(|cached| cached.proof)
    }
}

impl<T> Guarded<T> {
    pub(crate) fn into_cached(self) -> Result<CachedValue<T>, Box<Error>> {
        let mut proofs = self.sources.receipts();
        let proof = proofs.next().ok_or_else(|| guard_refusal(""))?;
        if proofs.next().is_some() {
            return Err(proof.refusal());
        }
        let [receipt] = self
            .sources
            .detach()
            .and_then(|receipts| receipts.try_into().ok())
            .ok_or_else(|| proof.refusal())?;
        Ok(CachedValue::new(self.value, CachedProof(receipt)))
    }
}

impl CachedProof {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn register_flow(&self) {
        if crate::wire::product::exit::flow::active() {
            self.0.proof().record_cached_flow();
        }
    }

    fn attach(&self, pool: Option<ReceiptPool>) -> Result<RetainedReceipt, Box<Error>> {
        pool.and_then(|pool| self.0.attach(&pool))
            .ok_or_else(|| self.0.proof().refusal())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn flow_producer(
        &self,
    ) -> Option<&super::super::exit::flow::Producer> {
        self.0
            .proof()
            .request
            .as_ref()?
            .flow_producer()
            .map(std::sync::Arc::as_ref)
    }

    pub(crate) fn input_bytes(&self) -> usize {
        self.0.proof().input_bytes()
    }

    pub(crate) fn sources(&self, evidence: &Evidence) -> Result<super::SourceSet, Box<Error>> {
        super::SourceSet::import(std::slice::from_ref(&self.0), evidence)
    }

    #[cfg(test)]
    pub(crate) fn checks(&self) -> usize {
        self.0.proof().checks()
    }

    pub(crate) fn recheck(&self, evidence: &Evidence) -> Result<(), Box<Error>> {
        self.recheck_with(
            evidence.credentials(),
            &ScanBudget::for_decision(
                self.input_bytes()
                    .saturating_add(evidence.credentials().receipt_work_bytes()),
            ),
        )
    }

    pub(crate) fn recheck_with(
        &self,
        credentials: &SentCredentials,
        budget: &ScanBudget,
    ) -> Result<(), Box<Error>> {
        if !budget.charge(1) {
            return Err(self.0.proof().refusal());
        }
        let proof = self.attach(credentials.index_owner().receipt_pool())?;
        super::super::exit::check_sources(&super::SourceSet::one(proof), credentials, budget)
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(evidence: &Evidence, id: &'static str) -> SourceSet {
        evidence
            .retain_test_receipt(id, b"{}")
            .unwrap()
            .sources()
            .unwrap()
            .clone()
    }

    #[tokio::test]
    async fn cached_sources_refuse_an_invalid_set_and_an_overfull_attachment() {
        use crate::wire::product::exit;
        let first = exit::scope(async { sources(&Evidence::new(), "test.first") }).await;
        let (second, cached) = exit::scope(async {
            let evidence = Evidence::new();
            let second = sources(&evidence, "test.second");
            let mut combined = second.clone();
            combined.extend(&sources(&evidence, "test.third"));
            (second, combined.into_cached().unwrap())
        })
        .await;
        let mut invalid = first;
        invalid.extend(&second);
        assert!(invalid.into_cached().is_err());
        let second = second.into_cached().unwrap();
        exit::scope(async {
            let evidence = Evidence::new();
            let _reserved: Vec<_> = (0..511)
                .map(|_| evidence.retain_test_receipt("test.reserve", b"{}").unwrap())
                .collect();
            assert!(cached.sources(&evidence).is_err());
            let first_attachment = second.sources(&evidence).unwrap();
            assert!(second.sources(&evidence).is_ok());
            drop(first_attachment);
        })
        .await;
    }

    #[test]
    fn cache_refuses_zero_or_multiple_declared_receipts() {
        let evidence = Evidence::new();
        let first = evidence.retain_test_receipt("test.first", b"{}").unwrap();
        let second = evidence.retain_test_receipt("test.second", b"{}").unwrap();
        assert!(first.clone().with_proofs_of(&second).into_cached().is_err());
        assert!(first.into_cached().is_ok());
    }
}
