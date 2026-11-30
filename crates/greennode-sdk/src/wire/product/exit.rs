use super::{
    evidence::{CheckedMembership, Evidence, SentCredentials, SharedIndex, SourceSelection},
    guard::Proof,
    response::{BodyMatcher, ScanBudget, ScanWriter},
};
use crate::{Error, ErrorClass, Failure, WriteDispatch};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    future::Future,
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone, Default)]
struct Observed {
    public: SentCredentials,
    transport: SentCredentials,
    write: Option<WriteDispatch>,
}

const ORDINARY_RECEIPTS: usize = 512;
const PAGE_RECEIPTS: usize = 1000;
pub(super) const RECEIPT_BYTES: usize = 64 << 20;

#[derive(Clone, Copy)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "page producers migrate under docs/design/sdk-sources.md"
    )
)]
pub(crate) enum ReceiptClass {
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

pub(crate) struct Receipt {
    proof: Proof,
    class: ReceiptClass,
}

impl Receipt {
    pub(super) fn new(proof: Proof, class: ReceiptClass) -> Arc<Self> {
        Arc::new(Self { proof, class })
    }

    fn key(self: &Arc<Self>) -> usize {
        Arc::as_ptr(self) as usize
    }
}

#[derive(Clone, Default)]
pub(in crate::wire::product) struct ReceiptPool(Arc<Mutex<LiveReceipts>>);

#[derive(Default)]
struct LiveReceipts {
    entries: BTreeMap<usize, Allocation>,
    counts: [usize; 2],
    bytes: usize,
}

struct Allocation {
    live: Weak<LiveReceipt>,
    class: ReceiptClass,
    bytes: usize,
}

struct LiveReceipt {
    receipt: Arc<Receipt>,
    pool: Weak<Mutex<LiveReceipts>>,
    checked: Mutex<Option<CheckedMembership>>,
}

impl LiveReceipts {
    fn retire(&mut self, key: usize) {
        if let Some(entry) = self.entries.remove(&key) {
            self.counts[entry.class.slot()] -= 1;
            self.bytes -= entry.bytes;
        }
    }
}

impl Drop for LiveReceipt {
    fn drop(&mut self) {
        let Some(pool) = self.pool.upgrade() else {
            return;
        };
        if let Ok(mut pool) = pool.lock()
            && pool
                .entries
                .get(&self.receipt.key())
                .is_some_and(|entry| std::ptr::eq(entry.live.as_ptr(), self))
        {
            pool.retire(self.receipt.key());
        }
    }
}

impl ReceiptPool {
    fn enter(&self, receipt: Arc<Receipt>) -> Option<Arc<LiveReceipt>> {
        let key = receipt.key();
        let mut pool = self.0.lock().ok()?;
        if let Some(live) = pool
            .entries
            .get(&key)
            .and_then(|entry| entry.live.upgrade())
        {
            return Some(live);
        }
        pool.retire(key);
        let class = receipt.class;
        let bytes = receipt.proof.checked_retained_bytes()?;
        let count = pool.counts[class.slot()].checked_add(1)?;
        let total = pool.bytes.checked_add(bytes)?;
        if count > class.limit() || total > RECEIPT_BYTES {
            return None;
        }
        let live = Arc::new(LiveReceipt {
            receipt,
            pool: Arc::downgrade(&self.0),
            checked: Mutex::default(),
        });
        pool.entries.insert(
            key,
            Allocation {
                live: Arc::downgrade(&live),
                class,
                bytes,
            },
        );
        pool.counts[class.slot()] = count;
        pool.bytes = total;
        Some(live)
    }
}

#[derive(Clone, Default)]
pub(crate) struct SourceSet {
    receipts: BTreeMap<usize, Arc<LiveReceipt>>,
    invalid: bool,
}

impl SourceSet {
    pub(super) fn from_receipt(
        receipt: Arc<Receipt>,
        credentials: &SentCredentials,
    ) -> Result<Self, Box<Error>> {
        let pool = credentials
            .index_owner()
            .receipt_pool()
            .ok_or_else(|| receipt.proof.refusal())?;
        let key = receipt.key();
        let live = pool
            .enter(receipt.clone())
            .ok_or_else(|| receipt.proof.refusal())?;
        Ok(Self {
            receipts: BTreeMap::from([(key, live)]),
            invalid: false,
        })
    }

