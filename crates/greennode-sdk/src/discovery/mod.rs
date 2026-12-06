mod selection;

#[cfg(test)]
use crate::ErrorClass;
use crate::wire::product::guard::{CachedProof, CachedValue, Guarded, ReceiptClass, SourceSet};
#[cfg(test)]
use crate::wire::product::redirect::Classification;
use crate::wire::product::{
    DiscoveryDocument,
    evidence::Evidence,
    operation::{self, Output, RouteAuth},
    options::{Options, Pacing},
    redirect::Retry,
    sender::{BearerSource, Runtime, SentCredentials},
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Clock, Error, Project, RequestContext};
#[cfg(test)]
use http::Method;
use http::StatusCode;
use selection::{projects_operation, select, select_locked};
use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    task::Poll,
};
use tokio::sync::{Mutex, MutexGuard};

type Gated<'a> = Option<(&'a dyn crate::wire::product::decision::Gate, &'a SourceSet)>;

pub(crate) enum ProjectRead {
    Id,
    Metadata,
    GuardedMetadata,
    DecisionBootstrap,
}

pub(crate) struct ProjectMetadata {
    project: Project,
    proof: Guarded<()>,
}

impl ProjectMetadata {
    pub(crate) fn from_selection(
        (project, proof): (Project, Option<Guarded<()>>),
    ) -> Result<Self, Box<Error>> {
        let proof =
            proof.ok_or_else(|| Box::new(operation::unsafe_guard_response(LIST_PROJECTS)))?;
        Ok(Self { project, proof })
    }

    #[allow(
        dead_code,
        reason = "Endpoint tag requests adopt declared sources separately"
    )]
    pub(crate) fn sources(&self) -> Result<&SourceSet, Box<Error>> {
        self.proof.sources()
    }
}

impl std::ops::Deref for ProjectMetadata {
    type Target = Project;

    fn deref(&self) -> &Self::Target {
        &self.project
    }
}

pub(crate) trait InventoryLimits: Send {
    fn reserve(&mut self) -> Result<(), Box<Error>>;
    fn check_bytes(&self, bytes: usize) -> Result<(), Box<Error>>;
    fn account(&mut self, rows: usize, bytes: usize) -> Result<(), Box<Error>>;
    fn pacing(&self) -> &Pacing;
}

#[derive(Default)]
pub(crate) struct Discovery {
    selected: Mutex<Option<Project>>,
    published: std::sync::RwLock<Option<std::sync::Arc<str>>>,
    proof: std::sync::RwLock<Option<CachedValue<std::sync::Arc<str>>>>,
    configured: bool,
    #[cfg(test)]
    before_publish: Option<Box<dyn Fn() + Send + Sync>>,
}

pub(crate) fn leads_with_session_project(discovery: Option<&Discovery>, path: &[&str]) -> bool {
    path.first().is_some_and(|first| {
        discovery.is_some_and(|discovery| {
            discovery
                .published
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_deref()
                .is_some_and(|project| project == *first)
        })
    })
}

impl Discovery {
    pub(crate) fn project_snapshot(&self) -> Result<Option<std::sync::Arc<str>>, ()> {
        self.published
            .read()
            .map(|project| project.clone())
            .map_err(|_| ())
    }

    fn cached_proof(&self) -> Option<(std::sync::Arc<str>, CachedProof)> {
        let cache = self
            .proof
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (id, proof) = cache.as_ref()?.get();
        Some((id.clone(), proof.clone()))
    }

    pub(crate) fn project_sources(
        &self,
        evidence: &Evidence,
    ) -> Result<Option<SourceSet>, Box<Error>> {
        match self.cached_proof() {
            Some((_, proof)) => proof.sources(evidence).map(Some),
            None if self.configured => Ok(None),
            None => Err(Box::new(operation::unsafe_guard_response(LIST_PROJECTS))),
        }
    }

