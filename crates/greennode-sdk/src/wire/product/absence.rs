use super::evidence::Evidence;
use super::guard::Guarded;
use super::response::{BodyMatcher, Screen};
use super::sender::Response;
use crate::Error;
use http::{Method, StatusCode};
use std::sync::Arc;
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(super) enum ClassifiedMode {
    NotFound,
    Json,
    Opaque,
    Stream(bool),
}

impl ClassifiedMode {
    pub(super) fn screen(self, matcher: &BodyMatcher<'_>, body: &[u8]) -> Screen {
        match self {
            Self::NotFound => Evidence::screen_not_found_with(matcher, body),
            Self::Json => Evidence::screen_peer_with(matcher, body, true),
            Self::Opaque => matcher.scan(body, false),
            Self::Stream(accepted) => Evidence::screen_discovery_with(matcher, body, accepted),
        }
    }
}

struct RequestDescriptor {
    operation: &'static str,
    method: Method,
    route: &'static str,
}

impl RequestDescriptor {
    fn matches(&self, operation: &str, method: &str, route: &str) -> bool {
        self.operation == operation && self.method.as_str() == method && self.route == route
    }
}

#[derive(Clone)]
pub(super) struct RequestIdentity {
    descriptor: Arc<RequestDescriptor>,
    target: Arc<Zeroizing<String>>,
    path: Arc<[Zeroizing<String>]>,
    session_project: bool,
    direct: bool,
    classified_mode: ClassifiedMode,
}

#[derive(Clone, Copy)]
pub(crate) struct AbsenceRoute {
    operation: &'static str,
    method: &'static str,
    route: &'static str,
    session_project: bool,
}

impl AbsenceRoute {
    pub(crate) const fn in_project(
        operation: &'static str,
        method: &'static str,
        route: &'static str,
    ) -> Self {
        Self {
            operation,
            method,
            route,
            session_project: true,
        }
    }

    pub(crate) const fn global(
        operation: &'static str,
        method: &'static str,
        route: &'static str,
    ) -> Self {
        Self {
            operation,
            method,
            route,
            session_project: false,
        }
    }

    fn resource_ids(self) -> Option<usize> {
        self.route
            .matches("{}")
            .count()
            .checked_sub(usize::from(self.session_project))
    }

    fn complete(self, ids: &[&str]) -> bool {
        let complete = self.resource_ids() == Some(ids.len());
        debug_assert!(
            complete,
            "absence target {} needs all its resource IDs",
            self.route
        );
        complete
    }
}

impl RequestIdentity {
    #[cfg(test)]
    pub(super) fn target_owner(&self) -> std::sync::Weak<Zeroizing<String>> {
        Arc::downgrade(&self.target)
    }

    pub(super) fn operation(&self) -> &'static str {
        self.descriptor.operation
    }

    pub(super) fn direct(&self) -> Option<CleanRequest> {
        self.direct.then(|| CleanRequest(self.descriptor.clone()))
    }

    pub(super) fn direct_identity(&self) -> Option<Self> {
        self.direct.then(|| self.clone())
    }

    pub(super) fn is_direct(&self) -> bool {
        self.direct
    }

    pub(super) fn classified_mode(&self) -> ClassifiedMode {
        self.classified_mode
    }

    fn matches_target(&self, operation: &str, method: &str, route: &str, target: &Url) -> bool {
        self.direct
            && self.descriptor.matches(operation, method, route)
            && self.target.as_str() == target.as_str()
    }

    pub(super) fn decides(&self, target: AbsenceRoute, ids: &[&str]) -> bool {
        let skip = usize::from(target.session_project);
        self.direct
            && self
                .descriptor
                .matches(target.operation, target.method, target.route)
            && (!target.session_project || self.session_project)
            && target.resource_ids() == Some(ids.len())
            && self.path.len() == ids.len() + skip
            && self
                .path
                .iter()
                .skip(skip)
                .map(|sent| sent.as_str())
                .eq(ids.iter().copied())
    }

    pub(super) fn new(
        (operation, route): (&'static str, &'static str),
        method: &Method,
        (requested, path, session_project): (&Url, &[&str], bool),
        answered: &Url,
        classified_mode: ClassifiedMode,
    ) -> Self {
        Self {
            descriptor: Arc::new(RequestDescriptor {
                operation,
                method: method.clone(),
                route,
            }),
            target: Arc::new(Zeroizing::new(requested.as_str().to_owned())),
            path: path
                .iter()
                .map(|segment| Zeroizing::new((*segment).to_owned()))
                .collect(),
            session_project,
            direct: requested.as_str() == answered.as_str(),
            classified_mode,
        }
    }
}

