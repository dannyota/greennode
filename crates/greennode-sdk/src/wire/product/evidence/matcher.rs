use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{SentCredentials, Source};
use crate::wire::product::response::index::{Candidate, Index, Selector, Source as Allowance};

#[derive(Clone, Default)]
pub(super) struct MatcherState {
    pub(super) shared: SharedIndex,
    cached: Arc<OnceLock<CachedSelection>>,
}

struct CachedSelection {
    owner: Weak<Mutex<Option<Index>>>,
    selector: Option<Selector>,
}

#[derive(Clone, Default)]
pub(in crate::wire::product) struct SharedIndex(Arc<Mutex<Option<Index>>>);

impl SharedIndex {
    pub(in crate::wire::product) fn read<T>(&self, action: impl FnOnce(&Index) -> T) -> Option<T> {
        self.0.lock().ok()?.as_ref().map(action)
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
    pub(in crate::wire::product) fn matcher_selection(&self) -> Option<(SharedIndex, Selector)> {
        let shared =
            super::super::exit::current_index().unwrap_or_else(|| self.matcher.shared.clone());
        let cached = self.matcher.cached.get_or_init(|| CachedSelection {
            owner: Arc::downgrade(&shared.0),
            selector: self.select(&shared),
        });
        let selection = if cached.owner.as_ptr() == Arc::as_ptr(&shared.0) {
            cached.selector
        } else {
            self.select(&shared)
        }?;
        Some((shared, selection))
    }

    fn select(&self, shared: &SharedIndex) -> Option<Selector> {
        let mut slot = shared.0.lock().ok()?;
        if slot.is_none() {
            *slot = Some(Index::new().ok()?);
        }
        let index = slot.as_mut()?;
        let candidates = self
            .values
            .iter()
            .zip(&self.sources)
            .map(|(value, source)| {
                let allowance = match source {
                    Source::Redaction | Source::Issued => Allowance::Local,
                    Source::Wire => Allowance::Wire,
                    Source::Derived => Allowance::Derived,
                    Source::OperationPassword | Source::Credential | Source::Bearer => {
                        Allowance::Raw
                    }
                };
                Candidate::new(value.expose_secret(), allowance)
            });
        index.append_iter(candidates).ok()?;
        let mut selector = Selector::default();
        for value in &self.values {
            if !value.expose_secret().is_empty() {
                selector.insert(index.root_id(value.expose_secret())?);
            }
        }
        Some(selector)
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
        let mut seed = 0x85c4_6db7_203a_ade7u64;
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
        Self(Arc::new(Mutex::new(index)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::product::response::{BodyMatcher, Screen};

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
