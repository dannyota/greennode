use crate::Error;
use crate::wire::product::{
    evidence::{CheckedMembership, Evidence, SentCredentials, SharedIndex, SourceSelection},
    guard::{DecisionPrice, Proof, guard_refusal},
    output::{FieldScan, Operands, PublicOutput},
    response::{BodyMatcher, ScanBudget},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

const ORDINARY_RECEIPTS: usize = 512;
const PAGE_RECEIPTS: usize = 1000;
const RECEIPT_BYTES: usize = 64 << 20;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ReceiptClass {
    #[default]
    Ordinary,
    Page,
}

impl ReceiptClass {
    fn slot(self) -> usize {
        match self {
            Self::Ordinary => 0,
            Self::Page => 1,
        }
    }

    fn limit(self) -> usize {
        match self {
            Self::Ordinary => ORDINARY_RECEIPTS,
            Self::Page => PAGE_RECEIPTS,
        }
    }
}

struct Receipt {
    proof: Proof,
    class: ReceiptClass,
    sealed: Mutex<bool>,
}

impl Receipt {
    fn new(proof: Proof, class: ReceiptClass) -> Arc<Self> {
        Arc::new(Self {
            proof,
            class,
            sealed: Mutex::default(),
        })
    }

    fn key(self: &Arc<Self>) -> usize {
        Arc::as_ptr(self) as usize
    }
}

#[derive(Clone, Default)]
pub(in crate::wire::product) struct ReceiptPool(Arc<Mutex<LiveReceipts>>);

#[derive(Default)]
struct LiveReceipts {
    entries: BTreeMap<usize, Weak<LiveReceipt>>,
    counts: [usize; 2],
    bytes: usize,
}

struct LiveReceipt {
    receipt: Arc<Receipt>,
    charge: ReceiptCharge,
    checked: Mutex<Option<CheckedMembership>>,
}

#[derive(Clone)]
pub(in crate::wire::product) struct CachedReceipt(Arc<Receipt>);

impl CachedReceipt {
    fn seal(receipt: &Arc<Receipt>) -> Option<Self> {
        *receipt.sealed.lock().ok()? = true;
        Some(Self(receipt.clone()))
    }

    pub(in crate::wire::product) fn attach(&self, pool: &ReceiptPool) -> Option<RetainedReceipt> {
        pool.enter(self.0.clone())
    }

    pub(in crate::wire::product) fn is_same(&self, receipt: &RetainedReceipt) -> bool {
        Arc::ptr_eq(&self.0, &receipt.0.receipt)
    }

    pub(in crate::wire::product) fn proof(&self) -> &Proof {
        &self.0.proof
    }
}

#[derive(Clone)]
pub(in crate::wire::product) struct RetainedReceipt(Arc<LiveReceipt>);

impl std::ops::Deref for RetainedReceipt {
    type Target = Proof;

    fn deref(&self) -> &Self::Target {
        &self.0.receipt.proof
    }
}

impl RetainedReceipt {
    pub(in crate::wire::product) fn same_receipt(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.receipt, &other.0.receipt)
    }

    pub(in crate::wire::product) fn detach(&self) -> Option<CachedReceipt> {
        CachedReceipt::seal(&self.0.receipt)
    }

    pub(in crate::wire::product) fn attach(&self, pool: &ReceiptPool) -> Option<Self> {
        if self.0.charge.belongs_to(pool) {
            Some(self.clone())
        } else {
            pool.enter(self.0.receipt.clone())
        }
    }

    pub(in crate::wire::product) fn attach_price(&self, price: DecisionPrice) -> bool {
        self.0
            .receipt
            .sealed
            .lock()
            .is_ok_and(|sealed| !*sealed && self.0.receipt.proof.attach_price(price))
    }

    pub(in crate::wire::product) fn keep_decoded_operands(
        &self,
        id: &str,
        value: &impl PublicOutput,
    ) -> Option<()> {
        let sealed = self.0.receipt.sealed.lock().ok()?;
        if *sealed || !self.belongs_to(id) {
            return None;
        }
        self.keep_operands(self.0.charge.capture_operands(value)?)
    }
}

pub(in crate::wire::product) struct ReceiptCharge {
    pool: Weak<Mutex<LiveReceipts>>,
    class: ReceiptClass,
    bytes: AtomicUsize,
}

impl ReceiptCharge {
    pub(in crate::wire::product) fn belongs_to(&self, pool: &ReceiptPool) -> bool {
        self.pool.as_ptr() == Arc::as_ptr(&pool.0)
    }

