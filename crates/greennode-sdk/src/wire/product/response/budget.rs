use super::PreparedSelection;
use crate::wire::product::evidence::SelectionKey;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const BASE: usize = 64 << 10;
const CEILING: usize = 1 << 30;
const PER_BYTE: usize = 48;

#[derive(Clone)]
pub(crate) struct ScanBudget(Arc<Mutex<Work>>);

struct Work {
    total: usize,
    remaining: usize,
    exhausted: bool,
    selection: Option<(SelectionKey, Arc<PreparedSelection>)>,
}

impl ScanBudget {
    pub(crate) fn new(bytes: usize) -> Self {
        let total = BASE
            .saturating_add(bytes.saturating_mul(PER_BYTE))
            .min(CEILING);
        Self::with_total(total)
    }

    pub(super) fn with_total(total: usize) -> Self {
        Self(Arc::new(Mutex::new(Work {
            total,
            remaining: total,
            exhausted: false,
            selection: None,
        })))
    }

    pub(crate) fn for_decision(bytes: usize) -> Self {
        if let Some(budget) = active_budget() {
            budget.credit(bytes);
            budget
        } else {
            Self::new(bytes)
        }
    }

    pub(crate) fn credit(&self, bytes: usize) -> bool {
        let Ok(mut work) = self.0.lock() else {
            return false;
        };
        if work.exhausted {
            return false;
        }
        let total = work
            .total
            .saturating_add(bytes.saturating_mul(PER_BYTE))
            .min(CEILING);
        work.remaining += total - work.total;
        work.total = total;
        true
    }

    pub(crate) fn charge(&self, units: usize) -> bool {
        self.spend(|remaining| {
            *remaining = remaining.checked_sub(units)?;
            Some(())
        })
        .is_some()
    }

    pub(crate) fn spend<T>(&self, run: impl FnOnce(&mut usize) -> Option<T>) -> Option<T> {
        let mut work = self.0.lock().ok()?;
        if work.exhausted {
            return None;
        }
        let result = run(&mut work.remaining);
        if result.is_none() {
            work.exhausted = true;
            work.remaining = 0;
        }
        result
    }

    pub(super) fn cached_selection(&self, key: &SelectionKey) -> Option<Arc<PreparedSelection>> {
        let work = self.0.lock().ok()?;
        let (owner, selection) = work.selection.as_ref()?;
        owner.same(key).then(|| selection.clone())
    }

    pub(super) fn remember_selection(&self, key: SelectionKey, selection: Arc<PreparedSelection>) {
        if let Ok(mut work) = self.0.lock() {
            work.selection = Some((key, selection));
        }
    }

    pub(crate) fn with_debug<T>(&self, render: impl FnOnce() -> T) -> T {
        let budget = self.clone();
        crate::Error::with_render_meter(
            move |len| budget.charge(1) && budget.credit(len) && budget.charge(len),
            render,
        )
    }

    #[cfg(test)]
    pub(crate) fn spent(&self) -> usize {
        let work = self.0.lock().unwrap();
        work.total - work.remaining
    }

    #[cfg(test)]
    pub(crate) fn remaining(&self) -> usize {
        self.0.lock().unwrap().remaining
    }
}

thread_local! {
    static ACTIVE: std::cell::RefCell<Option<ScanBudget>> = const { std::cell::RefCell::new(None) };
}

struct Restore(Option<ScanBudget>);

impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub(crate) fn with_budget<T>(budget: &ScanBudget, action: impl FnOnce() -> T) -> T {
    let previous = ACTIVE.with(|slot| slot.borrow_mut().replace(budget.clone()));
    let _restore = Restore(previous);
    action()
}

pub(crate) fn active_budget() -> Option<ScanBudget> {
    ACTIVE.with(|slot| slot.borrow().clone())
}

tokio::task_local! {
    static MONITOR_PROJECTION: ScanBudget;
}

pub(in crate::wire::product) fn note_indeterminate_projection() {
    let _ = MONITOR_PROJECTION.try_with(|budget| budget.spend(|_| None::<()>));
}

#[allow(
    clippy::result_large_err,
    reason = "Monitor methods return Failure with the typed output"
)]
pub(crate) async fn monitor_projection<T>(
    future: impl std::future::Future<Output = Result<T, crate::Failure<T>>>,
) -> Result<T, crate::Failure<T>> {
    let budget = ScanBudget::new(0);
    let mut future = std::pin::pin!(future);
    let result = MONITOR_PROJECTION
        .scope(
            budget.clone(),
            std::future::poll_fn(|cx| with_budget(&budget, || future.as_mut().poll(cx))),
        )
        .await;
    if budget.charge(0) {
        return result;
    }
    let (error, dispatch) = match result {
        Ok(_) => (
            crate::Error::new(crate::ErrorClass::Api),
            crate::WriteDispatch::NotAWrite,
        ),
        Err(failure) => {
            let (error, _, dispatch) = failure.into_parts();
            (error, dispatch)
        }
    };
    Err(crate::Failure::new(error, None, dispatch))
}

pub(in crate::wire::product) fn reply_budget(bytes: usize) -> ScanBudget {
    MONITOR_PROJECTION
        .try_with(|budget| {
            budget.credit(bytes);
            budget.clone()
        })
        .unwrap_or_else(|_| ScanBudget::new(bytes))
}

pub(crate) struct ScanWriter<'a> {
    bytes: Zeroizing<Vec<u8>>,
    budget: &'a ScanBudget,
}

impl<'a> ScanWriter<'a> {
    const CAP: usize = 64 << 20;

    pub(crate) fn new(budget: &'a ScanBudget) -> Self {
        Self {
            bytes: Zeroizing::new(Vec::new()),
            budget,
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn into_bytes(self) -> Zeroizing<Vec<u8>> {
        self.bytes
    }
}

impl std::io::Write for ScanWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > Self::CAP
            || !self.budget.charge(1)
            || !self.budget.credit(bytes.len())
            || !self.budget.charge(bytes.len())
        {
            return Err(std::io::Error::other("screened rendering limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::fmt::Write for ScanWriter<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        std::io::Write::write_all(self, text.as_bytes()).map_err(|_| std::fmt::Error)
    }
}

#[cfg(test)]
mod tests {
    use super::ScanBudget;

    #[tokio::test]
    async fn exhausted_monitor_projection_cannot_publish_a_success() {
        let result: Result<(), crate::Failure<()>> = super::monitor_projection(async {
            assert!(!super::active_budget().unwrap().charge(65_537));
            Ok(())
        })
        .await;
        assert!(result.is_err());
    }

    #[test]
    fn budget_credits_each_representation_and_latches_exhaustion() {
        let budget = ScanBudget::new(8 << 20);
        assert_eq!(budget.remaining(), 402_718_720);
        assert!(budget.charge(402_718_720));
        assert!(budget.credit(1));
        assert_eq!(budget.remaining(), 48);
        assert!(!budget.charge(49));
        assert!(!budget.credit(1));
    }

    #[test]
    fn credit_never_restores_work_above_the_total_ceiling() {
        let budget = ScanBudget::new(64 << 20);
        assert!(budget.charge(17));
        assert!(budget.credit(1));
        assert_eq!(budget.remaining(), (1 << 30) - 17);
    }
}