    pub(crate) fn project_guard(
        &self,
        inputs: &[&[u8]],
        url: &url::Url,
        body: &[u8],
        credentials: &SentCredentials,
        budget: &crate::wire::product::response::ScanBudget,
    ) -> Result<Option<(std::sync::Arc<str>, CachedProof)>, Box<Error>> {
        let Some((id, proof)) = self.cached_proof() else {
            return Ok(None);
        };
        let invalid = || Box::new(operation::unsafe_guard_response(LIST_PROJECTS));
        let mut found = false;
        for input in inputs {
            match contains_id(input, &id, budget) {
                Some(true) => {
                    found = true;
                    break;
                }
                Some(false) => {}
                None => return Err(invalid()),
            }
        }
        if !found {
            for (input, query) in [(Some(url.path()), false), (url.query(), true)] {
                let Some(input) = input else {
                    continue;
                };
                match decoded_url_contains(input.as_bytes(), &id, budget, query) {
                    Some(true) => {
                        found = true;
                        break;
                    }
                    Some(false) => {}
                    None => return Err(invalid()),
                }
            }
        }
        if !found {
            match json_contains(body, &id, budget) {
                Some(value) => found = value,
                None => return Err(invalid()),
            }
        }
        if found {
            if !budget.credit(proof.input_bytes()) {
                return Err(invalid());
            }
            proof.recheck_with(credentials, budget)?;
            return Ok(Some((id, proof)));
        }
        Ok(None)
    }

    pub(crate) fn new(project_id: Option<String>, region: &str) -> Self {
        let selected = project_id.filter(|id| !id.is_empty()).map(|id| Project {
            id,
            region: region.to_owned(),
            ..Default::default()
        });
        let configured = selected.is_some();
        Self {
            published: std::sync::RwLock::new(
                selected
                    .as_ref()
                    .map(|project| std::sync::Arc::from(project.id.as_str())),
            ),
            selected: Mutex::new(selected),
            proof: std::sync::RwLock::new(None),
            configured,
            #[cfg(test)]
            before_publish: None,
        }
    }

