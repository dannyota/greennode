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

#[derive(Clone)]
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
    descriptor: RequestDescriptor,
    target: Arc<Zeroizing<String>>,
    direct: bool,
    classified_mode: ClassifiedMode,
}

impl RequestIdentity {
    pub(super) fn operation(&self) -> &'static str {
        self.descriptor.operation
    }

    pub(super) fn direct(&self) -> Option<CleanRequest> {
        self.direct.then(|| CleanRequest(self.clone()))
    }

    pub(super) fn new(
        (operation, route): (&'static str, &'static str),
        method: &Method,
        requested: &Url,
        answered: &Url,
        classified_mode: ClassifiedMode,
    ) -> Self {
        Self {
            descriptor: RequestDescriptor {
                operation,
                method: method.clone(),
                route,
            },
            target: Arc::new(Zeroizing::new(requested.as_str().to_owned())),
            direct: requested.as_str() == answered.as_str(),
            classified_mode,
        }
    }
}

#[derive(Clone)]
pub(crate) struct CleanRequest(RequestIdentity);

crate::error::debug_record!(CleanRequest unit);

impl CleanRequest {
    pub(super) fn operation(&self) -> &'static str {
        self.0.operation()
    }

    pub(super) fn is_direct(&self) -> bool {
        self.0.direct
    }

    pub(crate) fn matches(&self, operation: &str, method: &str, route: &str) -> bool {
        self.is_direct() && self.0.descriptor.matches(operation, method, route)
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "classified consumers migrate under docs/design/sdk-sources.md"
        )
    )]
    pub(crate) fn matches_target(
        &self,
        operation: &str,
        method: &str,
        route: &str,
        target: &Url,
    ) -> bool {
        self.matches(operation, method, route) && self.0.target.as_str() == target.as_str()
    }

    pub(super) fn classified_mode(&self) -> ClassifiedMode {
        self.0.classified_mode
    }
}

#[derive(Clone)]
pub(crate) struct CleanAbsence {
    witness: RequestDescriptor,
    source: Option<ClassifiedSource>,
}

crate::error::debug_record!(CleanAbsence unit);

#[derive(Clone)]
pub(crate) struct ClassifiedSource {
    request: CleanRequest,
    status: StatusCode,
    proof: Guarded<()>,
}

impl ClassifiedSource {
    pub(super) fn new(request: CleanRequest, status: StatusCode, proof: Guarded<()>) -> Self {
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

    pub(crate) fn clean_absence(&self) -> Option<CleanAbsence> {
        if !is_not_found_status(self.status) {
            return None;
        }
        Some(CleanAbsence {
            witness: self.clean_request()?.0.descriptor,
            source: None,
        })
    }
}

impl Error {
    pub(crate) fn retaining_response_proof(self, classified: &Error) -> Self {
        let remapped = self
            .retain_status_visibility(classified.api_error())
            .with_clean_absence(classified.clean_absence_proof());
        match classified.internal_detail::<ServerStatusProof>() {
            Some(proof) => remapped.with_outer_detail(proof.clone()),
            None => remapped,
        }
    }

    pub(crate) fn clean_absence_proof(&self) -> Option<CleanAbsence> {
        let mut proofs = self
            .chain()
            .filter_map(|error| error.own_detail::<CleanAbsence>());
        let first = proofs.next()?;
        let proof = if first.source.is_some() {
            first
        } else {
            proofs.find(|proof| proof.source.is_some()).unwrap_or(first)
        };
        Some(proof.clone())
    }

    pub(crate) fn with_clean_absence(self, proof: Option<CleanAbsence>) -> Self {
        match proof {
            Some(proof) if proof.source.is_some() => self
                .with_outer_detail(CleanAbsence {
                    witness: proof.witness.clone(),
                    source: None,
                })
                .with_outer_detail(proof),
            Some(proof) => self.with_outer_detail(proof),
            None => self,
        }
    }

    pub(super) fn with_classified_source(self, source: ClassifiedSource) -> Self {
        if is_not_found_status(source.status) {
            self.with_clean_absence(Some(CleanAbsence {
                witness: source.request.0.descriptor.clone(),
                source: Some(source),
            }))
        } else {
            self.with_outer_detail(ServerStatusProof(source))
        }
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "classified consumers migrate under docs/design/sdk-sources.md"
        )
    )]
    pub(crate) fn classified_source(&self) -> Option<&ClassifiedSource> {
        self.chain().find_map(|error| {
            error
                .own_detail::<CleanAbsence>()
                .and_then(|proof| proof.source.as_ref())
                .or_else(|| {
                    error
                        .own_detail::<ServerStatusProof>()
                        .map(|proof| &proof.0)
                })
        })
    }

    pub(crate) fn without_response_sources(mut self) -> Self {
        self.remove_details::<CleanAbsence>(|proof| proof.source.is_some());
        self.remove_details::<ServerStatusProof>(|_| true);
        self
    }
}

/// Reports whether a complete, credential-screened HTTP 404 answered this operation, method and route template.
pub fn confirms_absence(error: &Error, operation: &str, method: &str, route: &str) -> bool {
    error
        .chain()
        .filter_map(|error| error.own_detail::<CleanAbsence>())
        .any(|proof| proof.witness.matches(operation, method, route))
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