    pub(in crate::wire::product) fn capture_operands(
        &self,
        value: &impl PublicOutput,
    ) -> Option<Operands> {
        let pool = self.pool.upgrade()?;
        let mut pool = pool.lock().ok()?;
        let operands = FieldScan::record(value, RECEIPT_BYTES.checked_sub(pool.bytes)?)?;
        let total = pool.bytes.checked_add(operands.bytes())?;
        let receipt_bytes = self
            .bytes
            .load(Ordering::Relaxed)
            .checked_add(operands.bytes())?;
        self.bytes.store(receipt_bytes, Ordering::Relaxed);
        pool.bytes = total;
        Some(operands)
    }
}

impl Drop for ReceiptCharge {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade()
            && let Ok(mut pool) = pool.lock()
        {
            pool.bytes -= *self.bytes.get_mut();
            pool.counts[self.class.slot()] -= 1;
        }
    }
}

impl Drop for LiveReceipt {
    fn drop(&mut self) {
        if let Some(pool) = self.charge.pool.upgrade()
            && let Ok(mut pool) = pool.lock()
            && pool
                .entries
                .get(&self.receipt.key())
                .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
        {
            pool.entries.remove(&self.receipt.key());
        }
    }
}

impl Evidence {
    pub(in crate::wire::product) fn receipt_pool(&self) -> Option<ReceiptPool> {
        self.credentials().index_owner().receipt_pool()
    }
}

impl ReceiptPool {
    fn reserve_locked(
        &self,
        pool: &mut LiveReceipts,
        class: ReceiptClass,
        bytes: usize,
    ) -> Option<ReceiptCharge> {
        let total = pool.bytes.checked_add(bytes)?;
        if total > RECEIPT_BYTES {
            return None;
        }
        let count = pool.counts[class.slot()].checked_add(1)?;
        if count > class.limit() {
            return None;
        }
        pool.counts[class.slot()] = count;
        pool.bytes = total;
        Some(ReceiptCharge {
            pool: Arc::downgrade(&self.0),
            class,
            bytes: AtomicUsize::new(bytes),
        })
    }

    pub(in crate::wire::product) fn capture(
        &self,
        class: ReceiptClass,
        bytes: usize,
        build: impl FnOnce(&ReceiptCharge) -> Option<Proof>,
    ) -> Option<RetainedReceipt> {
        let charge = self.reserve_locked(&mut *self.0.lock().ok()?, class, bytes)?;
        let proof = build(&charge)?;
        let mut pool = self.0.lock().ok()?;
        Some(Self::install(&mut pool, Receipt::new(proof, class), charge))
    }

    fn install(
        pool: &mut LiveReceipts,
        receipt: Arc<Receipt>,
        charge: ReceiptCharge,
    ) -> RetainedReceipt {
        let key = receipt.key();
        let live = Arc::new(LiveReceipt {
            receipt,
            charge,
            checked: Mutex::default(),
        });
        pool.entries.insert(key, Arc::downgrade(&live));
        RetainedReceipt(live)
    }

    fn enter(&self, receipt: Arc<Receipt>) -> Option<RetainedReceipt> {
        let mut sealed = receipt.sealed.lock().ok()?;
        let mut pool = self.0.lock().ok()?;
        if let Some(live) = pool.entries.get(&receipt.key()).and_then(Weak::upgrade) {
            return Some(RetainedReceipt(live));
        }
        let charge = self.reserve_locked(
            &mut pool,
            receipt.class,
            receipt.proof.checked_retained_bytes()?,
        )?;
        *sealed = true;
        drop(sealed);
        Some(Self::install(&mut pool, receipt, charge))
    }
}

#[derive(Clone, Default)]
pub(crate) struct SourceSet {
    receipts: BTreeMap<usize, Arc<LiveReceipt>>,
    invalid: bool,
}

impl SourceSet {
    pub(in crate::wire::product) fn one(live: RetainedReceipt) -> Self {
        Self {
            receipts: BTreeMap::from([(live.0.receipt.key(), live.0)]),
            invalid: false,
        }
    }

    pub(in crate::wire::product) fn extend(&mut self, other: &Self) {
        if self.invalid
            || other.invalid
            || self
                .receipts
                .values()
                .next()
                .zip(other.receipts.values().next())
                .is_some_and(|(left, right)| !left.charge.pool.ptr_eq(&right.charge.pool))
        {
            self.invalid = true;
            self.receipts.clear();
            return;
        }
        for (key, receipt) in &other.receipts {
            self.receipts.entry(*key).or_insert_with(|| receipt.clone());
        }
    }

