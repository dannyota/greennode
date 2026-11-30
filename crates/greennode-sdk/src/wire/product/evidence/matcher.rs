use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{SentCredentials, SigninManifest, Source, Sources};
use crate::wire::product::response::ScanBudget;
use crate::wire::product::response::index::{
    Candidate, Index, MAX_ROOTS, Selector, Source as Allowance,
};

#[derive(Clone, Default)]
pub(super) struct MatcherState {
    pub(super) shared: SharedIndex,
    cache: Arc<SelectionCache>,
}

#[derive(Default)]
struct SelectionCache {
    cached: OnceLock<CachedSelection>,
    selected: Option<Box<Selector>>,
}

pub(in crate::wire::product) struct SelectionKey {
    owner: SharedIndex,
    credentials: Arc<SelectionCache>,
}

impl SelectionKey {
    pub(in crate::wire::product) fn same(&self, other: &Self) -> bool {
        self.owner.same(&other.owner) && Arc::ptr_eq(&self.credentials, &other.credentials)
    }
}

struct CachedSelection {
    owner: Weak<Mutex<State>>,
    selector: Selector,
}

#[derive(Default)]
struct State {
    index: Option<Index>,
    receipts: super::super::exit::ReceiptPool,
    admitted: Option<(Weak<SelectionCache>, Membership)>,
    generation: u64,
    exhausted: bool,
    incomplete: bool,
    closed: bool,
    #[cfg(test)]
    fail_seed: bool,
    #[cfg(test)]
    fail_attempt: Option<u64>,
    #[cfg(test)]
    attempts: u64,
    #[cfg(any(test, feature = "test-support"))]
    reservation: Option<Box<dyn FnOnce() + Send>>,
}

#[derive(Clone, Default)]
pub(crate) struct SharedIndex(Arc<Mutex<State>>);

impl SharedIndex {
    pub(in crate::wire::product) fn read<T>(&self, action: impl FnOnce(&Index) -> T) -> Option<T> {
        let state = self.0.lock().ok()?;
        if state.incomplete {
            return None;
        }
        state.index.as_ref().map(action)
    }

    #[cfg(test)]
    pub(crate) fn seed_failure() -> Self {
        Self(Arc::new(Mutex::new(State {
            fail_seed: true,
            ..State::default()
        })))
    }

