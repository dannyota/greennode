use std::sync::Arc;
use zeroize::Zeroizing;

use super::{SentCredentials, Source, Sources};
use crate::wire::product::response::index::{Candidate, Source as Allowance};

pub(crate) struct SigninManifest {
    bytes: Zeroizing<Vec<u8>>,
    entries: Zeroizing<Vec<[u32; 4]>>,
}

impl std::fmt::Debug for SigninManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigninManifest([redacted])")
    }
}

impl SigninManifest {
    pub(crate) fn checked(credentials: &SentCredentials) -> Result<Arc<Self>, Box<crate::Error>> {
        Self::new(credentials).ok_or_else(|| {
            if let Some(index) = crate::wire::product::exit::current_index() {
                index.invalidate_received();
            }
            Box::new(crate::Error::new(crate::ErrorClass::InvalidInput))
        })
    }

    pub(crate) fn new(credentials: &SentCredentials) -> Option<Arc<Self>> {
        let mut lengths = [0usize; 2];
        let mut counts = [0usize; 2];
        let sources = credentials.values.iter().zip(&credentials.sources);
        let mut total = 0usize;
        for (secret, roles) in sources.clone() {
            let len = secret.expose_secret().len();
            if roles.has(Source::Wire) {
                counts[1] = counts[1].checked_add(1)?;
                lengths[1] = lengths[1].checked_add(len)?;
            }
            if roles.entries().any(|role| {
                matches!(
                    role,
                    Source::Credential | Source::Bearer | Source::OperationPassword
                )
            }) {
                counts[0] = counts[0].checked_add(1)?;
                lengths[0] = lengths[0].checked_add(len)?;
            }
            if roles.entries().any(|role| {
                matches!(
                    role,
                    Source::Redaction
                        | Source::Derived
                        | Source::Issued
                        | Source::OperationPassword
                )
            }) {
                return None;
            }
            total = total.checked_add(len)?;
        }
        if counts[0] > 256 || counts[1] > 1024 || lengths[0] > 262_144 || lengths[1] > 1_048_576 {
            return None;
        }
        let mut bytes = Zeroizing::new(Vec::new());
        bytes.try_reserve_exact(total).ok()?;
        let mut entries = Zeroizing::new(Vec::new());
        entries.try_reserve_exact(credentials.values.len()).ok()?;
        for (secret, roles) in sources {
            let text = secret.expose_secret();
            entries.push([bytes.len() as u32, text.len() as u32, u32::from(roles.0), 0]);
            bytes.extend_from_slice(text.as_bytes());
        }
        Some(Arc::new(Self { bytes, entries }))
    }

    #[cfg(feature = "test-support")]
    pub(in crate::wire::product) fn bound(&self) -> usize {
        4096 * (self.bytes.len().div_ceil(4096) + (self.entries.len() * 16).div_ceil(4096) + 1)
    }

    pub(super) fn contains_received_bearer(&self) -> bool {
        self.records().any(|(_, roles)| roles.has(Source::Bearer))
    }

    pub(super) fn records(&self) -> impl Iterator<Item = (&str, Sources)> + Clone {
        self.entries.iter().filter_map(|&[offset, len, roles, _]| {
            let start = offset as usize;
            let end = start + len as usize;
            Some((
                std::str::from_utf8(self.bytes.get(start..end)?).ok()?,
                Sources(roles as u8),
            ))
        })
    }

    pub(in crate::wire::product) fn candidates(
        &self,
    ) -> impl Iterator<Item = Candidate<'_>> + Clone {
        self.records().flat_map(|(value, roles)| {
            roles.entries().map(move |role| {
                Candidate::new(
                    value,
                    if role == Source::Wire {
                        Allowance::Wire
                    } else {
                        Allowance::Raw
                    },
                )
            })
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct ImportedRoots(
    Option<Arc<Zeroizing<[u8; super::super::response::index::MAX_ROOTS]>>>,
);

impl ImportedRoots {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (usize, Sources)> + '_ {
        self.0
            .iter()
            .flat_map(|roles| roles.iter().copied().enumerate())
            .filter_map(|(id, mask)| (mask != 0).then_some((id, Sources(mask))))
    }

    pub(super) fn filtered(&self, keep: impl Fn(Source) -> bool) -> Self {
        let mut filtered = Self::default();
        let mask = Source::ALL
            .into_iter()
            .filter(|source| keep(*source))
            .fold(0, |mask, source| mask | source.bit());
        for (id, sources) in self.iter() {
            if sources.0 & mask != 0 {
                filtered.record(id, Sources(sources.0 & mask));
            }
        }
        filtered
    }

    fn record(&mut self, id: usize, roles: Sources) -> bool {
        let root_roles = self.0.get_or_insert_with(|| {
            Arc::new(Zeroizing::new(
                [0; super::super::response::index::MAX_ROOTS],
            ))
        });
        if root_roles[id] & roles.0 == roles.0 {
            return false;
        }
        Arc::make_mut(root_roles)[id] |= roles.0;
        true
    }
}

impl SentCredentials {
    pub(crate) fn extend(&mut self, credentials: &Self) {
        self.incomplete_signin |= credentials.incomplete_signin;
        self.numeric_product_credential |= credentials.numeric_product_credential;
        if !credentials.imported.is_empty() {
            if self.imported.is_empty() {
                self.matcher.shared = credentials.matcher.shared.clone();
            }
            if !self.matcher.shared.same(&credentials.matcher.shared) {
                self.incomplete_signin = true;
            } else {
                for (root, roles) in credentials.imported.iter() {
                    self.record_root(root, roles);
                }
            }
        }
        for (secret, roles) in credentials.values.iter().zip(&credentials.sources) {
            for source in roles.entries() {
                self.record_from(secret, source);
            }
        }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.values.is_empty() && self.imported.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        if self.imported.is_empty() {
            return self.values.len();
        }
        self.matcher_selection()
            .map_or(usize::MAX, |(_, roots)| roots.count())
    }

    pub(crate) fn contains_exact(&self, text: &str, folded: bool) -> bool {
        let eq = |value: &str| {
            if folded {
                value.eq_ignore_ascii_case(text)
            } else {
                value == text
            }
        };
        self.values.iter().any(|value| eq(value.expose_secret()))
            || self
                .matcher
                .shared
                .read(|index| {
                    self.imported
                        .iter()
                        .any(|(id, _)| index.root_is(id, text.as_bytes(), folded))
                })
                .unwrap_or(!self.imported.is_empty())
    }

    pub(super) fn record_root(&mut self, id: usize, roles: Sources) {
        if self.imported.record(id, roles) {
            self.matcher = self.matcher.new_selection();
        }
    }
}
