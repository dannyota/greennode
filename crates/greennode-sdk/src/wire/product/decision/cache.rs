use super::{Route, State};
use crate::{
    Error,
    wire::product::{exit, guard::SourceSet, operation},
};
use http::Method;
use zeroize::Zeroizing;

const LIMIT: usize = 64;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CacheKey {
    operation: &'static str,
    method: Method,
    template: &'static str,
    product: &'static str,
    probe_project: bool,
    region: String,
    project: Option<String>,
}

impl CacheKey {
    pub(crate) fn new(route: &Route, region: &str, project: Option<&str>) -> Self {
        Self {
            operation: route.operation,
            method: route.method.clone(),
            template: route.template,
            product: route.product,
            probe_project: route.probe_project,
            region: region.to_owned(),
            project: project.map(str::to_owned),
        }
    }
}

pub(super) struct Entry {
    bearer: Zeroizing<[u8; 32]>,
    key: CacheKey,
    hit: Hit,
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub(crate) caller: super::CallerIdentity,
    pub(crate) sources: SourceSet,
    pub(crate) project: Option<String>,
}

fn with_state<T>(
    operation: &'static str,
    f: impl FnOnce(&mut State) -> T,
) -> Result<T, Box<Error>> {
    let refusal = || Box::new(operation::unsafe_guard_response(operation));
    exit::with_decision(|scope| {
        let mut state = scope.state.lock().map_err(|_| refusal())?;
        Ok(f(&mut state))
    })
    .unwrap_or_else(|| Err(refusal()))
}

pub(crate) fn lookup(
    operation: &'static str,
    key: &CacheKey,
    bearer: &[u8; 32],
) -> Result<Option<Hit>, Box<Error>> {
    with_state(operation, |state| {
        (!state.revoked)
            .then(|| {
                state
                    .cache
                    .iter()
                    .find(|entry| *entry.bearer == *bearer && entry.key == *key)
                    .map(|entry| entry.hit.clone())
            })
            .flatten()
    })
}

pub(crate) fn evict(operation: &'static str, bearer: &[u8; 32]) {
    with_state(operation, |state| {
        state.cache.retain(|entry| *entry.bearer != *bearer);
    })
    .ok();
}

pub(crate) fn known(operation: &'static str, key: &CacheKey) -> bool {
    with_state(operation, |state| {
        !state.revoked && state.cache.iter().any(|entry| entry.key == *key)
    })
    .unwrap_or(false)
}

pub(crate) fn store(
    operation: &'static str,
    key: CacheKey,
    bearer: Zeroizing<[u8; 32]>,
    hit: Hit,
) -> Result<(), Box<Error>> {
    let stored = with_state(operation, |state| {
        if state.revoked {
            return false;
        }
        if state.cache.len() >= LIMIT {
            state.cache.remove(0);
        }
        state.cache.push(Entry { bearer, key, hit });
        true
    })?;
    stored
        .then_some(())
        .ok_or_else(|| Box::new(operation::unsafe_guard_response(operation)))
}
