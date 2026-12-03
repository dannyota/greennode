use crate::Error;
use crate::wire::product::{
    evidence::{CheckedMembership, Evidence, SentCredentials, SharedIndex, SourceSelection},
    guard::{BoundId, DecisionPrice, Proof, ReceiptPolicy, guard_refusal},
    output::{FieldScan, Operands, PublicOutput},
    response::{BodyMatcher, ScanBudget},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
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
    entries: BTreeMap<usize, LiveEntry>,
    usage: Usage,
}

#[derive(Default)]
struct Usage {
    counts: [usize; 2],
    bytes: usize,
}

impl Usage {
    fn fits(&self, class: Option<ReceiptClass>, bytes: usize) -> bool {
        self.bytes
            .checked_add(bytes)
            .is_some_and(|total| total <= RECEIPT_BYTES)
            && class.is_none_or(|class| self.counts[class.slot()] < class.limit())
    }
}

impl LiveReceipts {
    fn reserve(&mut self, class: Option<ReceiptClass>, bytes: usize) -> Option<()> {
        if !self.usage.fits(class, bytes) {
            self.entries.retain(|_, entry| {
                if entry.live.strong_count() != 0 {
                    return true;
                }
                entry.charge.release_locked(&mut self.usage);
                false
            });
            if !self.usage.fits(class, bytes) {
                return None;
            }
        }
        if let Some(class) = class {
            self.usage.counts[class.slot()] += 1;
        }
        self.usage.bytes += bytes;
        Some(())
    }
}

struct LiveEntry {
    live: Weak<LiveReceipt>,
    charge: Arc<ReceiptCharge>,
}

struct LiveReceipt {
    receipt: Arc<Receipt>,
    charge: Arc<ReceiptCharge>,
    checked: Mutex<[Option<CheckedMembership>; 3]>,
}

#[derive(Clone)]
pub(in crate::wire::product) struct CachedReceipt(Arc<Receipt>, u8);

impl CachedReceipt {
    fn seal(receipt: &Arc<Receipt>, policies: u8) -> Option<Self> {
        *receipt.sealed.lock().ok()? = true;
        Some(Self(receipt.clone(), policies))
    }

    pub(in crate::wire::product) fn attach(&self, pool: &ReceiptPool) -> Option<RetainedReceipt> {
        pool.enter(self.0.clone(), self.1)
    }

    pub(in crate::wire::product) fn is_same(&self, receipt: &RetainedReceipt) -> bool {
        Arc::ptr_eq(&self.0, &receipt.0.receipt)
    }

    pub(in crate::wire::product) fn proof(&self) -> &Proof {
        &self.0.proof
    }
}

#[derive(Clone)]
pub(in crate::wire::product) struct RetainedReceipt(Arc<LiveReceipt>, u8);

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

    pub(in crate::wire::product) fn with_policy(mut self, policy: ReceiptPolicy) -> Self {
        self.1 = 1 << policy.selection().0;
        self
    }

    pub(in crate::wire::product) fn merge_policies(&mut self, other: &Self) {
        self.1 |= other.1;
    }

    pub(in crate::wire::product) fn policies(&self) -> impl Iterator<Item = ReceiptPolicy> + '_ {
        [
            ReceiptPolicy::All,
            ReceiptPolicy::Guard,
            ReceiptPolicy::Transport,
        ]
        .into_iter()
        .filter(|policy| self.1 & (1 << policy.selection().0) != 0)
    }

    pub(in crate::wire::product) fn detach(&self) -> Option<CachedReceipt> {
        CachedReceipt::seal(&self.0.receipt, self.1)
    }

    pub(in crate::wire::product) fn attach(&self, pool: &ReceiptPool) -> Option<Self> {
        if self.0.charge.belongs_to(pool) {
            Some(self.clone())
        } else {
            pool.enter(self.0.receipt.clone(), self.1)
        }
    }

    pub(in crate::wire::product) fn attach_price(&self, price: DecisionPrice) -> bool {
        self.0
            .receipt
            .sealed
            .lock()
            .is_ok_and(|sealed| !*sealed && self.0.receipt.proof.attach_price(price))
    }

    pub(in crate::wire::product) fn with_price(
        &self,
        pool: &ReceiptPool,
        price: DecisionPrice,
    ) -> Option<Self> {
        let sealed = self.0.receipt.sealed.lock().ok()?;
        if !*sealed {
            return None;
        }
        let bytes = self.0.receipt.proof.checked_retained_bytes()?;
        let charge =
            pool.reserve_locked(&mut *pool.0.lock().ok()?, Some(self.0.receipt.class), bytes)?;
        let proof = self.0.receipt.proof.with_price(price)?;
        drop(sealed);
        let receipt = Receipt::new(proof, self.0.receipt.class);
        *receipt.sealed.lock().ok()? = true;
        let mut live_pool = pool.0.lock().ok()?;
        Some(ReceiptPool::install(
            &mut live_pool,
            receipt,
            charge,
            self.1,
        ))
    }

    pub(in crate::wire::product) fn keep_decoded_operands(
        &self,
        id: &str,
        value: &(impl PublicOutput + ?Sized),
        budget: &ScanBudget,
    ) -> Option<()> {
        let sealed = self.0.receipt.sealed.lock().ok()?;
        if *sealed || !self.can_add_operands(id) {
            return None;
        }
        self.keep_operands(self.0.charge.capture_operands(value, budget)?)
    }

    pub(in crate::wire::product) fn keep_acknowledged_id(&self, id: &str) -> Option<Arc<BoundId>> {
        let sealed = self.0.receipt.sealed.lock().ok()?;
        let mut ids = self.acknowledged_ids()?;
        if let Some(kept) = ids.iter().find(|kept| kept.value.as_str() == id) {
            return Some(kept.clone());
        }
        if *sealed {
            return None;
        }
        let kept = self.0.charge.capture_id(id)?;
        ids.push(kept.clone());
        Some(kept)
    }
}