    async fn lock(
        &self,
        ctx: &RequestContext,
        clock: &dyn Clock,
    ) -> Result<MutexGuard<'_, Option<Project>>, Box<Error>> {
        if let Some(end) = ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        let mut lock = Box::pin(self.selected.lock());
        let mut ended = Box::pin(ctx.wait(clock));
        let state = std::future::poll_fn(|cx| {
            if let Poll::Ready(end) = ended.as_mut().poll(cx) {
                return Poll::Ready(Err(Box::new(end.into())));
            }
            lock.as_mut().poll(cx).map(Ok)
        })
        .await?;
        if let Some(end) = ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        Ok(state)
    }

    pub(crate) async fn project_id_context(
        &self,
        ctx: &RequestContext,
        clock: &dyn Clock,
    ) -> Result<Option<String>, Box<Error>> {
        let state = self.lock(ctx, clock).await?;
        Ok(self.cached_proof().map_or_else(
            || state.as_ref().map(|project| project.id.clone()),
            |(id, _)| Some(id.to_string()),
        ))
    }

    pub(crate) async fn require(
        &self,
        runtime: Runtime<'_>,
        base: &crate::endpoint::Base,
        source: &dyn BearerSource,
        region: &str,
        read: ProjectRead,
    ) -> Result<Project, Box<Error>> {
        self.require_with_evidence(runtime, base, source, region, read, &mut Evidence::new())
            .await
    }

    pub(crate) async fn require_with_evidence(
        &self,
        runtime: Runtime<'_>,
        base: &crate::endpoint::Base,
        source: &dyn BearerSource,
        region: &str,
        read: ProjectRead,
        evidence: &mut Evidence,
    ) -> Result<Project, Box<Error>> {
        self.require_with_limits(runtime, base, source, region, read, evidence, None)
            .await
            .map(|(project, _)| project)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "A project read uses the existing operation inputs and optional inventory limits"
    )]
    pub(crate) async fn require_with_limits(
        &self,
        runtime: Runtime<'_>,
        base: &crate::endpoint::Base,
        source: &dyn BearerSource,
        region: &str,
        read: ProjectRead,
        evidence: &mut Evidence,
        limits: Option<&mut dyn InventoryLimits>,
    ) -> Result<(Project, Option<Guarded<()>>), Box<Error>> {
        self.require_with_lock(runtime, base, source, region, read, evidence, limits, None)
            .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Project probes carry the same discovery inputs and lock"
    )]
    pub(crate) async fn require_with_lock(
        &self,
        runtime: Runtime<'_>,
        base: &crate::endpoint::Base,
        source: &dyn BearerSource,
        region: &str,
        read: ProjectRead,
        evidence: &mut Evidence,
        mut limits: Option<&mut dyn InventoryLimits>,
        lock: Gated<'_>,
    ) -> Result<(Project, Option<Guarded<()>>), Box<Error>> {
        let ctx = runtime.ctx.child_with_deadline(runtime.deadline);
        let clock = runtime.clock;
        let mut state = self.lock(&ctx, clock).await?;
        if let Some((_, proof)) = self.cached_proof() {
            proof.recheck(evidence)?;
        }
        if matches!(read, ProjectRead::Id)
            && let Some(project) = &*state
        {
            return Ok((project.clone(), None));
        }
        if let Some(limits) = limits.as_deref_mut() {
            limits.reserve()?;
        }
        let bootstrap = matches!(read, ProjectRead::DecisionBootstrap);
        let declared = matches!(read, ProjectRead::GuardedMetadata) || bootstrap;
        let need_proof = declared || (!self.configured && state.is_none());
        let canonical = declared || evidence.guards_reads();
        let guard_scope = evidence.guard_reads();
        let selection = read_projects_with_evidence(
            runtime,
            base,
            source,
            region,
            evidence,
            (limits, lock),
            (canonical, need_proof),
        )
        .await;
        drop(guard_scope);
        let (projects, metadata) = selection?;
        let selected = if lock.is_some() {
            let configured_or_bound = if bootstrap && !self.configured {
                None
            } else {
                state.as_ref()
            };
            select_locked(projects, configured_or_bound)?
        } else {
            select(projects, region, state.as_ref())?
        };
        if evidence.id_reflects(&selected.id) {
            return Err(invalid_response(StatusCode::OK));
        }
        #[cfg(test)]
        if let Some(hook) = &self.before_publish {
            hook();
        }
        if let Some(end) = ctx.check(clock) {
            return Err(Box::new(end.into()));
        }
        if !self.configured && (state.is_none() || bootstrap) {
            let proof = metadata
                .as_ref()
                .ok_or_else(|| Box::new(operation::unsafe_guard_response(LIST_PROJECTS)))?
                .clone()
                .into_cached_proof()?;
            *self
                .proof
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(CachedValue::new(
                std::sync::Arc::from(selected.id.as_str()),
                proof,
            ));
        }
        *self
            .published
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(std::sync::Arc::from(selected.id.as_str()));
        *state = Some(selected.clone());
        Ok((selected, declared.then_some(metadata).flatten()))
    }
}

pub(crate) async fn read_projects(
    runtime: Runtime<'_>,
    base: &crate::endpoint::Base,
    source: &dyn BearerSource,
    region: &str,
) -> Result<Vec<Project>, Box<Error>> {
    read_projects_with_evidence(
        runtime,
        base,
        source,
        region,
        &mut Evidence::new(),
        (None, None),
        (false, false),
    )
    .await
    .map(|(projects, _)| projects)
}

