use super::{Auth, Error, Request, SentCredentials, uri};
use crate::wire::product::{guard, request_roles};

#[derive(Clone, Copy, Default)]
pub(in crate::wire::product) struct RouteInputs<'a> {
    pub(in crate::wire::product) path: &'a [&'a str],
    pub(in crate::wire::product) query: &'a [(&'a str, &'a str)],
    pub(in crate::wire::product) password_slot: Option<super::super::options::PasswordSlot<'a>>,
    pub(in crate::wire::product) identifier_query_keys: &'a [&'a str],
    pub(in crate::wire::product) identifier_values: &'a [&'a str],
    pub(in crate::wire::product) identifier_paths:
        &'a [super::super::request_roles::IdentifierPath],
    pub(in crate::wire::product) descriptor: Option<(&'static str, &'static str)>,
    pub(in crate::wire::product) project_output: bool,
    pub(in crate::wire::product) redact_output: bool,
    pub(in crate::wire::product) subordinate_write: bool,
    pub(in crate::wire::product) dispatch_observer:
        Option<super::super::options::DispatchObservation<'a>>,
    pub(in crate::wire::product) receipt_policy: super::super::guard::ReceiptPolicy,
    pub(in crate::wire::product) sources: Option<&'a guard::SourceSet>,
    pub(in crate::wire::product) target_lock: Option<&'a super::super::target_lock::TargetLock>,
    pub(in crate::wire::product) decision: Option<&'a super::super::decision::Pass>,
    pub(in crate::wire::product) catalogue_guard: bool,
    pub(in crate::wire::product) terminal_redirect: bool,
    pub(in crate::wire::product) failure_rule: Option<super::super::options::FailureRule>,
    #[cfg(test)]
    pub(in crate::wire::product) before_handoff: Option<&'a (dyn Fn() + Sync)>,
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::wire::product) flow_request: Option<crate::wire::product::exit::flow::Occurrence>,
}

impl RouteInputs<'_> {
    pub(super) fn terminal_redirect(&self, op: &super::Operation<'_>) -> bool {
        self.terminal_redirect
            || self.target_lock.is_some()
            || self.decision.is_some()
            || op.guard.is_some()
            || op.catalogue_stream
            || self.catalogue_guard
            || op.project_discovery.is_some()
    }

    pub(super) fn input_bytes(&self) -> usize {
        self.path
            .iter()
            .chain(self.identifier_values)
            .map(|part| part.len())
            .sum::<usize>()
            + self
                .query
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum::<usize>()
    }

    #[cfg(test)]
    pub(super) fn reflects(&self, credentials: &SentCredentials) -> bool {
        self.reflects_with(&crate::wire::product::response::BodyMatcher::new(
            credentials,
            self.input_bytes(),
        ))
    }

    pub(super) fn reflects_with(
        &self,
        matcher: &crate::wire::product::response::BodyMatcher<'_>,
    ) -> bool {
        self.path
            .iter()
            .chain(self.identifier_values)
            .any(|id| matcher.reflects(id.as_bytes(), true))
            || self.query.iter().any(|(key, value)| {
                matcher.reflects(
                    value.as_bytes(),
                    self.identifier_query_keys.contains(key) || request_roles::query_key(key),
                )
            })
    }
}

pub(super) fn validate_discovery(
    discovery: Option<&crate::discovery::Discovery>,
    url: &url::Url,
    headers: &http::HeaderMap,
    request: &Request,
    route_inputs: RouteInputs<'_>,
    credentials: &SentCredentials,
    budget: &crate::wire::product::response::ScanBudget,
) -> Result<Option<(std::sync::Arc<str>, guard::CachedProof)>, Error> {
    let Some(discovery) = discovery else {
        return Ok(None);
    };
    let mut inputs = vec![url.path().as_bytes(), request.body.as_ref()];
    if let Some(query) = url.query() {
        inputs.push(query.as_bytes());
    }
    inputs.extend(route_inputs.path.iter().map(|value| value.as_bytes()));
    for (key, value) in route_inputs.query {
        inputs.push(key.as_bytes());
        inputs.push(value.as_bytes());
    }
    for (name, value) in headers {
        inputs.push(name.as_str().as_bytes());
        inputs.push(value.as_bytes());
    }
    discovery
        .project_guard(&inputs, url, &request.body, credentials, budget)
        .map_err(Error::Provider)
}