pub(crate) struct ReceiptCharge {
    pool: Weak<Mutex<LiveReceipts>>,
    class: Option<ReceiptClass>,
    bytes: AtomicUsize,
    active: AtomicBool,
}

impl ReceiptCharge {
    pub(in crate::wire::product) fn belongs_to(&self, pool: &ReceiptPool) -> bool {
        self.pool.as_ptr() == Arc::as_ptr(&pool.0)
    }

    fn release_locked(&self, usage: &mut Usage) {
        if self.active.swap(false, Ordering::Relaxed) {
            usage.bytes -= self.bytes.load(Ordering::Relaxed);
            if let Some(class) = self.class {
                usage.counts[class.slot()] -= 1;
            }
        }
    }

    fn capture_bytes<T>(&self, bytes: usize, copy: impl FnOnce() -> Option<T>) -> Option<T> {
        let pool = self.pool.upgrade()?;
        {
            let mut pool = pool.lock().ok()?;
            let receipt_bytes = self.bytes.load(Ordering::Relaxed).checked_add(bytes)?;
            pool.reserve(None, bytes)?;
            self.bytes.store(receipt_bytes, Ordering::Relaxed);
        }
        let copied = copy();
        if copied.is_none()
            && let Ok(mut pool) = pool.lock()
        {
            self.bytes.fetch_sub(bytes, Ordering::Relaxed);
            pool.usage.bytes -= bytes;
        }
        copied
    }

    pub(in crate::wire::product) fn capture_id(&self, id: &str) -> Option<Arc<BoundId>> {
        self.capture_bytes(BoundId::bytes(id)?, || {
            Some(Arc::new(BoundId {
                value: zeroize::Zeroizing::new(id.to_owned()),
                revoked: AtomicBool::default(),
            }))
        })
    }

    pub(in crate::wire::product) fn capture_operands(
        &self,
        value: &(impl PublicOutput + ?Sized),
        budget: &ScanBudget,
    ) -> Option<Operands> {
        let bytes = FieldScan::measure(value, budget)?;
        self.capture_bytes(bytes, || {
            FieldScan::record(value, bytes, budget).filter(|fields| fields.bytes() == bytes)
        })
    }
}

impl Drop for ReceiptCharge {
    fn drop(&mut self) {
        if *self.active.get_mut()
            && let Some(pool) = self.pool.upgrade()
            && let Ok(mut pool) = pool.lock()
        {
            self.release_locked(&mut pool.usage);
        }
    }
}