async fn read_projects_with_evidence(
    runtime: Runtime<'_>,
    base: &crate::endpoint::Base,
    source: &dyn BearerSource,
    region: &str,
    evidence: &mut Evidence,
    (limits, lock): (Option<&mut dyn InventoryLimits>, Gated<'_>),
    (canonical, declared): (bool, bool),
) -> Result<(Vec<Project>, Option<Guarded<()>>), Box<Error>> {
    let mut op = projects_operation();
    if lock.is_some() {
        op.retry = Retry::Once;
        op.no_redirect = true;
        op.report_redirect = true;
    }
    let ctx = runtime.ctx;
    let clock = runtime.clock;
    let pacing = limits.as_deref().map(InventoryLimits::pacing);
    let empty = SourceSet::default();
    let (gate, sources) = lock.map_or((None, &empty), |(gate, sources)| (Some(gate), sources));
    let options = Options {
        pacing,
        project_discovery: true,
        response_guard: pacing.map(|_| guard_estimate_project_response as _),
        ..Options::with_sources(sources)
    };
    let options = gate.map_or(options, |gate| gate.options(options));
    let reply = operation::execute_raw(
        runtime,
        base,
        &op,
        &options,
        &[],
        &[],
        RouteAuth::Bearer(source),
        bytes::Bytes::new(),
        evidence,
    )
    .await
    .map_err(|failure| {
        Box::new(
            failure
                .into_parts()
                .0
                .screen_diagnostic_fallback(|text| evidence.text_reflects(text)),
        )
    })?;
    let status = reply.status;
    let document = DiscoveryDocument::decode_response(&op, &reply)
        .map_err(|error| crate::wire::product::decision::mark_probe(gate.map(|_| &reply), error))
        .map_err(|error| Box::new(evidence.screen_error(*error)))?;
    let result = (|| {
        if let Some(limits) = limits.as_deref() {
            if let Some(end) = ctx.check(clock) {
                return Err(Box::new(end.into()));
            }
            limits.check_bytes(document.raw_len)?;
        }
        let raw = document.raw.ok_or_else(|| invalid_response(status))?;
        if canonical
            && crate::wire::strict_json::FieldNames::Canonical
                .has_case_variant(raw.get().as_bytes(), &Inventory::SCHEMA)
        {
            return Err(Box::new(
                operation::unsafe_guard_response(LIST_PROJECTS).with_http_status(status),
            ));
        }
        crate::wire::strict_json::validate_shape(
            raw.get().as_bytes(),
            &Inventory::SCHEMA,
            raw.get().len(),
        )
        .map_err(|_| invalid_response(status))?;
        let inventory: Inventory =
            serde_json::from_str(raw.get()).map_err(|_| invalid_response(status))?;
        let mut ids = HashSet::new();
        let mut projects = inventory
            .projects
            .ok_or_else(|| invalid_response(StatusCode::OK))?;
        if inventory.extra.keys().any(|key| {
            matches!(
                key.as_str(),
                "page"
                    | "pageSize"
                    | "paging"
                    | "pagination"
                    | "totalPage"
                    | "totalPages"
                    | "next"
                    | "nextPage"
                    | "isNext"
                    | "hasMore"
                    | "continuationToken"
            )
        }) || projects.iter().any(|project| {
            project.id.is_empty()
                || (gate.is_some() && project.id.trim().is_empty())
                || !ids.insert(&project.id)
        }) {
            return Err(invalid_response(StatusCode::OK));
        }
        #[cfg(any(test, feature = "test-support"))]
        let projection = projects.clone();
        let metadata = if declared || evidence.guards_reads() {
            let receipt = reply
                .clean_receipt()
                .ok_or_else(|| invalid_response(status))?;
            let proof = receipt
                .guard_source(&projects, ReceiptClass::Ordinary, evidence)?
                .try_map(evidence, |_| Ok(()))?;
            declared.then_some(proof)
        } else {
            None
        };
        let rows = projects.len();
        projects.retain_mut(|project| {
            if project.region.is_empty() {
                project.region = region.to_owned();
            }
            project.region == region
        });
        let credentials = &document.credentials;
        if (!projects.is_empty() && credentials.reflects(region.as_bytes()))
            || projects
                .iter()
                .any(|project| credentials.integer_output_reflects(project.user_id))
        {
            return Err(invalid_response(StatusCode::OK));
        }
        if let Some(limits) = limits {
            limits.account(rows, document.raw_len)?;
        }
        #[cfg(any(test, feature = "test-support"))]
        reply.record_projection(&projection);
        Ok((projects, metadata))
    })();
    #[cfg(any(test, feature = "test-support"))]
    if result.is_err() {
        reply.discard_flow();
    }
    result
}

fn decoded_url_contains(
    input: &[u8],
    id: &str,
    budget: &crate::wire::product::response::ScanBudget,
    query: bool,
) -> Option<bool> {
    if input.len() < id.len() {
        return Some(false);
    }
    if !budget.charge(input.len().saturating_mul(2)) {
        return None;
    }
    let plus = query && input.contains(&b'+');
    if !input.contains(&b'%') && !plus {
        return Some(false);
    }
    if !budget.charge(input.len().saturating_mul(3)) {
        return None;
    }
    let form = plus.then(|| {
        let mut bytes = zeroize::Zeroizing::new(input.to_vec());
        for byte in bytes.iter_mut() {
            if *byte == b'+' {
                *byte = b' ';
            }
        }
        bytes
    });
    let prepared = form.as_deref().map_or(input, |bytes| bytes.as_slice());
    match crate::wire::product::response::percent_decode(prepared) {
        Some(decoded) => contains_id(&decoded, id, budget),
        None if plus => contains_id(prepared, id, budget),
        None => Some(false),
    }
}

fn json_contains(
    body: &[u8],
    id: &str,
    budget: &crate::wire::product::response::ScanBudget,
) -> Option<bool> {
    use crate::wire::product::response::Screen;
    if body.len() < id.len() {
        return Some(false);
    }
    if !budget.charge(body.len()) {
        return None;
    }
    if !body.contains(&b'\\') {
        return Some(false);
    }
    if !budget.charge(body.len().saturating_mul(2)) {
        return None;
    }
    let raw = match serde_json::from_slice::<&serde_json::value::RawValue>(body) {
        Ok(raw) => raw,
        Err(_) => return Some(false),
    };
    let result = crate::wire::product::evidence::screen_tokens(
        raw.get().as_bytes(),
        false,
        128,
        |_| false,
        &|units| budget.charge(units),
        &|text, _, _| match contains_id(text.as_bytes(), id, budget) {
            Some(true) => Screen::Reflected,
            Some(false) => Screen::Clean,
            None => Screen::Indeterminate,
        },
    );
    if result.is_clean() {
        Some(false)
    } else if matches!(result, Screen::Indeterminate) {
        None
    } else {
        Some(true)
    }
}

fn contains_id(
    mut input: &[u8],
    id: &str,
    budget: &crate::wire::product::response::ScanBudget,
) -> Option<bool> {
    if input.len() < id.len() {
        return budget.charge(input.len()).then_some(false);
    }
    while !input.is_empty() {
        let (valid, skip) = match std::str::from_utf8(input) {
            Ok(_) => (input.len(), 0),
            Err(error) => (
                error.valid_up_to(),
                error
                    .error_len()
                    .unwrap_or(input.len() - error.valid_up_to()),
            ),
        };
        if !budget.charge(
            valid
                .saturating_add(skip)
                .saturating_add(id.len())
                .saturating_mul(4),
        ) {
            return None;
        }
        if std::str::from_utf8(&input[..valid]).ok()?.contains(id) {
            return Some(true);
        }
        input = &input[valid + skip..];
    }
    Some(false)
}

pub(crate) const LIST_PROJECTS: &str = "project.ListProjects";

fn invalid_response(status: StatusCode) -> Box<Error> {
    crate::wire::product::response::project_discovery_error(LIST_PROJECTS, status)
}

#[derive(Default, serde::Deserialize)]
struct Inventory {
    projects: Option<Vec<Project>>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

const fn any_field(name: &'static str) -> ShapeField<'static> {
    ShapeField {
        name,
        shape: Shape::Any,
    }
}

impl Inventory {
    const SCHEMA: Shape<'static> = Shape::Object(&[ShapeField {
        name: "projects",
        shape: Shape::Array(&Shape::Object(&[
            any_field("projectId"),
            any_field("name"),
            any_field("region"),
            any_field("status"),
            any_field("isDefault"),
            any_field("userId"),
        ])),
    }]);
}

#[cfg(test)]
mod tests;

fn guard_estimate_project_response(
    _: &'static str,
    status: StatusCode,
    body: &[u8],
    known: &SentCredentials,
    sent: &SentCredentials,
    screen: crate::wire::product::response::Screen,
    budget: &crate::wire::product::response::ScanBudget,
) -> Option<Box<Error>> {
    (!screen.is_clean()
        || crate::wire::product::screened_discovery_stream(body, known, sent, true, budget)
            .is_none())
    .then(|| invalid_response(status))
}