    pub(super) fn extend(&mut self, other: &Self) {
        if self.invalid
            || other.invalid
            || self
                .receipts
                .values()
                .next()
                .zip(other.receipts.values().next())
                .is_some_and(|(left, right)| !left.pool.ptr_eq(&right.pool))
        {
            self.invalid = true;
            self.receipts.clear();
            return;
        }
        for (key, receipt) in &other.receipts {
            self.receipts.entry(*key).or_insert_with(|| receipt.clone());
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.invalid && self.receipts.is_empty()
    }

    pub(super) fn input_bytes(&self) -> Option<usize> {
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
    pub(crate) fn detach(&self) -> Option<Vec<Arc<Receipt>>> {
        (!self.invalid).then(|| {
            self.receipts
                .values()
                .map(|live| live.receipt.clone())
                .collect()
        })
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "cache migration follows docs/design/sdk-sources.md"
        )
    )]
    pub(crate) fn import(
        receipts: &[Arc<Receipt>],
        evidence: &Evidence,
    ) -> Result<Self, Box<Error>> {
        let mut sources = Self::default();
        for receipt in receipts {
            sources.extend(&Self::from_receipt(
                receipt.clone(),
                evidence.credentials(),
            )?);
        }
        Ok(sources)
    }

    #[cfg(test)]
    pub(super) fn checks(&self) -> usize {
        self.receipts
            .values()
            .map(|live| live.receipt.proof.checks())
            .sum()
    }