    #[cfg(test)]
    pub(crate) fn attempt_failure(attempt: u64) -> Self {
        Self(Arc::new(Mutex::new(State {
            fail_attempt: Some(attempt),
            ..State::default()
        })))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn fail_reservation(
        &self,
        paused: impl FnOnce() + Send + 'static,
    ) {
        self.0.lock().unwrap().reservation = Some(Box::new(paused));
    }

    pub(crate) fn admit(&self, credentials: &SentCredentials, received: bool) -> Option<u64> {
        let mut state = self.0.lock().ok()?;
        if state.exhausted || state.closed {
            if received && !state.closed {
                state.incomplete = true;
            }
            return None;
        }
        #[cfg(test)]
        {
            state.attempts += 1;
            if state.fail_attempt == Some(state.attempts) {
                state.reservation = Some(Box::new(|| {}));
            }
        }
        let Some(membership) = state.install(credentials, true) else {
            state.exhausted = true;
            state.incomplete |= received;
            state.generation = state.generation.saturating_add(1);
            return None;
        };
        state.admitted =
            membership.map(|members| (Arc::downgrade(&credentials.matcher.cache), members));
        Some(state.generation)
    }

    pub(in crate::wire::product) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(in crate::wire::product) fn import(
        &self,
        manifest: &SigninManifest,
        credentials: &mut SentCredentials,
    ) -> Option<()> {
        self.publish_records(
            manifest.records(),
            credentials,
            manifest.contains_received_bearer(),
        )
    }

    pub(super) fn issue(&self, values: &[&str], credentials: &mut SentCredentials) -> Option<()> {
        let records = values
            .iter()
            .copied()
            .filter(|value| !value.is_empty())
            .map(|value| (value, Sources::one(Source::Issued)));
        self.publish_records(records, credentials, true)
    }

    fn publish_records<'a>(
        &self,
        records: impl Iterator<Item = (&'a str, Sources)> + Clone,
        credentials: &mut SentCredentials,
        received: bool,
    ) -> Option<()> {
        let mut state = self.0.lock().ok()?;
        if state.exhausted || state.closed {
            state.incomplete |= received && !state.closed;
            return None;
        }
        credentials.matcher.shared = self.clone();
        let before = state.index.as_ref().map(Index::admission_count);
        let result = (|| {
            if state.index.is_none() {
                state.index = Some(Index::new().ok()?);
            }
            let index = state.index.as_mut()?;
            index
                .append_iter(records.clone().flat_map(candidates))
                .ok()?;
            let mut changed = false;
            for (value, roles) in records {
                let id = index.root_id(value)?;
                credentials.record_root(id, roles);
                changed |= index.record_screening_roles(id, roles.0);
            }
            state.advance_if_published(before, changed)
        })();
        if result.is_none() {
            state.exhausted = true;
            state.incomplete |= received;
            state.generation = state.generation.saturating_add(1);
        }
        result
    }

    pub(in crate::wire::product) fn receipt_pool(&self) -> Option<super::super::exit::ReceiptPool> {
        Some(self.0.lock().ok()?.receipts.clone())
    }

    pub(in crate::wire::product) fn at_generation<T>(
        &self,
        generation: u64,
        publish: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self.0.lock().ok()?;
        (!state.closed && !state.exhausted && !state.incomplete && state.generation == generation)
            .then(publish)
    }

    pub(in crate::wire::product) fn generation(&self) -> Option<u64> {
        let state = self.0.lock().ok()?;
        (!state.incomplete).then_some(state.generation)
    }

    pub(in crate::wire::product) fn released(&self, generation: u64) -> bool {
        self.0.lock().is_ok_and(|state| {
            !state.exhausted && !state.incomplete && state.generation == generation
        })
    }

    fn prepare(&self, credentials: &SentCredentials) -> Option<()> {
        let mut state = self.0.lock().ok()?;
        if state.incomplete {
            return None;
        }
        if state.closed || state.exhausted {
            return Some(());
        }
        if state.install(credentials, false).is_none() {
            state.exhausted = true;
            state.generation = state.generation.saturating_add(1);
            return None;
        }
        Some(())
    }

    pub(crate) fn handoff<T>(&self, approval: u64, action: impl FnOnce() -> T) -> Option<T> {
        let mut state = self.0.lock().ok()?;
        if state.closed || state.exhausted {
            return None;
        }
        if state.generation != approval {
            state.exhausted = true;
            return None;
        }
        Some(action())
    }

    #[cfg(test)]
    fn approved(&self, approval: u64) -> bool {
        self.handoff(approval, || ()).is_some()
    }

    pub(in crate::wire::product) fn invalidate_received(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.incomplete = true;
            state.exhausted = true;
            state.generation = state.generation.saturating_add(1);
        }
    }

    pub(crate) fn incomplete(&self) -> bool {
        self.0.lock().map_or(true, |state| state.incomplete)
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.0.lock().map_or(true, |state| state.exhausted)
    }

    pub(in crate::wire::product) fn close_at(&self, generation: Option<u64>) -> bool {
        self.0.lock().is_ok_and(|mut state| {
            state.closed = true;
            state.admitted = None;
            !state.incomplete && !state.exhausted && generation == Some(state.generation)
        })
    }

    pub(crate) fn close(&self) -> bool {
        self.0.lock().is_ok_and(|mut state| {
            state.closed = true;
            state.admitted = None;
            !state.incomplete
        })
    }
}

fn candidates((value, roles): (&str, Sources)) -> impl Iterator<Item = Candidate<'_>> + Clone {
    roles.entries().map(move |source| {
        let allowance = match source {
            Source::Redaction | Source::Issued => Allowance::Local,
            Source::Wire => Allowance::Wire,
            Source::Derived => Allowance::Derived,
            Source::OperationPassword | Source::Credential | Source::Bearer => Allowance::Raw,
        };
        Candidate::new(value, allowance)
    })
}

impl State {
    fn advance_if_published(&mut self, before: Option<usize>, roles_changed: bool) -> Option<()> {
        if roles_changed || self.index.as_ref().map(Index::admission_count) != before {
            self.generation = self.generation.checked_add(1)?;
        }
        Some(())
    }

