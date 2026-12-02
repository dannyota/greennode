use super::{MatcherState, SelectionCache, SentCredentials, SharedIndex, Source};
use crate::wire::product::{
    guard::ReceiptPolicy,
    response::{
        ScanBudget,
        index::{MAX_ROOTS, Selector},
    },
};
use std::sync::Arc;

impl ReceiptPolicy {
    pub(in crate::wire::product) fn selection(self) -> (usize, u8) {
        let local = Source::Redaction.bit() | Source::Derived.bit();
        match self {
            Self::All => (0, u8::MAX),
            Self::Guard | Self::BillingHistory => (1, !local),
            Self::Transport | Self::PrivateIssuance(_) => (2, !(local | Source::Issued.bit())),
        }
    }
}

#[derive(Clone)]
pub(super) struct Membership {
    masks: Box<[u8; MAX_ROOTS]>,
    end: usize,
}

impl Default for Membership {
    fn default() -> Self {
        #[cfg(test)]
        crate::wire::product::guard::receipt_test_counts::MASK
            .with(|count| count.set(count.get() + 1));
        Self {
            masks: Box::new([0; MAX_ROOTS]),
            end: 0,
        }
    }
}

impl Membership {
    pub(super) fn record(&mut self, root: usize, roles: u8) -> Option<()> {
        *self.masks.get_mut(root)? |= roles;
        self.end = self.end.max(root + 1);
        Some(())
    }

    fn masks(&self) -> &[u8] {
        &self.masks[..self.end]
    }

    fn eligible(&self, mask: u8, budget: &ScanBudget) -> Option<(Box<[u8]>, Selector)> {
        let masks = self.masks();
        budget
            .charge(MAX_ROOTS.checked_add(masks.len())?)
            .then_some(())?;
        let mut membership: Box<[u8]> = masks.into();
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
                isolated: false,
            },
            values: Vec::new(),
            sources: Vec::new(),
            imported: Default::default(),
            numeric_product_credential: false,
            incomplete_signin: false,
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
        let work = end
            .checked_add(self.current.len())?
            .checked_add(previous.map_or(0, |known| known.members.len()))?;
        budget.charge(work).then_some(())?;
        let mut members = vec![0; end].into_boxed_slice();
        members[..self.current.len()].copy_from_slice(&self.current);
        if let Some(previous) = previous {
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
        if self.has_incomplete_signin() {
            return None;
        }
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
                    *work = work.checked_sub(MAX_ROOTS)?;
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
                        let id = index.root_id_with_work(value.expose_secret(), work)??;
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