    #[cfg(test)]
    pub(super) fn checked_bytes(&self) -> usize {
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
    pub(super) fn len(&self) -> usize {
        self.receipts.len()
    }
}

pub(crate) struct SourceApproval(SharedIndex, u64);

impl SourceApproval {
    pub(super) fn current(index: SharedIndex) -> Option<Self> {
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
    let refused = || super::guard::guard_refusal("");
    let index = credentials.index_owner();
    if !sources.is_empty() && credentials.is_empty() {
        credentials.prepare_matcher().ok_or_else(refused)?;
    }
    let approval = SourceApproval::current(index.clone()).ok_or_else(refused)?;
    let pool = index.receipt_pool().ok_or_else(refused)?;
    if sources.invalid || !budget.charge(1) {
        return Err(refused());
    }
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
        if live.pool.as_ptr() != Arc::as_ptr(&pool.0) || !budget.charge(1) {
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

tokio::task_local! {
    static OBSERVED: RefCell<Observed>;
    static INDEX: super::evidence::SharedIndex;
}

pub(crate) fn current_index() -> Option<super::evidence::SharedIndex> {
    INDEX.try_with(Clone::clone).ok()
}

pub(crate) async fn scope<T>(future: impl Future<Output = T>) -> T {
    scope_with(super::evidence::SharedIndex::default(), future).await
}

pub(super) async fn scope_with<T>(
    index: super::evidence::SharedIndex,
    future: impl Future<Output = T>,
) -> T {
    if OBSERVED.try_with(|_| ()).is_ok() {
        future.await
    } else {
        INDEX
            .scope(index, OBSERVED.scope(RefCell::default(), future))
            .await
    }
}

#[cfg(test)]
pub(crate) async fn admission_attempt_failure_scope<T>(
    attempt: u64,
    future: impl Future<Output = T>,
) -> T {
    scope_with(
        super::evidence::SharedIndex::attempt_failure(attempt),
        future,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn admission_seed_failure_scope<T>(future: impl Future<Output = T>) -> T {
    INDEX
        .scope(
            super::evidence::SharedIndex::seed_failure(),
            OBSERVED.scope(RefCell::default(), future),
        )
        .await
}

#[cfg(any(test, feature = "test-support"))]
#[allow(missing_docs)]
pub async fn matcher_fixture_scope<T>(future: impl Future<Output = T>) -> T {
    let credentials = SentCredentials::matcher_limit_fixture();
    INDEX
        .scope(
            super::evidence::SharedIndex::seeded(),
            OBSERVED.scope(
                RefCell::new(Observed {
                    public: credentials.clone(),
                    transport: credentials.transport_only(),
                    write: None,
                }),
                async move {
                    assert!(credentials.prepare_matcher().is_some());
                    future.await
                },
            ),
        )
        .await
}

#[cfg(feature = "test-support")]
#[allow(missing_docs)]
pub async fn received_refusal_fixture<T>(future: impl Future<Output = T>) -> T {
    scope(async move {
        let mut evidence = Evidence::new();
        evidence.add_issued_secret(&crate::Secret::new("!".repeat(131_073)));
        assert!(incomplete_evidence());
        future.await
    })
    .await
}

pub(super) fn record(public: &SentCredentials, transport: &SentCredentials, write: WriteDispatch) {
    let _ = OBSERVED.try_with(|state| {
        let mut state = state.borrow_mut();
        state.public.extend(public);
        state.transport.extend(transport);
        match (state.write, write) {
            (Some(WriteDispatch::MayHaveBeenSent), _) | (_, WriteDispatch::NotAWrite) => {}
            (_, observed) => state.write = Some(observed),
        }
    });
}

pub(crate) fn observe_sent(credentials: &SentCredentials) {
    record(credentials, credentials, WriteDispatch::NotAWrite);
}

#[cfg(test)]
pub(crate) fn recorded_exactly(value: &str) -> bool {
    OBSERVED.with(|state| state.borrow().public.contains_exact(value, false))
}

pub(crate) fn admission_exhausted() -> bool {
    current_index().is_some_and(|index| index.exhausted())
}

pub(crate) fn incomplete_evidence() -> bool {
    current_index().is_some_and(|index| index.incomplete())
}

pub(crate) fn invalidate_received() {
    if let Some(index) = current_index() {
        index.invalidate_received();
    }
}

pub(crate) fn close_admission() -> bool {
    current_index().is_none_or(|index| index.close())
}

pub(super) fn admit_local(value: &crate::Secret, source: super::evidence::Source, received: bool) {
    let mut batch = SentCredentials::default();
    batch.record_from(value, source);
    let _ = admit_registered(&batch, received);
}

pub(super) fn admit_registered(batch: &SentCredentials, received: bool) -> bool {
    let shared = current_index().unwrap_or_else(|| batch.shared_index());
    shared.admit(batch, received).is_some()
}

pub(crate) fn admit_received_bearer(
    credentials: &mut SentCredentials,
    bearer: &crate::Secret,
) -> bool {
    let mut batch = SentCredentials::default();
    batch.record_bearer(bearer);
    if !admit_registered(&batch, true) {
        return false;
    }
    credentials.record_bearer(bearer);
    record(&batch, &batch, WriteDispatch::NotAWrite);
    true
}

pub(crate) fn observe_authenticated(
    mut bearer: super::sender::BearerToken,
) -> Result<(), Box<Error>> {
    let mut credentials = SentCredentials::default();
    if let Some(manifest) = bearer.signin_credentials.take() {
        credentials.import_manifest(&manifest)?;
    }
    credentials.record_bearer(&bearer.token.access_token);
    if !admit_registered(&credentials, false) {
        return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
    }
    observe_sent(&credentials);
    Ok(())
}

pub(crate) fn authenticate_error(error: Error, configured: &SentCredentials) -> Error {
    if admission_exhausted() {
        return Error::new(ErrorClass::InvalidInput);
    }
    let mut evidence = Evidence::from_credentials(configured);
    let _ = OBSERVED.try_with(|state| evidence.absorb(&state.borrow().public));
    evidence.screen_public_error(error)
}

pub(super) fn observe_operation_password(slot: super::options::PasswordSlot<'_>) {
    let (super::options::PasswordSlot::DatabaseUser(password)
    | super::options::PasswordSlot::IamUser(password)) = slot;
    record_secret(password);
}

pub(super) fn record_secret(secret: &crate::Secret) {
    let _ = OBSERVED.try_with(|state| state.borrow_mut().public.record(secret));
}

pub(super) fn record_redaction(value: &crate::Secret, derived: bool) {
    let _ = OBSERVED.try_with(|state| state.borrow_mut().public.record_redaction(value, derived));
}

pub(crate) fn bytes_reflect(bytes: &[u8]) -> bool {
    let budget = ScanBudget::new(bytes.len());
    streams_reflect(&[bytes], &budget)
}

pub(crate) fn streams_reflect(streams: &[&[u8]], budget: &ScanBudget) -> bool {
    if incomplete_evidence() {
        return true;
    }
    OBSERVED
        .try_with(|state| {
            let state = state.borrow();
            if state.public.is_empty() {
                return !budget.charge(0);
            }
            let matcher = BodyMatcher::shared(&state.public, budget);
            streams.iter().any(|bytes| matcher.reflects(bytes, false))
        })
        .unwrap_or_else(|_| !budget.charge(0))
}

pub(crate) fn screen_text(text: &str) -> &str {
    if OBSERVED
        .try_with(|state| state.borrow().public.text_reflects(text))
        .unwrap_or(false)
    {
        ""
    } else {
        text
    }
}

pub(crate) fn private_safe(secret: &crate::Secret) -> bool {
    OBSERVED
        .try_with(|state| {
            !state
                .borrow()
                .transport
                .text_reflects(secret.expose_secret())
        })
        .unwrap_or(true)
}

macro_rules! finish {
    ($future:expr; monitor) => {
        $crate::wire::product::exit::finish!($crate::wire::product::response::monitor_projection(
            $future
        ))
    };
    ($future:expr) => {
        $crate::wire::product::exit::verify($future)
            .await
            .map_err(|failure| *failure)
    };
}

pub(crate) use finish;

pub(crate) fn verify<T: Serialize + super::output::PublicOutput>(
    future: impl Future<Output = Result<T, Failure<T>>>,
) -> impl Future<Output = Result<T, Box<Failure<T>>>> {
    let future = Box::pin(future);
    async move {
        let outer = current_index().is_none();
        scope(async move {
            let result = future.await;
            let state = OBSERVED.with(|state| state.borrow().clone());
            let dispatch = match &result {
                Err(failure) if failure.write_dispatch() == WriteDispatch::MayHaveBeenSent => {
                    WriteDispatch::MayHaveBeenSent
                }
                Err(failure) if state.write.is_none() => failure.write_dispatch(),
                _ => state.write.unwrap_or(WriteDispatch::NotAWrite),
            };
            let refused = || {
                Err(Box::new(Failure::new(
                    Error::new(ErrorClass::InvalidInput),
                    None,
                    dispatch,
                )))
            };
            let index = current_index();
            if admission_exhausted() {
                if outer {
                    close_admission();
                }
                return refused();
            }
            if !state.public.is_empty() && state.public.prepare_matcher().is_none() {
                if outer {
                    close_admission();
                }
                return refused();
            }
            let generation = index
                .as_ref()
                .and_then(super::evidence::SharedIndex::generation);
            let finish = |result| {
                let approved = index.as_ref().is_some_and(|index| {
                    if outer {
                        index.close_at(generation)
                    } else {
                        generation.is_some_and(|generation| index.released(generation))
                    }
                });
                if approved { result } else { refused() }
            };
            if state.public.is_empty() {
                return finish(result.map_err(|failure| {
                    Box::new(failure.screen_exit(
                        Error::without_response_sources,
                        |_| false,
                        |_| false,
                        |_| false,
                    ))
                }));
            }
            let evidence = Evidence::from_credentials(&state.public);
            let budget = ScanBudget::new(0);
            let matched = BodyMatcher::shared(&state.public, &budget);
            let transport = BodyMatcher::shared(&state.transport, &budget);
            let reflected = |output: &T| {
                output.public_reflects(&super::output::FieldScan::shared(&evidence, &budget), false)
                    || evidence.serialized_with_budget(output, &budget)
                    || [false, true].into_iter().any(|alternate| {
                        use std::fmt::Write;
                        let mut writer = ScanWriter::new(&budget);
                        let formatted = budget.with_debug(|| {
                            if alternate {
                                write!(writer, "{output:#?}")
                            } else {
                                write!(writer, "{output:?}")
                            }
                        });
                        formatted.is_err() || matched.reflects(writer.bytes(), false)
                    })
            };
            let diagnostic =
                |text: &str| !budget.credit(text.len()) || matched.reflects(text.as_bytes(), false);
            let result = match result {
                Ok(output) if !reflected(&output) => return finish(Ok(output)),
                Ok(_) => Failure::new(
                    Error::new(ErrorClass::Api),
                    None,
                    state.write.unwrap_or(WriteDispatch::NotAWrite),
                ),
                Err(failure) => failure,
            };
            let failure = budget.with_debug(|| {
                result.screen_exit(
                    |error| error.without_response_sources().screen_public(&diagnostic),
                    reflected,
                    |secret| {
                        let value = secret.expose_secret();
                        !budget.credit(value.len()) || transport.reflects(value.as_bytes(), false)
                    },
                    |text| matched.reflects(text.as_bytes(), false),
                )
            });
            finish(Err(Box::new(failure)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn final_failure_debug_uses_the_decisions_render_meter() {
        use std::{
            future::Future,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            task::Poll,
        };
        let outer = Arc::new(AtomicUsize::new(0));
        let observed = outer.clone();
        let mut result = std::pin::pin!(verify(async {
            let credentials =
                SentCredentials::for_test(vec![crate::Secret::new("synthetic-secret")]);
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::Api),
                None,
                WriteDispatch::NotAWrite,
            ))
        }));
        std::future::poll_fn(|cx| {
            let count = observed.clone();
            let finished = Error::with_render_meter(
                move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                    true
                },
                || result.as_mut().poll(cx),
            );
            assert!(matches!(finished, Poll::Ready(Err(_))));
            Poll::Ready(())
        })
        .await;
        assert_eq!(outer.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn public_product_methods_have_a_screened_exit() {
        fn check(path: &std::path::Path) {
            for entry in std::fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                let file = entry.path();
                if file.is_dir() {
                    if !matches!(
                        file.file_name().and_then(std::ffi::OsStr::to_str),
                        Some("config" | "wire")
                    ) {
                        check(&file);
                    }
                    continue;
                }
                if file.extension().and_then(std::ffi::OsStr::to_str) != Some("rs")
                    || matches!(
                        file.file_name().and_then(std::ffi::OsStr::to_str),
                        Some("context.rs" | "testing.rs")
                    )
                {
                    continue;
                }
                let source = std::fs::read_to_string(&file).unwrap();
                for (offset, _) in source.match_indices("pub async fn ") {
                    let rest = &source[offset + "pub async fn ".len()..];
                    let (signature, body) = rest.split_once('{').unwrap();
                    if signature.starts_with("discard_after_delivery_failure(") {
                        continue;
                    }
                    assert!(
                        body.trim_start()
                            .starts_with("crate::wire::product::exit::finish!(async {"),
                        "{}: {signature}",
                        file.display()
                    );
                }
            }
        }
        check(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    }

    #[tokio::test]
    async fn output_screening_refuses_when_its_work_budget_is_exhausted() {
        let credentials = super::super::response::budget_test_credentials();
        let field = "a".repeat(80);
        let clean = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(vec![field.clone()])
        });
        assert!(clean.is_ok());
        let exhausted = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(vec![field; 1024])
        });
        assert!(exhausted.is_err());
    }

    #[tokio::test]
    async fn error_exit_checks_display_and_final_diagnostic_values() {
        use crate::error::SafeText;
        let credentials = SentCredentials::for_test(
            [
                "greennode: Cancelled",
                "403)",
                "billing.CreateBudget",
                "context canceled",
            ]
            .into_iter()
            .map(crate::Secret::new)
            .collect(),
        );
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotSent);
            let cause = Error::from_api(crate::ApiError::new(
                "billing.CreateBudget",
                Some(403),
                SafeText::new("Forbidden", &[]),
                SafeText::new("permission denied (403)", &[]),
                false,
            ));
            let error = Error::from(crate::ContextEnd::Cancelled)
                .with_detail(crate::RecoveryAdvice::new(
                    "lookup failed: context canceled",
                ))
                .with_cause(cause);
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotSent))
        })
        .unwrap_err();
        let error = failure.error();
        assert!(error.to_string() == "request failed");
        assert!(error.has_identity(ErrorClass::Cancelled));
        assert!(error.has_class(ErrorClass::PermissionDenied));
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        let api = error.api_error().unwrap();
        assert!(api.operation().is_empty());
        assert!(api.message().is_empty());
        assert_eq!(api.status(), Some(403));
        assert!(
            error
                .detail::<crate::RecoveryAdvice>()
                .unwrap()
                .message()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn error_exit_withholds_a_reflecting_display_fallback() {
        let credentials = SentCredentials::for_test(
            ["greennode: Api", "request failed"]
                .into_iter()
                .map(crate::Secret::new)
                .collect(),
        );
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::Api),
                None,
                WriteDispatch::NotAWrite,
            ))
        })
        .unwrap_err();
        assert!(failure.error().to_string().is_empty());
    }

    #[tokio::test]
    async fn failure_debug_and_typed_arithmetic_detail_do_not_reflect() {
        let credentials = SentCredentials::for_test(
            [
                "class: EstimateOverflow",
                "write_dispatch: NotSent",
                "multiplication",
                "toy-item",
            ]
            .into_iter()
            .map(crate::Secret::new)
            .collect(),
        );
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotSent);
            Err::<(), _>(Failure::new(
                Error::new(ErrorClass::EstimateOverflow).with_detail(
                    crate::pricing::EstimateArithmeticError {
                        stage: "multiplication",
                        item_key: "toy-item".into(),
                    },
                ),
                None,
                WriteDispatch::NotSent,
            ))
        })
        .unwrap_err();
        let error = failure.error();
        assert!(error.has_identity(ErrorClass::EstimateOverflow));
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        for rendered in [
            format!("{error:?}"),
            format!("{error:#?}"),
            format!("{failure:?}"),
            format!("{failure:#?}"),
        ] {
            assert!(!credentials.text_reflects(&rendered));
        }
        if let Some(detail) = error.detail::<crate::pricing::EstimateArithmeticError>() {
            assert!(!credentials.text_reflects(detail.stage));
            assert!(!credentials.text_reflects(&detail.item_key));
        }
    }

    #[tokio::test]
    async fn exit_verifies_debug_of_both_success_and_partial() {
        use crate::portal::UserInfo;
        let credentials =
            SentCredentials::for_test(vec![crate::Secret::new("UserInfo([REDACTED])")]);
        let success = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(UserInfo::default())
        });
        assert!(success.is_err());
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Err::<UserInfo, _>(Failure::new(
                Error::new(ErrorClass::Api),
                Some(UserInfo::default()),
                WriteDispatch::NotAWrite,
            ))
        })
        .unwrap_err();
        assert!(failure.partial().is_none());
    }

    #[tokio::test]
    async fn macro_models_and_generic_outputs_keep_the_screened_debug_spelling() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("193")]);
        let result = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::PagedList {
                items: vec![crate::globalloadbalancer::RegionalPackage {
                    id: 403,
                    ..Default::default()
                }],
                page: 403,
                page_size: 1,
                total_page: 1,
                total_item: 1,
            })
        })
        .unwrap();
        assert!(format!("{result:?}").contains("id: 403"));
        assert!(format!("{result:?}").contains("page: 403"));
        assert!(format!("{result:x?}") == format!("{result:?}"));
        assert!(format!("{result:+16x?}") == format!("{result:?}"));
        assert!(format!("{result:#X?}") == format!("{result:#?}"));
        assert!(format!("{:x?}", result.items[0]) == format!("{:?}", result.items[0]));
    }

    #[tokio::test]
    async fn integer_id_allows_a_bearer_matching_only_the_float_spelling() {
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("403.0")]);
        let integer = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::globalloadbalancer::RegionalPackage {
                id: 403,
                ..Default::default()
            })
        });
        assert!(integer.is_ok());
        let float = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            Ok(crate::billing::Resource {
                cost: Some(403.0),
                ..Default::default()
            })
        });
        assert!(float.is_err());
    }

    #[test]
    fn public_form_fields_do_not_use_caller_debug_flags() {
        fn check(value: impl std::fmt::Debug) {
            assert!(format!("{value:x?}") == format!("{value:?}"));
            assert!(format!("{value:06x?}") == format!("{value:?}"));
        }
        let zone = crate::dns::HostedZone {
            count_records: crate::dns::Field::Value(403_i64),
            ..Default::default()
        };
        check(zone.count_records);
        check(zone);
        check(crate::cdn::Field::Value(403_i64));
        check(crate::monitor::ResponseField::Value(403_i64));
    }

    #[tokio::test]
    async fn foreign_http_status_is_not_a_public_detail() {
        for (marker, exposed) in [("000193", true), ("403", false)] {
            let credentials = SentCredentials::for_test(vec![crate::Secret::new(marker)]);
            let failure = finish!(async {
                record(&credentials, &credentials, WriteDispatch::NotAWrite);
                Err::<(), _>(Failure::new(
                    Error::new(ErrorClass::PermissionDenied)
                        .with_http_status(http::StatusCode::FORBIDDEN),
                    None,
                    WriteDispatch::NotAWrite,
                ))
            })
            .unwrap_err();
            assert!(failure.error().has_class(ErrorClass::PermissionDenied));
            assert!(failure.error().detail::<http::StatusCode>().is_none());
            let status = failure.error().detail::<crate::HttpStatus>();
            assert_eq!(status.is_some(), exposed);
            if let Some(status) = status {
                assert_eq!(status.as_u16(), 403);
                assert_eq!(format!("{status:06x?}"), "403");
                assert_eq!(format!("{status:Z>6?}"), "403");
            }
        }
    }

    #[tokio::test]
    async fn debug_caller_flags_cannot_reformat_a_screened_status() {
        use crate::error::SafeText;
        let credentials = SentCredentials::for_test(vec![crate::Secret::new("193")]);
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            let error = Error::from_api(crate::ApiError::new(
                "test",
                Some(403),
                SafeText::new("", &[]),
                SafeText::new("", &[]),
                false,
            ));
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotAWrite))
        })
        .unwrap_err();
        let api = failure.error().api_error().unwrap();
        assert_eq!(api.status(), Some(403));
        let neutral = format!("{api:?}");
        assert!(neutral.contains("403"));
        assert_eq!(format!("{api:x?}"), neutral);
        assert_eq!(format!("{api:+16X?}"), neutral);
    }

    #[tokio::test]
    async fn nested_public_error_formatters_are_screened() {
        let credentials = SentCredentials::for_test(
            ["ApiError {", "LoginError {", "ServiceAccountLoginError {"]
                .into_iter()
                .map(crate::Secret::new)
                .collect(),
        );
        let failure = finish!(async {
            record(&credentials, &credentials, WriteDispatch::NotAWrite);
            use crate::error::SafeText;
            let error = Error::from_api(crate::ApiError::new(
                "test",
                Some(503),
                SafeText::new("", &[]),
                SafeText::new("", &[]),
                false,
            ))
            .with_login(crate::LoginError::new("signin page", Some(401), false))
            .with_service_login(crate::ServiceAccountLoginError::new(
                "token exchange",
                Some(403),
            ));
            Err::<(), _>(Failure::new(error, None, WriteDispatch::NotAWrite))
        })
        .unwrap_err();
        let error = failure.error();
        let api = error.api_error().unwrap();
        let login = error.login_error().unwrap();
        let service = error.service_account_login_error().unwrap();
        for formatted in [
            format!("{api:?}"),
            format!("{login:?}"),
            format!("{service:?}"),
            format!("{api:#?}"),
            format!("{login:#?}"),
            format!("{service:#?}"),
        ] {
            assert!(!credentials.text_reflects(&formatted));
        }
        assert_eq!(api.status(), Some(503));
    }

    #[tokio::test]
    async fn joined_futures_contribute_evidence_before_finishing() {
        let result = finish!(async {
            let (value, ()) = tokio::join!(async { "toy-final" }, async {
                let mut credentials = SentCredentials::default();
                credentials.record(&crate::Secret::new("toy-final"));
                record(&credentials, &credentials, WriteDispatch::NotAWrite);
            });
            Ok(value)
        });
        assert!(result.is_err());
    }
}