    fn install(
        &mut self,
        credentials: &SentCredentials,
        capture: bool,
    ) -> Option<Option<Membership>> {
        let before = self.index.as_ref().map(Index::admission_count);
        if self.index.is_none() {
            #[cfg(test)]
            if self.fail_seed {
                return None;
            }
            self.index = Some(Index::new().ok()?);
        }
        let index = self.index.as_mut()?;
        let candidates = credentials
            .values
            .iter()
            .zip(&credentials.sources)
            .flat_map(|(value, roles)| candidates((value.expose_secret(), *roles)));
        #[cfg(any(test, feature = "test-support"))]
        if let Some(reservation) = self.reservation.take() {
            index
                .append_iter_before_publish(candidates, || {
                    reservation();
                    Err(crate::wire::product::response::index::AdmissionError::Allocation)
                })
                .ok()?;
            self.advance_if_published(before, false)?;
            return Some(None);
        }
        index.append_iter(candidates).ok()?;
        let mut changed = false;
        let mut membership = capture.then(Membership::default);
        if let Some(membership) = &mut membership {
            for (id, roles) in credentials.imported.iter() {
                membership.record(id, roles.0)?;
            }
        }
        for (value, roles) in credentials.values.iter().zip(&credentials.sources) {
            if value.expose_secret().is_empty() {
                continue;
            }
            let id = index.root_id(value.expose_secret())?;
            changed |= index.record_screening_roles(id, roles.0);
            if let Some(membership) = &mut membership {
                membership.record(id, roles.0)?;
            }
        }
        self.advance_if_published(before, changed)?;
        Some(membership)
    }
}

impl MatcherState {
    pub(super) fn new_selection(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            cache: Arc::default(),
        }
    }
}

impl SentCredentials {
    pub(in crate::wire::product) fn shared_index(&self) -> SharedIndex {
        self.matcher.shared.clone()
    }

    pub(crate) fn import_manifest(
        &mut self,
        manifest: &SigninManifest,
    ) -> Result<(), Box<crate::Error>> {
        let shared =
            super::super::exit::current_index().unwrap_or_else(|| self.matcher.shared.clone());
        if !self.imported.is_empty() && !shared.same(&self.matcher.shared) {
            return Err(Box::new(crate::Error::new(crate::ErrorClass::InvalidInput)));
        }
        self.matcher.shared = shared.clone();
        shared
            .import(manifest, self)
            .ok_or_else(|| Box::new(crate::Error::new(crate::ErrorClass::InvalidInput)))
    }

    pub(in crate::wire::product) fn selection_key(&self) -> SelectionKey {
        SelectionKey {
            owner: self.index_owner(),
            credentials: self.matcher.cache.clone(),
        }
    }

    pub(in crate::wire::product) fn prepare_matcher(&self) -> Option<()> {
        if self.matcher_selection().is_some() {
            return Some(());
        }
        self.index_owner().prepare(self)
    }

    pub(in crate::wire::product) fn index_owner(&self) -> SharedIndex {
        super::super::exit::current_index().unwrap_or_else(|| self.matcher.shared.clone())
    }

    pub(in crate::wire::product) fn matcher_selection(&self) -> Option<(SharedIndex, Selector)> {
        let shared = self.index_owner();
        if let Some(selector) = self.matcher.cache.selected.as_deref() {
            return shared
                .same(&self.matcher.shared)
                .then_some((shared, *selector));
        }
        let cached = self.matcher.cache.cached.get();
        let selector = if let Some(cached) =
            cached.filter(|cached| cached.owner.as_ptr() == Arc::as_ptr(&shared.0))
        {
            cached.selector
        } else {
            let selector = self.select(&shared)?;
            let _ = self.matcher.cache.cached.set(CachedSelection {
                owner: Arc::downgrade(&shared.0),
                selector,
            });
            selector
        };
        Some((shared, selector))
    }

    fn select(&self, shared: &SharedIndex) -> Option<Selector> {
        if !self.imported.is_empty() && !shared.same(&self.matcher.shared) {
            return None;
        }
        shared.read(|index| {
            let mut selector = Selector::default();
            for (id, _) in self.imported.iter() {
                selector.insert(id);
            }
            for (value, roles) in self.values.iter().zip(&self.sources) {
                if !value.expose_secret().is_empty() {
                    let id = index.root_id(value.expose_secret())?;
                    if !index.has_screening_roles(id, roles.0) {
                        return None;
                    }
                    selector.insert(id);
                }
            }
            Some(selector)
        })?
    }
}

impl super::super::guard::ReceiptPolicy {
    pub(in crate::wire::product) fn selection(self) -> (usize, u8) {
        let local = Source::Redaction.bit() | Source::Derived.bit();
        match self {
            Self::All | Self::Catalogue => (0, u8::MAX),
            Self::Guard => (1, !local),
            Self::Transport | Self::PrivateIssuance(_) => (2, !(local | Source::Issued.bit())),
        }
    }
}