#[derive(Clone)]
pub(crate) struct CleanRequest(Arc<RequestDescriptor>);

crate::error::debug_record!(CleanRequest unit);

impl CleanRequest {
    pub(crate) fn matches(&self, operation: &str, method: &str, route: &str) -> bool {
        self.0.matches(operation, method, route)
    }
}

#[derive(Clone)]
pub(crate) struct CleanAbsence {
    witness: Arc<RequestDescriptor>,
    proof: Option<AbsenceReceipt>,
}

#[derive(Clone)]
enum AbsenceReceipt {
    Legacy(super::exit::RetainedReceipt),
    Classified(ClassifiedSource),
}

crate::error::debug_record!(CleanAbsence unit);

#[derive(Clone)]
pub(crate) struct ClassifiedSource {
    request: RequestIdentity,
    status: StatusCode,
    proof: Guarded<()>,
}

impl ClassifiedSource {
    fn decides(&self, target: AbsenceRoute, ids: &[&str]) -> bool {
        is_not_found_status(self.status) && self.request.decides(target, ids)
    }

    pub(super) fn new(request: RequestIdentity, status: StatusCode, proof: Guarded<()>) -> Self {
        Self {
            request,
            status,
            proof,
        }
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "classified consumers migrate under docs/design/sdk-sources.md"
        )
    )]
    pub(crate) fn for_target(
        &self,
        status: StatusCode,
        operation: &str,
        method: &str,
        route: &str,
        target: &Url,
    ) -> Option<&Guarded<()>> {
        (self.status == status
            && self
                .request
                .matches_target(operation, method, route, target))
        .then_some(&self.proof)
    }
}

#[derive(Clone)]
struct ServerStatusProof(ClassifiedSource);

crate::error::debug_record!(ServerStatusProof unit);

pub(super) fn is_not_found_status(status: StatusCode) -> bool {
    status == StatusCode::NOT_FOUND
}

impl Response {
    pub(crate) fn clean_request(&self) -> Option<CleanRequest> {
        if !self.approval_current() || !self.work.charge(0) {
            return None;
        }
        self.reflection.clean()?;
        self.request.as_ref()?.direct()
    }

    pub(crate) fn clean_absence(&self) -> Result<Option<CleanAbsence>, Box<Error>> {
        if !is_not_found_status(self.status) {
            return Ok(None);
        }
        let Some(witness) = self.clean_request().map(|request| request.0) else {
            return Ok(None);
        };
        let proof = match &self.pending_absence {
            Some(pending) => Some(AbsenceReceipt::Legacy(pending.clone())),
            None => self
                .not_found_source()
                .transpose()?
                .map(AbsenceReceipt::Classified),
        };
        Ok(Some(CleanAbsence { witness, proof }))
    }

    pub(crate) fn with_absence(&self, error: Error) -> Error {
        match self.clean_absence() {
            Ok(absence) => error.with_clean_absence(absence),
            Err(refusal) => refusal.with_cause(error),
        }
    }
}

impl Error {
    pub(crate) fn retaining_response_proof(self, classified: &Error) -> Self {
        let remapped = self
            .retain_status_visibility(classified.api_error())
            .with_clean_absence(classified.clean_absence_proof());
        match classified.classified_source() {
            Some(source) if !is_not_found_status(source.status) => {
                remapped.with_classified_source(source.clone())
            }
            _ => remapped,
        }
    }

    pub(crate) fn clean_absence_proof(&self) -> Option<CleanAbsence> {
        self.internal_detail::<CleanAbsence>().cloned()
    }

    pub(crate) fn with_clean_absence(self, proof: Option<CleanAbsence>) -> Self {
        match proof {
            Some(proof)
                if !self
                    .internal_detail::<CleanAbsence>()
                    .is_some_and(|earlier| {
                        Arc::ptr_eq(&earlier.witness, &proof.witness)
                            && (matches!(earlier.proof, Some(AbsenceReceipt::Classified(_)))
                                || match &proof.proof {
                                    None => true,
                                    Some(AbsenceReceipt::Legacy(_)) => earlier.proof.is_some(),
                                    Some(AbsenceReceipt::Classified(_)) => false,
                                })
                    }) =>
            {
                self.with_outer_detail(proof)
            }
            _ => self,
        }
    }