impl Drop for LiveReceipt {
    fn drop(&mut self) {
        #[cfg(test)]
        tests::BEFORE_RELEASE.with(|hook| {
            if let Some(hook) = hook.take() {
                hook();
            }
        });
        if let Some(pool) = self.charge.pool.upgrade()
            && let Ok(mut pool) = pool.lock()
        {
            if pool
                .entries
                .get(&self.receipt.key())
                .is_some_and(|entry| std::ptr::eq(entry.live.as_ptr(), self))
            {
                pool.entries.remove(&self.receipt.key());
            }
            self.charge.release_locked(&mut pool.usage);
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
        class: Option<ReceiptClass>,
        bytes: usize,
    ) -> Option<Arc<ReceiptCharge>> {
        pool.reserve(class, bytes)?;
        Some(Arc::new(ReceiptCharge {
            pool: Arc::downgrade(&self.0),
            class,
            bytes: AtomicUsize::new(bytes),
            active: AtomicBool::new(true),
        }))
    }

    pub(in crate::wire::product) fn capture_bytes<T>(
        &self,
        bytes: usize,
        copy: impl FnOnce() -> T,
    ) -> Option<(Arc<ReceiptCharge>, T)> {
        let charge = self.reserve_locked(&mut *self.0.lock().ok()?, None, bytes)?;
        Some((charge, copy()))
    }

    pub(in crate::wire::product) fn capture(
        &self,
        class: ReceiptClass,
        policy: ReceiptPolicy,
        bytes: usize,
        build: impl FnOnce(&ReceiptCharge) -> Option<Proof>,
    ) -> Option<RetainedReceipt> {
        let charge = self.reserve_locked(&mut *self.0.lock().ok()?, Some(class), bytes)?;
        let proof = build(&charge)?;
        let mut pool = self.0.lock().ok()?;
        Some(Self::install(
            &mut pool,
            Receipt::new(proof, class),
            charge,
            1 << policy.selection().0,
        ))
    }

    fn install(
        pool: &mut LiveReceipts,
        receipt: Arc<Receipt>,
        charge: Arc<ReceiptCharge>,
        policies: u8,
    ) -> RetainedReceipt {
        let key = receipt.key();
        let live = Arc::new(LiveReceipt {
            receipt,
            charge: charge.clone(),
            checked: Mutex::default(),
        });
        pool.entries.insert(
            key,
            LiveEntry {
                live: Arc::downgrade(&live),
                charge,
            },
        );
        RetainedReceipt(live, policies)
    }

    fn enter(&self, receipt: Arc<Receipt>, policies: u8) -> Option<RetainedReceipt> {
        let mut sealed = receipt.sealed.lock().ok()?;
        let mut pool = self.0.lock().ok()?;
        if let Some(entry) = pool.entries.get(&receipt.key()) {
            if let Some(live) = entry.live.upgrade() {
                return Some(RetainedReceipt(live, policies));
            }
            let entry = pool.entries.remove(&receipt.key())?;
            entry.charge.release_locked(&mut pool.usage);
        }
        let charge = self.reserve_locked(
            &mut pool,
            Some(receipt.class),
            receipt.proof.checked_retained_bytes()?,
        )?;
        *sealed = true;
        drop(sealed);
        Some(Self::install(&mut pool, receipt, charge, policies))
    }
}

#[derive(Clone, Default)]
pub(crate) struct SourceSet {
    receipts: BTreeMap<usize, RetainedReceipt>,
    invalid: bool,
}

impl SourceSet {
    pub(in crate::wire::product) fn one(live: RetainedReceipt) -> Self {
        Self {
            receipts: BTreeMap::from([(live.0.receipt.key(), live)]),
            invalid: false,
        }
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        if self.invalid
            || other.invalid
            || self
                .receipts
                .values()
                .next()
                .zip(other.receipts.values().next())
                .is_some_and(|(left, right)| !left.0.charge.pool.ptr_eq(&right.0.charge.pool))
        {
            self.invalid = true;
            self.receipts.clear();
            return;
        }
        for (key, receipt) in &other.receipts {
            self.receipts
                .entry(*key)
                .and_modify(|kept| kept.merge_policies(receipt))
                .or_insert_with(|| receipt.clone());
        }
    }

    pub(in crate::wire::product) fn is_empty(&self) -> bool {
        !self.invalid && self.receipts.is_empty()
    }

    pub(crate) fn acknowledgements_current(&self) -> bool {
        self.receipts()
            .all(|proof| !proof.acknowledgement_revoked())
    }

    pub(in crate::wire::product) fn receipts(&self) -> impl Iterator<Item = &RetainedReceipt> {
        self.receipts.values()
    }

    pub(in crate::wire::product) fn contains(&self, proof: &RetainedReceipt) -> bool {
        self.receipts.contains_key(&proof.0.receipt.key())
    }

    pub(in crate::wire::product) fn input_bytes(&self) -> Option<usize> {
        self.receipts
            .values()
            .try_fold(0usize, |bytes, live| bytes.checked_add(live.input_bytes()))
    }