#[derive(Clone)]
struct Membership {
    masks: Box<[u8; MAX_ROOTS]>,
    end: usize,
}

impl Default for Membership {
    fn default() -> Self {
        Self {
            masks: Box::new([0; MAX_ROOTS]),
            end: 0,
        }
    }
}

impl Membership {
    fn record(&mut self, root: usize, roles: u8) -> Option<()> {
        *self.masks.get_mut(root)? |= roles;
        self.end = self.end.max(root + 1);
        Some(())
    }

    fn masks(&self) -> &[u8] {
        &self.masks[..self.end]
    }

    fn eligible(&self, mask: u8, budget: &ScanBudget) -> Option<(Box<[u8]>, Selector)> {
        budget.charge(MAX_ROOTS).then_some(())?;
        let mut membership: Box<[u8]> = self.masks().into();
        let mut selector = Selector::default();
        for (id, selected) in membership.iter_mut().enumerate() {
            *selected &= mask;
            if *selected != 0 {
                selector.insert(id);
            }
        }
        Some((membership, selector))
    }
}

pub(in crate::wire::product) struct SourceSelection {
    current: Box<[u8]>,
    traversal: (bool, [usize; 2]),
    full: Selector,
}

pub(in crate::wire::product) struct CheckedMembership {
    members: Box<[u8]>,
    traversal: (bool, [usize; 2]),
}

#[cfg(test)]
impl CheckedMembership {
    pub(in crate::wire::product) fn len(&self) -> usize {
        self.members.len()
    }
}

impl SourceSelection {
    pub(in crate::wire::product) fn matcher(
        &self,
        checked: Option<&CheckedMembership>,
        shared: &SharedIndex,
        budget: &ScanBudget,
    ) -> Option<Option<SentCredentials>> {
        budget.charge(1).then_some(())?;
        let selector = match checked.filter(|checked| checked.traversal == self.traversal) {
            Some(checked) => {
                budget.charge(self.current.len()).then_some(())?;
                let mut delta = Selector::default();
                let mut changed = false;
                for (id, &eligible) in self.current.iter().enumerate() {
                    if eligible & !checked.members.get(id).copied().unwrap_or_default() != 0 {
                        delta.insert(id);
                        changed = true;
                    }
                }
                if !changed {
                    return Some(None);
                }
                delta
            }
            None => self.full,
        };
        Some(Some(SentCredentials {
            matcher: MatcherState {
                shared: shared.clone(),
                cache: Arc::new(SelectionCache {
                    selected: Some(Box::new(selector.with_traversal(self.traversal))),
                    ..SelectionCache::default()
                }),
            },
            ..SentCredentials::default()
        }))
    }

    pub(in crate::wire::product) fn checked(
        &self,
        previous: Option<&CheckedMembership>,
        budget: &ScanBudget,
    ) -> Option<CheckedMembership> {
        let previous = previous.filter(|previous| previous.traversal == self.traversal);
        let end = self
            .current
            .len()
            .max(previous.map_or(0, |known| known.members.len()));
        budget.charge(end).then_some(())?;
        let mut members = vec![0; end].into_boxed_slice();
        members[..self.current.len()].copy_from_slice(&self.current);
        if let Some(previous) = previous {
            budget.charge(previous.members.len()).then_some(())?;
            for (known, checked) in members.iter_mut().zip(previous.members.iter()) {
                *known |= checked;
            }
        }
        Some(CheckedMembership {
            members,
            traversal: self.traversal,
        })
    }
}