    pub(super) fn with_classified_source(self, source: ClassifiedSource) -> Self {
        if is_not_found_status(source.status) {
            self.with_clean_absence(Some(CleanAbsence {
                witness: source.request.descriptor.clone(),
                proof: Some(AbsenceReceipt::Classified(source)),
            }))
        } else {
            self.with_private_detail(ServerStatusProof(source))
        }
    }

    pub(crate) fn classified_source(&self) -> Option<&ClassifiedSource> {
        for error in self.chain() {
            if let Some(absence) = error.own_detail::<CleanAbsence>() {
                return match &absence.proof {
                    Some(AbsenceReceipt::Classified(source)) => Some(source),
                    _ => None,
                };
            }
            if let Some(proof) = error.own_detail::<ServerStatusProof>() {
                return Some(&proof.0);
            }
        }
        None
    }

    pub(crate) fn without_response_sources(mut self) -> Self {
        self.update_details::<CleanAbsence>(|absence| absence.proof = None);
        self.remove_private_details();
        self
    }
}

impl AbsenceReceipt {
    fn decides(&self, target: AbsenceRoute, ids: &[&str]) -> bool {
        match self {
            Self::Classified(source) => source.decides(target, ids),
            Self::Legacy(pending) => pending
                .request()
                .is_some_and(|request| request.decides(target, ids)),
        }
    }
}

impl super::evidence::Evidence {
    pub(crate) fn use_absence(
        &mut self,
        error: &Error,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<bool, Box<Error>> {
        if !target.complete(ids) {
            return Ok(false);
        }
        let Some(proof) = error
            .chain()
            .filter_map(Error::own_detail::<CleanAbsence>)
            .filter(|absence| {
                absence
                    .witness
                    .matches(target.operation, target.method, target.route)
            })
            .find_map(|absence| {
                absence
                    .proof
                    .as_ref()
                    .filter(|proof| proof.decides(target, ids))
            })
        else {
            return Ok(false);
        };
        match proof {
            AbsenceReceipt::Classified(source) => source.proof.retain_classified(self)?,
            AbsenceReceipt::Legacy(pending) => Guarded::<()>::retain_receipt(pending, self)?,
        }
        Ok(true)
    }

    pub(crate) fn use_answer(
        &mut self,
        answer: &Guarded<()>,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<bool, Box<Error>> {
        if !target.complete(ids) || !answer.answers(target, ids) {
            return Ok(false);
        }
        answer.retain_carried(self)?;
        Ok(true)
    }
}

fn matching_absence<'a>(
    error: &'a Error,
    operation: &str,
    method: &str,
    route: &str,
) -> Option<&'a CleanAbsence> {
    error
        .chain()
        .filter_map(Error::own_detail::<CleanAbsence>)
        .find(|proof| proof.witness.matches(operation, method, route))
}

/// Reports whether a complete, credential-screened HTTP 404 answered this operation, method and route template.
pub fn confirms_absence(error: &Error, operation: &str, method: &str, route: &str) -> bool {
    matching_absence(error, operation, method, route).is_some()
}

#[derive(Debug)]
struct UnscreenedNotFoundStatus;

pub(super) fn keep_unscreened_status(error: Error, status: Option<StatusCode>) -> Error {
    if status == Some(StatusCode::NOT_FOUND) {
        error.with_outer_detail(UnscreenedNotFoundStatus)
    } else {
        error
    }
}

pub(crate) fn keep_not_found_diagnostic(
    error: Error,
    original: &Error,
    evidence: &super::evidence::Evidence,
) -> Error {
    let visible = original
        .detail::<crate::HttpStatus>()
        .is_some_and(|status| status.as_u16() == StatusCode::NOT_FOUND.as_u16())
        || original.api_error().and_then(crate::ApiError::status)
            == Some(StatusCode::NOT_FOUND.as_u16());
    if visible && !evidence.text_reflects(StatusCode::NOT_FOUND.as_str()) {
        error.with_http_status(StatusCode::NOT_FOUND)
    } else {
        error.with_observed_http_status(StatusCode::NOT_FOUND)
    }
}

pub(crate) fn is_not_found_diagnostic(error: &Error) -> bool {
    error
        .internal_detail::<UnscreenedNotFoundStatus>()
        .is_some()
        || error.http_status() == Some(StatusCode::NOT_FOUND)
        || error.api_error().and_then(crate::ApiError::observed_status) == Some(404)
}