    pub(in crate::wire::product) fn is_empty(&self) -> bool {
        !self.invalid && self.receipts.is_empty()
    }

    pub(in crate::wire::product) fn input_bytes(&self) -> Option<usize> {
        self.receipts.values().try_fold(0usize, |bytes, live| {
            bytes.checked_add(live.receipt.proof.input_bytes())
        })
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "cache migration follows docs/design/sdk-sources.md"
        )
    )]
    pub(in crate::wire::product) fn detach(&self) -> Option<Vec<CachedReceipt>> {
        if self.invalid {
            return None;
        }
        self.receipts
            .values()
            .map(|live| CachedReceipt::seal(&live.receipt))
            .collect()
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "cache migration follows docs/design/sdk-sources.md"
        )
    )]
    pub(in crate::wire::product) fn import(
        receipts: &[CachedReceipt],
        evidence: &Evidence,
    ) -> Result<Self, Box<Error>> {
        let pool = evidence.receipt_pool().ok_or_else(|| guard_refusal(""))?;
        let mut sources = Self::default();
        for cached in receipts {
            let live = cached
                .attach(&pool)
                .ok_or_else(|| cached.proof().refusal())?;
            sources.receipts.insert(live.0.receipt.key(), live.0);
        }
        Ok(sources)
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checks(&self) -> usize {
        self.receipts
            .values()
            .map(|live| live.receipt.proof.checks())
            .sum()
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checked_bytes(&self) -> usize {
        self.receipts
            .values()
            .filter_map(|live| {
                live.checked
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(CheckedMembership::len)
            })
            .sum()
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn len(&self) -> usize {
        self.receipts.len()
    }
}

pub(crate) struct SourceApproval(SharedIndex, u64);

impl SourceApproval {
    pub(in crate::wire::product) fn current(index: SharedIndex) -> Option<Self> {
        let generation = index.generation()?;
        Some(Self(index, generation))
    }

    pub(crate) fn release<T>(self, value: T) -> Option<T> {
        self.0.at_generation(self.1, || ()).map(|()| value)
    }
}

pub(crate) fn check_sources(
    sources: &SourceSet,
    credentials: &SentCredentials,
    budget: &ScanBudget,
) -> Result<SourceApproval, Box<Error>> {
    let refused = || guard_refusal("");
    if sources.invalid || !budget.charge(1) {
        return Err(refused());
    }
    let index = credentials.index_owner();
    if !sources.is_empty() && credentials.is_empty() {
        index
            .prepare_empty_for_sources(budget)
            .ok_or_else(refused)?;
    }
    let approval = SourceApproval::current(index.clone()).ok_or_else(refused)?;
    let pool = index.receipt_pool().ok_or_else(refused)?;
    if sources.receipts.is_empty() {
        return index
            .at_generation(approval.1, || approval)
            .ok_or_else(refused);
    }
    let select = credentials
        .receipt_membership(&index, budget)
        .ok_or_else(refused)?;
    let mut selections: [Option<SourceSelection>; 3] = Default::default();
    for live in sources.receipts.values() {
        let proof = &live.receipt.proof;
        if !live.charge.belongs_to(&pool) || !budget.charge(1) {
            return Err(proof.refusal());
        }
        let (slot, mask) = proof.selection_policy();
        let selection = selections.get_mut(slot).ok_or_else(|| proof.refusal())?;
        if selection.is_none() {
            *selection = Some(select(mask).ok_or_else(|| proof.refusal())?);
        }
        let selection = selection.as_ref().ok_or_else(|| proof.refusal())?;
        let matched = {
            let checked = live.checked.lock().map_err(|_| proof.refusal())?;
            selection
                .matcher(checked.as_ref(), &index, budget)
                .ok_or_else(|| proof.refusal())?
        };
        if let Some(credentials) = matched {
            if let Some(error) = proof.check(&BodyMatcher::shared(&credentials, budget)) {
                return Err(error);
            }
            index
                .at_generation(approval.1, || {
                    let mut checked = live.checked.lock().ok()?;
                    *checked = Some(selection.checked(checked.as_ref(), budget)?);
                    Some(())
                })
                .flatten()
                .ok_or_else(|| proof.refusal())?;
        }
    }
    index
        .at_generation(approval.1, || approval)
        .ok_or_else(refused)
}
