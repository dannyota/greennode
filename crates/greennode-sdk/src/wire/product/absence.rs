use super::evidence::Evidence;
use super::guard::{Guarded, SourceSet};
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
    #[cfg(any(test, feature = "test-support"))]
    flow_producer: std::sync::OnceLock<Arc<super::exit::flow::Producer>>,
    #[cfg(any(test, feature = "test-support"))]
    flow_shape: std::sync::OnceLock<&'static crate::wire::strict_json::Shape<'static>>,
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

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn flow_producer(
        &self,
    ) -> Option<&Arc<super::exit::flow::Producer>> {
        self.descriptor.flow_producer.get()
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
    pub(in crate::wire::product) fn record_flow(
        &self,
        body: &[u8],
        shape: &'static crate::wire::strict_json::Shape<'static>,
    ) {
        let _ = self.descriptor.flow_shape.set(shape);
        if let Some(producer) = self.flow_producer() {
            self.record_producer(producer, body, shape);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) fn record_cached_flow(&self, body: &[u8]) {
        let producer = self
            .descriptor
            .flow_producer
            .get_or_init(|| Arc::new(super::exit::flow::Producer::new(self.operation())));
        let shape = self
            .descriptor
            .flow_shape
            .get()
            .copied()
            .unwrap_or(&crate::wire::strict_json::Shape::Any);
        self.record_producer(producer, body, shape);
        producer.register_cached();
    }

    #[cfg(any(test, feature = "test-support"))]
    fn record_producer(
        &self,
        producer: &Arc<super::exit::flow::Producer>,
        body: &[u8],
        shape: &crate::wire::strict_json::Shape<'static>,
    ) {
        producer.decoded(
            body,
            shape,
            matches!(self.classified_mode, ClassifiedMode::Stream(_)),
        );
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
                #[cfg(any(test, feature = "test-support"))]
                flow_producer: std::sync::OnceLock::new(),
                #[cfg(any(test, feature = "test-support"))]
                flow_shape: std::sync::OnceLock::new(),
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
    proof: Option<AbsenceReceipt>,
}

#[derive(Clone)]
enum AbsenceReceipt {
    Legacy(super::exit::RetainedReceipt),
    Classified(ClassifiedSource),
}

impl crate::error::ReceiptDetail for CleanAbsence {}

pub(super) struct AbsenceWitness(Arc<RequestDescriptor>);

crate::error::debug_record!(AbsenceWitness unit);

enum AbsenceLayer<'a> {
    Witness(&'a Arc<RequestDescriptor>),
    Receipt(&'a CleanAbsence),
}

fn absence_layer(error: &Error) -> Option<AbsenceLayer<'_>> {
    error
        .own_receipt_detail::<CleanAbsence>()
        .map(AbsenceLayer::Receipt)
        .or_else(|| {
            error
                .own_detail::<AbsenceWitness>()
                .map(|witness| AbsenceLayer::Witness(&witness.0))
        })
}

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

struct ServerStatusProof(ClassifiedSource);

impl crate::error::ReceiptDetail for ServerStatusProof {}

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
        if self.terminal_guard_redirect || !self.approval_current() || !self.work.charge(0) {
            return None;
        }
        self.reflection.clean()?;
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
            return match receipt.guard(()) {
                Ok(proof) => error.with_receipt_detail(BadRequestAbsence(proof)),
                Err(refusal) => refusal.with_cause(error),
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
        let error = match self.clean_absence() {
            Ok(absence) => error.with_clean_absence(absence),
            Err(refusal) => refusal.with_cause(error),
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
        if self.receipt_detail::<BadRequestAbsence>().is_none() {
            return self;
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

    pub(crate) fn retaining_response_proof(self, classified: &Error) -> Self {
        let remapped = self
            .retain_status_visibility(classified.api_error())
            .with_clean_absence(classified.clean_absence_proof());
        let remapped = match classified.classified_source() {
            Some(source) if !is_not_found_status(source.status) => {
                remapped.with_classified_source(source.clone())
            }
            _ => remapped,
        };
        super::operation::TerminalGuardRedirect::preserve(remapped, classified)
    }

    pub(crate) fn clean_absence_proof(&self) -> Option<CleanAbsence> {
        self.chain()
            .find_map(absence_layer)
            .map(|layer| match layer {
                AbsenceLayer::Receipt(absence) => absence.clone(),
                AbsenceLayer::Witness(witness) => CleanAbsence {
                    witness: witness.clone(),
                    proof: None,
                },
            })
    }

    pub(crate) fn with_clean_absence(self, proof: Option<CleanAbsence>) -> Self {
        let Some(absence) = proof else {
            return self;
        };
        if self.clean_absence_proof().is_some_and(|earlier| {
            Arc::ptr_eq(&earlier.witness, &absence.witness)
                && (matches!(earlier.proof, Some(AbsenceReceipt::Classified(_)))
                    || match &absence.proof {
                        None => true,
                        Some(AbsenceReceipt::Legacy(_)) => earlier.proof.is_some(),
                        Some(AbsenceReceipt::Classified(_)) => false,
                    })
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

    pub(super) fn with_classified_source(self, source: ClassifiedSource) -> Self {
        if is_not_found_status(source.status) {
            self.with_clean_absence(Some(CleanAbsence {
                witness: source.request.descriptor.clone(),
                proof: Some(AbsenceReceipt::Classified(source)),
            }))
        } else {
            self.with_receipt_detail(ServerStatusProof(source))
        }
    }

    pub(crate) fn classified_source(&self) -> Option<&ClassifiedSource> {
        for error in self.chain() {
            match absence_layer(error) {
                Some(AbsenceLayer::Receipt(absence)) => {
                    return match &absence.proof {
                        Some(AbsenceReceipt::Classified(source)) => Some(source),
                        _ => None,
                    };
                }
                Some(AbsenceLayer::Witness(_)) => return None,
                None => {}
            }
            if let Some(proof) = error.own_receipt_detail::<ServerStatusProof>() {
                return Some(&proof.0);
            }
        }
        None
    }

    pub(crate) fn absence_sources(&self, target: AbsenceRoute, ids: &[&str]) -> Option<SourceSet> {
        match self.absence_receipt(target, ids)? {
            AbsenceReceipt::Classified(source) => source.proof.sources().ok().cloned(),
            AbsenceReceipt::Legacy(proof) => Some(SourceSet::one(proof.clone())),
        }
    }

    fn absence_receipt(&self, target: AbsenceRoute, ids: &[&str]) -> Option<&AbsenceReceipt> {
        if target.resource_ids() != Some(ids.len()) {
            return None;
        }
        self.chain()
            .filter_map(Error::own_receipt_detail::<CleanAbsence>)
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
    }

    pub(crate) fn without_response_sources(mut self) -> Self {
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
        let Some(proof) = error.absence_receipt(target, ids) else {
            return Ok(false);
        };
        match proof {
            AbsenceReceipt::Classified(source) => source.proof.retain_classified(self)?,
            AbsenceReceipt::Legacy(pending) => Guarded::<()>::retain_receipt(pending, self)?,
        }
        Ok(true)
    }

    pub(crate) fn use_bad_request_absence(
        &mut self,
        error: &Error,
        target: AbsenceRoute,
        id: &str,
    ) -> Result<bool, Box<Error>> {
        match error.receipt_detail::<BadRequestAbsence>() {
            Some(proof) => self.use_answer(&proof.0, target, &[id]),
            None => Ok(false),
        }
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