    pub(in crate::wire::product) fn detach(&self) -> Option<Vec<CachedReceipt>> {
        if self.invalid || self.receipts.is_empty() {
            return None;
        }
        self.receipts
            .values()
            .map(RetainedReceipt::detach)
            .collect()
    }

    pub(in crate::wire::product) fn import(
        receipts: &[CachedReceipt],
        evidence: &Evidence,
    ) -> Result<Self, Box<Error>> {
        if receipts.is_empty() {
            return Err(guard_refusal(""));
        }
        let pool = evidence.receipt_pool().ok_or_else(|| guard_refusal(""))?;
        let mut sources = Self::default();
        for cached in receipts {
            let live = cached
                .attach(&pool)
                .ok_or_else(|| cached.proof().refusal())?;
            sources
                .receipts
                .entry(live.0.receipt.key())
                .and_modify(|kept| kept.merge_policies(&live))
                .or_insert(live);
        }
        Ok(sources)
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checks(&self) -> usize {
        self.receipts.values().map(|live| live.checks()).sum()
    }

    #[cfg(test)]
    pub(in crate::wire::product) fn checked_bytes(&self) -> usize {
        self.receipts
            .values()
            .map(|live| {
                live.0
                    .checked
                    .lock()
                    .unwrap()
                    .iter()
                    .flatten()
                    .map(CheckedMembership::len)
                    .sum::<usize>()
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
    if sources.invalid || credentials.has_incomplete_signin() || !budget.charge(1) {
        return Err(refused());
    }
    let index = credentials.index_owner();
    if !sources.is_empty() {
        credentials
            .prepare_matcher_with(Some(budget))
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
    for proof in sources.receipts.values() {
        let live = &proof.0;
        if !live.charge.belongs_to(&pool) || !budget.charge(1) || proof.acknowledgement_revoked() {
            return Err(proof.refusal());
        }
        *live.receipt.sealed.lock().map_err(|_| proof.refusal())? = true;
        for policy in proof.policies() {
            let (slot, mask) = policy.selection();
            let selection = selections.get_mut(slot).ok_or_else(|| proof.refusal())?;
            if selection.is_none() {
                *selection = Some(select(mask).ok_or_else(|| proof.refusal())?);
            }
            let selection = selection.as_ref().ok_or_else(|| proof.refusal())?;
            let matched = {
                let checked = live.checked.lock().map_err(|_| proof.refusal())?;
                selection
                    .matcher(checked[slot].as_ref(), &index, budget)
                    .ok_or_else(|| proof.refusal())?
            };
            if let Some(credentials) = matched {
                if let Some(error) = proof.check(&BodyMatcher::for_receipt(&credentials, budget)) {
                    return Err(error);
                }
                index
                    .at_generation(approval.1, || {
                        let mut checked = live.checked.lock().ok()?;
                        checked[slot] = Some(selection.checked(checked[slot].as_ref(), budget)?);
                        Some(())
                    })
                    .flatten()
                    .ok_or_else(|| proof.refusal())?;
            }
        }
    }
    index
        .at_generation(approval.1, || approval)
        .ok_or_else(refused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::product::response::Screen;
    use std::{cell::Cell, sync::Barrier};

    thread_local! {
        pub(super) static BEFORE_RELEASE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    }

    #[test]
    fn receipt_regression_cache_import_reclaims_a_dropping_receipt_at_the_cap() {
        let pool = ReceiptPool::default();
        let capture = || {
            pool.capture(ReceiptClass::Ordinary, ReceiptPolicy::Guard, 0, |_| {
                Some(Proof::new(
                    "test.guard",
                    b"",
                    Screen::Clean.clean().unwrap(),
                ))
            })
            .unwrap()
        };
        let _others: Vec<_> = (1..ORDINARY_RECEIPTS).map(|_| capture()).collect();
        let last = capture();
        let cached = last.detach().unwrap();
        let started = Arc::new(Barrier::new(2));
        let finished = Arc::new(Barrier::new(2));
        std::thread::scope(|scope| {
            let on_drop = (started.clone(), finished.clone());
            scope.spawn(move || {
                BEFORE_RELEASE.set(Some(Box::new(move || {
                    on_drop.0.wait();
                    on_drop.1.wait();
                })));
                drop(last);
            });
            started.wait();
            let imported = cached.attach(&pool);
            finished.wait();
            assert!(imported.is_some());
        });
        assert!(cached.attach(&pool).is_some());
    }
}