pub(super) fn validate_attempt(
    op: &super::Operation<'_>,
    request: &Request,
    route_inputs: RouteInputs<'_>,
    auth: Auth<'_>,
    credentials: &SentCredentials,
    outgoing: &SentCredentials,
    (discovery, url, headers, redirected): (
        Option<&crate::discovery::Discovery>,
        &url::Url,
        &http::HeaderMap,
        bool,
    ),
) -> Result<(), Error> {
    let work = crate::wire::product::response::ScanBudget::new(input_bytes(
        request,
        route_inputs,
        url,
        headers,
        redirected,
    ));
    crate::wire::product::response::with_budget(&work, || {
        let _implicit_project = validate_discovery(
            discovery,
            url,
            headers,
            request,
            route_inputs,
            credentials,
            &work,
        )?;
        if let Some(sources) = route_inputs.sources {
            guard::check_attempt_sources(sources, credentials).map_err(Error::Provider)?;
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(occurrence) = route_inputs.flow_request {
            crate::wire::product::exit::flow::validate(
                occurrence,
                route_inputs.sources,
                _implicit_project.as_ref().and_then(|(id, proof)| {
                    proof
                        .flow_producer()
                        .map(|producer| (id.as_ref(), producer))
                }),
                route_inputs.path,
                request,
                url,
                headers,
            )
            .map_err(Error::Provider)?;
        }
        if let Some(check) = op.attempt_check
            && let Some(error) = (check.0)(credentials)
        {
            return Err(Error::Provider(error));
        }
        outbound(request, route_inputs, auth, credentials, outgoing, &work)
    })
}

fn input_bytes(
    request: &Request,
    route_inputs: RouteInputs<'_>,
    url: &url::Url,
    headers: &http::HeaderMap,
    redirected: bool,
) -> usize {
    let original_url = if redirected {
        request.url.as_str().len()
    } else {
        0
    };
    request.body.len()
        + route_inputs.input_bytes()
        + url.as_str().len()
        + original_url
        + headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>()
}

pub(super) fn outbound(
    request: &Request,
    route_inputs: RouteInputs<'_>,
    auth: Auth<'_>,
    credentials: &SentCredentials,
    outgoing_credentials: &SentCredentials,
    budget: &crate::wire::product::response::ScanBudget,
) -> Result<(), Error> {
    let header_matcher = crate::wire::product::response::BodyMatcher::shared(credentials, budget);
    let uri_matcher =
        crate::wire::product::response::BodyMatcher::shared(outgoing_credentials, budget);
    if request.headers.iter().any(|(name, value)| {
        let fixed_json = (name == http::header::ACCEPT || name == http::header::CONTENT_TYPE)
            && value.as_bytes() == b"application/json";
        let fixed_html = matches!(auth, Auth::None)
            && name == http::header::ACCEPT
            && value.as_bytes() == b"text/html";
        !(fixed_json || fixed_html)
            && match std::str::from_utf8(value.as_bytes()) {
                Ok(text) => {
                    header_matcher.error_text_reflects(text)
                        || (request_roles::header_name(name.as_str())
                            && header_matcher.reflects(text.as_bytes(), true))
                }
                Err(_) => header_matcher.raw(value.as_bytes()),
            }
    }) || uri::uri_contains_with_matcher(&request.url, &uri_matcher)
    {
        return Err(Error::InvalidRequest);
    }
    let transport = credentials.transport_only();
    let matcher = crate::wire::product::response::BodyMatcher::shared(&transport, budget);
    if route_inputs.reflects_with(&matcher)
        || request_roles::body_paths_reflect(&request.body, route_inputs.identifier_paths, &matcher)
        || crate::wire::product::evidence::body_reflects_with(
            &request.body,
            &transport,
            route_inputs.password_slot,
            &matcher,
        )
    {
        return Err(Error::Provider(Box::new(crate::Error::new(
            crate::ErrorClass::InvalidInput,
        ))));
    }
    Ok(())
}
