use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{SentCredentials, SigninManifest, Source};
use crate::wire::product::response::index::{Candidate, Index, Selector, Source as Allowance};

#[derive(Clone, Default)]
pub(super) struct MatcherState {
    pub(super) shared: SharedIndex,
    cached: Arc<OnceLock<CachedSelection>>,
}

struct CachedSelection {
    owner: Weak<Mutex<State>>,
    selector: Selector,
}

#[derive(Default)]
struct State {
    index: Option<Index>,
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
        if state.install(credentials).is_none() {
            state.exhausted = true;
            state.incomplete |= received;
            state.generation = state.generation.saturating_add(1);
            return None;
        }
        Some(state.generation)
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(in crate::wire::product) fn import(
        &self,
        manifest: &SigninManifest,
        credentials: &mut SentCredentials,
    ) -> Option<()> {
        let mut state = self.0.lock().ok()?;
        if state.exhausted || state.closed {
            return None;
        }
        credentials.matcher.shared = self.clone();
        let before = state.index.as_ref().map(Index::admission_count);
        let result = (|| {
            if state.index.is_none() {
                state.index = Some(Index::new().ok()?);
            }
            let index = state.index.as_mut()?;
            index.append_iter(manifest.candidates()).ok()?;
            for (value, roles) in manifest.records() {
                credentials.record_root(index.root_id(value)?, roles);
            }
            Some(())
        })();
        if result.is_none() {
            state.exhausted = true;
            state.incomplete |= manifest.contains_received_bearer();
            state.generation = state.generation.saturating_add(1);
        } else {
            state.advance_if_published(before)?;
        }
        result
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
        if state.install(credentials).is_none() {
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

    pub(super) fn invalidate_received(&self) {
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
            !state.incomplete && !state.exhausted && generation == Some(state.generation)
        })
    }

    pub(crate) fn close(&self) -> bool {
        self.0.lock().is_ok_and(|mut state| {
            state.closed = true;
            !state.incomplete
        })
    }
}

impl State {
    fn advance_if_published(&mut self, before: Option<usize>) -> Option<()> {
        if self.index.as_ref().map(Index::admission_count) != before {
            self.generation = self.generation.checked_add(1)?;
        }
        Some(())
    }

    fn install(&mut self, credentials: &SentCredentials) -> Option<()> {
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
            .flat_map(|(value, sources)| {
                sources.entries().map(move |source| {
                    let allowance = match source {
                        Source::Redaction | Source::Issued => Allowance::Local,
                        Source::Wire => Allowance::Wire,
                        Source::Derived => Allowance::Derived,
                        Source::OperationPassword | Source::Credential | Source::Bearer => {
                            Allowance::Raw
                        }
                    };
                    Candidate::new(value.expose_secret(), allowance)
                })
            });
        #[cfg(any(test, feature = "test-support"))]
        if let Some(reservation) = self.reservation.take() {
            index
                .append_iter_before_publish(candidates, || {
                    reservation();
                    Err(crate::wire::product::response::index::AdmissionError::Allocation)
                })
                .ok()?;
            return self.advance_if_published(before);
        }
        index.append_iter(candidates).ok()?;
        self.advance_if_published(before)
    }
}

impl MatcherState {
    pub(super) fn new_selection(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            cached: Arc::default(),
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

    pub(in crate::wire::product) fn prepare_matcher(&self) -> Option<()> {
        self.index_owner().prepare(self)
    }

    fn index_owner(&self) -> SharedIndex {
        super::super::exit::current_index().unwrap_or_else(|| self.matcher.shared.clone())
    }

    pub(in crate::wire::product) fn matcher_selection(&self) -> Option<(SharedIndex, Selector)> {
        let shared = self.index_owner();
        let cached = self.matcher.cached.get();
        let selector = if let Some(cached) =
            cached.filter(|cached| cached.owner.as_ptr() == Arc::as_ptr(&shared.0))
        {
            cached.selector
        } else {
            let selector = self.select(&shared)?;
            let _ = self.matcher.cached.set(CachedSelection {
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
            for value in &self.values {
                if !value.expose_secret().is_empty() {
                    selector.insert(index.root_id(value.expose_secret())?);
                }
            }
            Some(selector)
        })?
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