impl SentCredentials {
    pub(in crate::wire::product) fn receipt_membership(
        &self,
        shared: &SharedIndex,
        budget: &ScanBudget,
    ) -> Option<impl Fn(u8) -> Option<SourceSelection>> {
        budget.charge(1).then_some(())?;
        if !self.imported.is_empty() && !shared.same(&self.matcher.shared) {
            return None;
        }
        let members = {
            let state = shared.0.lock().ok()?;
            if state.incomplete || state.exhausted || state.closed {
                return None;
            }
            let index = state.index.as_ref()?;
            match &state.admitted {
                Some((owner, members)) if owner.as_ptr() == Arc::as_ptr(&self.matcher.cache) => {
                    budget.charge(MAX_ROOTS).then_some(())?;
                    members.clone()
                }
                _ => budget.spend(|work| {
                    if !self.imported.is_empty() {
                        *work = work.checked_sub(MAX_ROOTS)?;
                    }
                    let mut members = Membership::default();
                    for (id, roles) in self.imported.iter() {
                        if !index.has_screening_roles(id, roles.0) {
                            return None;
                        }
                        members.record(id, roles.0)?;
                    }
                    for (value, roles) in self.values.iter().zip(&self.sources) {
                        *work = work.checked_sub(1)?;
                        let id = index.root_id_with_work(value.expose_secret(), work)?;
                        if !index.has_screening_roles(id, roles.0) {
                            return None;
                        }
                        members.record(id, roles.0)?;
                    }
                    Some(members)
                })?,
            }
        };
        Some(move |mask| {
            let (current, full) = members.eligible(mask, budget)?;
            let traversal = shared
                .read(|index| budget.spend(|work| index.select(full, work)))??
                .traversal();
            Some(SourceSelection {
                current,
                traversal,
                full,
            })
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SentCredentials {
    pub(crate) fn matcher_limit_fixture() -> Self {
        let mut credentials = Self::default();
        credentials.matcher.shared = SharedIndex::seeded();
        let mut local = String::with_capacity(131_072);
        for (count, bytes, role, fill) in [
            (256, 1024, Source::Credential, 'z'),
            (1024, 1024, Source::Wire, 'Z'),
            (256, 512, Source::Redaction, 'x'),
        ] {
            for i in 0..count {
                let value = match (role, i) {
                    (Source::Wire, 0) => format!("Bearer {}", Self::matcher_fixture_bearer()),
                    (Source::Wire, 1) => format!("{i:08x}{}", "Z".repeat(bytes - 15)),
                    _ => format!("{i:08x}{}", fill.to_string().repeat(bytes - 8)),
                };
                if role == Source::Redaction {
                    local.push_str(&value);
                }
                credentials.record_from(&crate::Secret::new(value), role);
            }
        }
        let derived = data_encoding::BASE64.encode(local.as_bytes());
        credentials.record_from(&crate::Secret::new(derived), Source::Derived);
        credentials
    }

    pub(crate) fn matcher_fixture_bearer() -> String {
        format!("00000000{}", "z".repeat(1016))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SharedIndex {
    pub(in crate::wire::product) fn seeded() -> Self {
        Self::seeded_with(0x85c4_6db7_203a_ade7)
    }

    pub(in crate::wire::product) fn seeded_with(mut seed: u64) -> Self {
        let index = Index::with_entropy(|bytes| {
            for byte in bytes {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *byte = seed as u8;
            }
            Ok(())
        })
        .ok();
        Self(Arc::new(Mutex::new(State {
            index,
            ..State::default()
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::product::response::{BodyMatcher, Screen};

    #[test]
    fn promotion_within_raw_allowance_revokes_the_queued_handoff() {
        let shared = SharedIndex::default();
        let mut credentials = SentCredentials::default();
        let value = crate::Secret::new("synthetic-value");
        credentials.record_from(&value, Source::OperationPassword);
        let approval = shared.admit(&credentials, false).unwrap();
        credentials.record_bearer(&value);
        let promoted = shared.admit(&credentials, false).unwrap();
        assert_ne!(approval, promoted);
        assert!(shared.handoff(approval, || ()).is_none());
    }

    #[test]
    fn importing_the_configured_password_counts_one_root() {
        let mut original = SentCredentials::default();
        original.record(&crate::Secret::new("toy-password"));
        let manifest = SigninManifest::new(&original).unwrap();
        original.import_manifest(&manifest).unwrap();
        assert_eq!(original.len(), 1);
    }

    #[test]
    fn selecting_unpublished_credentials_leaves_the_index_unchanged() {
        let mut known = SentCredentials::default();
        known.record(&crate::Secret::new("known-value"));
        let shared = known.shared_index();
        let generation = shared.admit(&known, false).unwrap();
        let mut pending = known.clone();
        pending.record(&crate::Secret::new("pending-value"));
        assert!(pending.matcher_selection().is_none());
        assert!(shared.approved(generation));
        assert!(
            shared
                .read(|index| index.root_id("pending-value").is_none())
                .unwrap()
        );
    }

    #[test]
    fn exact_ledger_caps_accept_and_one_past_is_terminal() {
        for (source, count, bytes) in [
            (Source::Credential, 256, 262_144),
            (Source::Wire, 1024, 1_048_576),
            (Source::Redaction, 256, 131_072),
            (Source::Derived, 1, 174_764),
        ] {
            let shared = SharedIndex::default();
            let mut accepted = SentCredentials::default();
            for root in 0..count {
                let text = format!("{root:08x}{}", "A".repeat(bytes / count - 8));
                accepted.record_from(&crate::Secret::new(text), source);
            }
            assert!(shared.admit(&accepted, false).is_some());
            accepted.record_from(&crate::Secret::new("additional-value"), source);
            assert!(shared.admit(&accepted, false).is_none());
            assert!(shared.exhausted());

            let shared = SharedIndex::default();
            let mut long = SentCredentials::default();
            long.record_from(&crate::Secret::new("A".repeat(bytes + 1)), source);
            assert!(shared.admit(&long, false).is_none());
        }
    }

    #[test]
    fn overlapping_admission_after_reservation_rollback_refuses_the_waiter() {
        let shared = SharedIndex::default();
        let mut existing = SentCredentials::default();
        existing.record(&crate::Secret::new("already-admitted"));
        assert!(shared.admit(&existing, false).is_some());
        let (staged, ready) = std::sync::mpsc::sync_channel(0);
        let (release, wait) = std::sync::mpsc::sync_channel(0);
        shared.fail_reservation(move || {
            staged.send(()).unwrap();
            wait.recv().unwrap();
        });
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                let mut batch = SentCredentials::default();
                batch.record(&crate::Secret::new("rollback-value".repeat(1000)));
                assert!(shared.admit(&batch, false).is_none());
            });
            ready.recv().unwrap();
            let (queued, started) = std::sync::mpsc::sync_channel(0);
            let waiter = &shared;
            let second = scope.spawn(move || {
                queued.send(()).unwrap();
                assert!(waiter.admit(&existing, false).is_none());
            });
            started.recv().unwrap();
            release.send(()).unwrap();
            first.join().unwrap();
            second.join().unwrap();
        });
        assert!(
            shared
                .read(|index| index.root_id("already-admitted").is_some()
                    && index.root_id(&"rollback-value".repeat(1000)).is_none())
                .unwrap()
        );
    }

    #[test]
    fn rejected_admission_is_terminal_and_received_refusal_is_incomplete() {
        let index = SharedIndex::default();
        let mut evidence = SentCredentials::default();
        evidence.record(&crate::Secret::new("synthetic-a"));
        let approval = index.admit(&evidence, false).unwrap();
        let mut too_large = SentCredentials::default();
        too_large.record(&crate::Secret::new("!".repeat(262_145)));
        assert!(index.admit(&too_large, true).is_none());
        assert!(!index.approved(approval));
        assert!(index.incomplete());
        assert!(index.admit(&evidence, false).is_none());
    }

    #[test]
    fn guard_and_password_views_share_the_original_index() {
        let user = crate::Secret::new("local-redaction-value");
        let password = crate::Secret::new("undertest-password");
        let transport = crate::Secret::new("toy-transport");
        let mut evidence = super::super::Evidence::new();
        evidence.add_redaction(&user);
        evidence.add_operation_password(&password);
        evidence.add_secret(&transport);
        let original = evidence.credentials();
        assert!(original.prepare_matcher().is_some());
        let guard = original.guard_credentials();
        let authorized = original.without_operation_password(&password);
        let original_index = original.matcher_selection().unwrap().0;
        assert!(Arc::ptr_eq(
            &original_index.0,
            &guard.matcher_selection().unwrap().0.0
        ));
        assert!(Arc::ptr_eq(
            &original_index.0,
            &authorized.matcher_selection().unwrap().0.0
        ));
        let input = user.expose_secret().as_bytes();
        assert_eq!(
            BodyMatcher::new(original, input.len()).scan(input, false),
            Screen::Reflected
        );
        assert_eq!(
            BodyMatcher::new(&guard, input.len()).scan(input, false),
            Screen::Clean
        );
        let input = password.expose_secret().as_bytes();
        assert_eq!(
            BodyMatcher::new(&authorized, input.len()).scan(input, false),
            Screen::Clean
        );
        let input = transport.expose_secret().as_bytes();
        assert_eq!(
            BodyMatcher::new(&authorized, input.len()).scan(input, false),
            Screen::Reflected
        );
    }
}
