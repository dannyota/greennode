use super::evidence::Evidence;
use super::guard::{Guarded, SourceSet};
use super::response::{BodyMatcher, Screen};
use super::sender::Response;
use crate::Error;
use http::{Method, StatusCode};
use std::sync::Arc;
use url::Url;
use zeroize::Zeroizing;

mod accessors;
mod classified;
pub(super) use classified::NoResponseProof;
mod shapes;
use shapes::{database_absence_matches, glb_absence_matches, message_id_matches};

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
            Self::NotFound => Evidence::screen_not_found_with(matcher, body, body),
            Self::Json => Evidence::screen_peer_with(matcher, body, body, true),
            Self::Opaque => matcher.scan(body, false),
            Self::Stream(accepted) => {
                Evidence::screen_discovery_with(matcher, body, body, accepted)
            }
        }
    }
}

struct RequestDescriptor {
    operation: &'static str,
    method: Method,
    route: &'static str,
    #[cfg(any(test, feature = "test-support"))]
    flow_producer: std::sync::OnceLock<Arc<super::exit::flow::Producer>>,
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
    #[cfg(any(test, feature = "test-support"))]
    flow_classified: bool,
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
}

impl RequestIdentity {
    #[cfg(test)]
    pub(super) fn target_owner(&self) -> std::sync::Weak<Zeroizing<String>> {
        Arc::downgrade(&self.target)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn flow_producer(
        &self,
    ) -> Option<&Arc<super::exit::flow::Producer>> {
        self.descriptor.flow_producer.get()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn record_projection(&self, body: Zeroizing<Vec<u8>>) {
        let producer = self
            .descriptor
            .flow_producer
            .get_or_init(|| Arc::new(super::exit::flow::Producer::new(self.operation())));
        producer.decoded(&body);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn start_flow(&mut self, classified: bool) {
        self.flow_classified = classified;
        if !classified && let Some(producer) = super::exit::flow::Producer::begin(self.operation())
        {
            let _ = self.descriptor.flow_producer.set(producer);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn record_cached_flow(&self) {
        if let Some(producer) = self.flow_producer() {
            producer.register_cached();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn is_classified_source(&self) -> bool {
        self.flow_classified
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

    pub(in crate::wire::product) fn matches_target(
        &self,
        operation: &str,
        method: &str,
        route: &str,
        target: &Url,
    ) -> bool {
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
                #[cfg(any(test, feature = "test-support"))]
                flow_producer: std::sync::OnceLock::new(),
            }),
            target: Arc::new(Zeroizing::new(requested.as_str().to_owned())),
            path: path
                .iter()
                .map(|segment| Zeroizing::new((*segment).to_owned()))
                .collect(),
            session_project,
            direct: requested.as_str() == answered.as_str(),
            classified_mode,
            #[cfg(any(test, feature = "test-support"))]
            flow_classified: false,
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
    proof: Option<ClassifiedSource>,
}

impl crate::error::ReceiptDetail for CleanAbsence {
    fn covers_declared_status(&self, status: Option<u16>) -> bool {
        self.proof
            .as_ref()
            .is_some_and(|source| source.covers(status))
    }
}

pub(super) struct AbsenceWitness(Arc<RequestDescriptor>);

crate::error::debug_record!(AbsenceWitness unit);

enum AbsenceLayer<'a> {
    Witness(&'a Arc<RequestDescriptor>),
    Receipt(&'a CleanAbsence),
}

fn absence_layer(
    error: &Error,
) -> Result<Option<AbsenceLayer<'_>>, crate::error::terminal::Refused> {
    Ok(error
        .own_receipt_detail::<CleanAbsence>()?
        .map(AbsenceLayer::Receipt)
        .or_else(|| {
            error
                .own_detail::<AbsenceWitness>()
                .map(|witness| AbsenceLayer::Witness(&witness.0))
        }))
}

#[derive(Clone)]
pub(crate) struct ClassifiedSource {
    request: RequestIdentity,
    status: StatusCode,
    proof: Guarded<()>,
    failure_rule: Option<super::options::FailureRule>,
    message_id_absence: bool,
    empty_absence: bool,
    database_absence: bool,
    glb_absence: bool,
}

impl ClassifiedSource {
    fn same_request(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.request.descriptor, &other.request.descriptor)
    }

    pub(super) fn declared_for(&self, status: StatusCode) -> bool {
        self.status == status && self.failure_rule.is_some_and(|rule| rule.permits(status))
    }

    fn covers(&self, status: Option<u16>) -> bool {
        status
            .and_then(|status| StatusCode::from_u16(status).ok())
            .is_some_and(|status| self.declared_for(status))
            && self.proof.sources().is_ok()
    }

    fn decides(&self, target: AbsenceRoute, ids: &[&str]) -> bool {
        is_not_found_status(self.status) && self.request.decides(target, ids)
    }

    pub(super) fn new(
        request: RequestIdentity,
        status: StatusCode,
        proof: Guarded<()>,
        body: &[u8],
        content_type: &str,
        failure_rule: Option<super::options::FailureRule>,
    ) -> Self {
        let message_id_absence = request
            .path
            .last()
            .is_some_and(|id| message_id_matches(body, id));
        Self {
            request,
            status,
            proof,
            failure_rule,
            message_id_absence,
            empty_absence: body.is_empty() && content_type.is_empty(),
            database_absence: database_absence_matches(body, content_type),
            glb_absence: glb_absence_matches(body, content_type),
        }
    }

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

struct ClassifiedStatusProof(ClassifiedSource);

impl crate::error::ReceiptDetail for ClassifiedStatusProof {
    fn covers_declared_status(&self, status: Option<u16>) -> bool {
        self.0.covers(status)
    }
}

pub(crate) fn envelope_reports_not_found(code: Option<&str>) -> bool {
    code.and_then(|code| code.parse::<u64>().ok()) == Some(404)
}

pub(super) fn is_not_found_status(status: StatusCode) -> bool {
    status == StatusCode::NOT_FOUND
}

struct BadRequestAbsence(Guarded<()>);

impl crate::error::ReceiptDetail for BadRequestAbsence {}

fn matches_message_id(message: &str, prefix: &str, suffix: &str, id: &str) -> bool {
    let id_end = prefix.len() + id.len();
    message.len() == id_end + suffix.len()
        && super::options::PathIds::Strict.allows(id)
        && message.get(prefix.len()..id_end) == Some(id)
        && message
            .get(..prefix.len())
            .is_some_and(|head| crate::go_text::go_equal_fold(head, prefix))
        && message
            .get(id_end..)
            .is_some_and(|tail| crate::go_text::go_equal_fold(tail, suffix))
}

impl Response {
    pub(crate) fn clean_request(&self) -> Option<CleanRequest> {
        self.clean_request_with(self.reflection)
    }

    pub(super) fn clean_request_with(
        &self,
        screen: super::response::Screen,
    ) -> Option<CleanRequest> {
        if self.terminal_guard_redirect || !self.approval_current() || !self.work.charge(0) {
            return None;
        }
        screen.clean()?;
        self.request.as_ref()?.direct()
    }

    pub(crate) fn with_bad_request_absence(
        &self,
        target: AbsenceRoute,
        phrase: (&str, &str),
        id: &str,
        error: Error,
    ) -> Error {
        if self.status == StatusCode::BAD_REQUEST
            && self.clean_request().is_some()
            && self
                .request
                .as_ref()
                .is_some_and(|request| request.decides(target, &[id]))
            && let Some(receipt) = self.clean_receipt()
            && super::response::complete_error_message_matches(
                receipt.body(),
                &self.credentials,
                |message| matches_message_id(message, phrase.0, phrase.1, id),
            )
        {
            return match receipt.classified() {
                Ok(proof) => error.with_receipt_detail(BadRequestAbsence(proof)),
                Err(refusal) => refusal.with_cause(error.without_authorizing_receipts()),
            };
        }
        error
    }

    pub(crate) fn clean_absence(&self) -> Result<Option<CleanAbsence>, Box<Error>> {
        if !is_not_found_status(self.status) {
            return Ok(None);
        }
        let Some(witness) = self.clean_request().map(|request| request.0) else {
            return Ok(None);
        };
        let proof = self.not_found_source().transpose()?;
        Ok(Some(CleanAbsence { witness, proof }))
    }

    pub(crate) fn with_absence(&self, error: Error) -> Error {
        let error = match self.clean_absence() {
            Ok(absence) => error.with_clean_absence(absence),
            Err(refusal) => refusal.with_cause(error.without_authorizing_receipts()),
        };
        self.with_terminal_guard_redirect(error)
    }
}

impl Error {
    pub(crate) fn classify_bad_request_absence(
        self,
        resource: &str,
        id: &str,
        evidence: &Evidence,
    ) -> Self {
        match self.receipt_detail::<BadRequestAbsence>() {
            Ok(Some(_)) => {}
            Ok(None) => return self,
            Err(_) => return self.into_terminal(),
        }
        let advice = self.api_error().and_then(|api| {
            let message = format!(
                "vngcloud: resource not found: {}: {resource} {id}: {api}",
                api.operation()
            );
            crate::RecoveryAdvice::screened(&[&message], |text| evidence.text_reflects(text))
        });
        let error = Error::new(crate::ErrorClass::NotFound).with_cause(self);
        match advice {
            Some(advice) => error.with_outer_detail(advice),
            None => error,
        }
    }

    pub(crate) fn retaining_response_mapping(self, original: Error) -> Self {
        match self.retaining_response_proof(&original) {
            Ok(mapped) => mapped,
            Err((_, mapped)) => (*mapped)
                .into_terminal()
                .with_cause(original.into_terminal()),
        }
    }

    pub(crate) fn retaining_response_chain(self, original: Error) -> Self {
        match self.retaining_response_proof(&original) {
            Ok(mapped) => mapped.with_cause(original),
            Err((_, mapped)) => (*mapped)
                .into_terminal()
                .with_cause(original.into_terminal()),
        }
    }

    pub(crate) fn retaining_response_proof(
        self,
        classified: &Error,
    ) -> Result<Self, (crate::error::terminal::Refused, Box<Self>)> {
        let attempt = |this: Self| -> Result<Self, (crate::error::terminal::Refused, Box<Self>)> {
            let absence = match classified.clean_absence_proof() {
                Ok(absence) => absence,
                Err(refusal) => return Err((refusal, Box::new(this))),
            };
            let declared = match classified.classified_source() {
                Ok(Some(source))
                    if classified
                        .api_error()
                        .is_some_and(crate::ApiError::is_provider_invalid_response) =>
                {
                    Some(source)
                }
                _ => None,
            };
            let remapped = this
                .retain_status_visibility(classified.api_error())
                .with_clean_absence(absence);
            let source = match classified.classified_source() {
                Ok(source) => source,
                Err(refusal) => return Err((refusal, Box::new(remapped))),
            };
            let remapped = match source {
                Some(source) if !is_not_found_status(source.status) => {
                    remapped.with_classified_source(source.clone())
                }
                _ => remapped,
            };
            let proof = match classified.receipt_detail::<NoResponseProof>() {
                Ok(proof) => proof,
                Err(refusal) => return Err((refusal, Box::new(remapped))),
            };
            let remapped = match proof {
                Some(proof) => remapped.with_receipt_detail(proof.clone()),
                None => remapped,
            };
            let remapped = classified::preserve_failure_markers(remapped, classified);
            if let Some(source) = declared
                && !remapped.holds_classified_source(source)
            {
                return Err((crate::error::terminal::Refused, Box::new(remapped)));
            }
            Ok(super::operation::TerminalGuardRedirect::preserve(
                remapped, classified,
            ))
        };
        attempt(self).map_err(|(refusal, mapped)| (refusal, Box::new((*mapped).into_terminal())))
    }

    fn holds_classified_source(&self, source: &ClassifiedSource) -> bool {
        matches!(self.classified_source(), Ok(Some(held)) if held.same_request(source))
    }

    pub(crate) fn clean_absence_proof(
        &self,
    ) -> Result<Option<CleanAbsence>, crate::error::terminal::Refused> {
        self.check_receipt_refusal()?;
        for error in self.chain() {
            if let Some(layer) = absence_layer(error)? {
                return Ok(Some(match layer {
                    AbsenceLayer::Receipt(absence) => absence.clone(),
                    AbsenceLayer::Witness(witness) => CleanAbsence {
                        witness: witness.clone(),
                        proof: None,
                    },
                }));
            }
        }
        Ok(None)
    }

    pub(crate) fn with_clean_absence(self, proof: Option<CleanAbsence>) -> Self {
        let Some(absence) = proof else {
            return self;
        };
        let declared = absence
            .proof
            .as_ref()
            .is_some_and(|source| source.declared_for(source.status));
        let refused = if declared {
            self.local_receipt_refusal()
        } else {
            self.receipt_refused()
        };
        if refused {
            return self.into_terminal();
        }
        let earlier = self.chain().find_map(|layer| {
            layer
                .unchecked_receipt_detail::<CleanAbsence>()
                .cloned()
                .or_else(|| {
                    layer
                        .own_detail::<AbsenceWitness>()
                        .map(|witness| CleanAbsence {
                            witness: witness.0.clone(),
                            proof: None,
                        })
                })
        });
        if earlier.is_some_and(|earlier| {
            Arc::ptr_eq(&earlier.witness, &absence.witness)
                && (earlier.proof.is_some() || absence.proof.is_none())
        }) {
            return self;
        }
        let witnessed = self.chain().any(|layer| {
            layer
                .own_detail::<AbsenceWitness>()
                .is_some_and(|witness| Arc::ptr_eq(&witness.0, &absence.witness))
        });
        let error = if witnessed {
            self
        } else {
            self.with_outer_detail(AbsenceWitness(absence.witness.clone()))
        };
        if absence.proof.is_some() {
            error.with_receipt_detail(absence)
        } else {
            error
        }
    }

    pub(crate) fn remove_absence(&mut self) {
        self.remove_receipt_details::<CleanAbsence>();
        self.remove_details::<AbsenceWitness>(|_| true);
    }

    pub(super) fn remove_classified_proofs(&mut self) {
        self.remove_absence();
        self.remove_receipt_details::<ClassifiedStatusProof>();
    }

    pub(super) fn with_classified_source(self, source: ClassifiedSource) -> Self {
        if is_not_found_status(source.status) {
            self.with_clean_absence(Some(CleanAbsence {
                witness: source.request.descriptor.clone(),
                proof: Some(source),
            }))
        } else {
            self.with_receipt_detail(ClassifiedStatusProof(source))
        }
    }

    pub(crate) fn without_response_sources(mut self) -> Self {
        self.remove_private_details();
        self
    }
}

pub(crate) fn proven_not_found(operation: &'static str, evidence: &Evidence) -> Error {
    let api = crate::ApiError::without_fallback(
        operation,
        Some(404),
        crate::error::SafeText::new("NotFound", &[]),
        crate::error::SafeText::new("resource not found", &[]),
        false,
    );
    evidence.screen_error(Error::new(crate::ErrorClass::NotFound).with_cause(Error::from_api(api)))
}

/// Reports whether a complete, credential-screened HTTP 404 answered this operation, method and route template.
pub fn confirms_absence(error: &Error, operation: &str, method: &str, route: &str) -> bool {
    error
        .chain()
        .filter_map(Error::own_detail::<AbsenceWitness>)
        .any(|witness| witness.0.matches(operation, method, route))
}

#[derive(Debug)]
struct UnscreenedNotFoundStatus;

impl crate::error::DetailValue for UnscreenedNotFoundStatus {}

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

#[cfg(test)]
mod route_shape_tests;
