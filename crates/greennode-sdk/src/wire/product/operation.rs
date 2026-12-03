mod failure;
pub(crate) use failure::{
    BodyReadFailure, DecodeFailure, is_active_transport_failure, is_scoped_read_failure,
    raw_overflow_status, retryable_confirmation_read,
};
use failure::{FailureText, classify_failure, invalid_response, request_failure};

use super::evidence::Evidence;
use super::options::{AttemptCheck, Options, PasswordSlot, Sources};
use super::{lossy, redirect, retry, sender};
use crate::wire::send;
use crate::wire::strict_json::Shape;
use http::{Method, StatusCode};
use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Reflection {
    Refuse,
    Guard,
    Redact,
    PrivateDelivery(&'static [&'static str]),
}

#[derive(Clone)]
pub(crate) struct Operation {
    pub(crate) id: &'static str,
    pub(crate) template: &'static str,
    pub(crate) method: Method,
    pub(crate) class: redirect::Classification,
    pub(crate) retry: redirect::Retry,
    pub(crate) success: &'static [StatusCode],
    pub(crate) cap: usize,
    pub(crate) allow_recovery: bool,
    pub(crate) allow_empty: bool,
    pub(crate) no_output: bool,
    pub(crate) keep_status: bool,
    pub(crate) raw_body: bool,
    pub(crate) overflow_overrides_status: bool,
    pub(crate) sensitive: bool,
    pub(crate) reflection: Reflection,
    pub(crate) no_redirect: bool,
    pub(crate) report_redirect: bool,
    pub(crate) retry_config: retry::Config,
}

pub(crate) use super::guard::GuardOperation;

#[derive(Debug)]
pub(crate) struct RefusedGuard;

impl crate::error::DetailValue for RefusedGuard {}

#[derive(Debug)]
pub(crate) struct TerminalGuardRedirect;

impl crate::error::DetailValue for TerminalGuardRedirect {}

impl TerminalGuardRedirect {
    pub(crate) fn is_in(error: &crate::Error) -> bool {
        error.detail::<Self>().is_some()
    }

    pub(crate) fn mark(error: crate::Error, terminal: bool) -> crate::Error {
        if terminal && !Self::is_in(&error) {
            error.with_outer_detail(Self)
        } else {
            error
        }
    }

    pub(crate) fn preserve(error: crate::Error, original: &crate::Error) -> crate::Error {
        Self::mark(error, Self::is_in(original))
    }
}

#[derive(Debug)]
pub(crate) struct MalformedGuard;

impl crate::error::DetailValue for MalformedGuard {}

pub(crate) fn unsafe_guard_response(id: &'static str) -> crate::Error {
    crate::Error::from_api(crate::ApiError::without_fallback(
        id,
        None,
        crate::error::SafeText::new("InvalidResponse", &[]),
        crate::error::SafeText::new("response failed validation; body withheld", &[]),
        false,
    ))
    .with_detail(RefusedGuard)
}

#[allow(clippy::result_large_err)]
pub(crate) async fn execute<T: Output>(
    runtime: sender::Runtime<'_>,
    base: &crate::endpoint::Base,
    operation: &Operation,
    path: &[&str],
    query: &[(&str, &str)],
    source: &dyn sender::BearerSource,
    body: bytes::Bytes,
) -> Result<(StatusCode, T), crate::Failure<T>> {
    execute_with_evidence(
        runtime,
        base,
        operation,
        &Options::DEFAULT,
        path,
        query,
        source,
        body,
        &mut Evidence::new(),
    )
    .await
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(crate) async fn execute_with_evidence<T: Output>(
    runtime: sender::Runtime<'_>,
    base: &crate::endpoint::Base,
    operation: &Operation,
    options: &Options<'_>,
    path: &[&str],
    query: &[(&str, &str)],
    source: &dyn sender::BearerSource,
    body: bytes::Bytes,
    evidence: &mut Evidence,
) -> Result<(StatusCode, T), crate::Failure<T>> {
    let checkpoint = evidence.guard_checkpoint();
    let options = Options {
        response_guard: options.response_guard.or(T::RESPONSE_GUARD),
        ..*options
    };
    let response = send_route(
        runtime,
        base,
        operation,
        &options,
        path,
        query,
        RouteAuth::Bearer(source),
        body,
        evidence,
        T::credential_error,
    )
    .await
    .map_err(|failure| {
        let (error, partial, dispatch) = failure.into_parts();
        crate::Failure::new(
            error.screen_diagnostic_fallback(|text| evidence.text_reflects(text)),
            partial,
            dispatch,
        )
    })?;
    let status = response.status;
    let dispatch = if matches!(operation.class, redirect::Classification::Write) {
        crate::WriteDispatch::MayHaveBeenSent
    } else {
        crate::WriteDispatch::NotAWrite
    };
    if let Some(error) = T::credential_error(operation, &response.credentials) {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        evidence.discard_guards_after(checkpoint);
        return Err(crate::Failure::new(
            error.screen_diagnostic_fallback(|text| evidence.text_reflects(text)),
            None,
            dispatch,
        ));
    }
    if operation.reflection == Reflection::Refuse
        && operation.success.contains(&status)
        && response.reflection.clean().is_none()
    {
        let error = T::reflected_response(operation, &response);
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        evidence.discard_guards_after(checkpoint);
        return Err(crate::Failure::new(
            evidence.screen_error(*error),
            None,
            dispatch,
        ));
    }
    if GuardOperation::applies(operation, evidence)
        && operation.success.contains(&status)
        && !matches!(T::SCHEMA, Shape::Any)
        && response.clean_receipt().is_some_and(|receipt| {
            let body = crate::model::wire::go_json(receipt.body());
            crate::wire::strict_json::FieldNames::Canonical
                .has_case_variant(body.as_bytes(), &T::SCHEMA)
        })
    {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        evidence.discard_guards_after(checkpoint);
        return Err(crate::Failure::new(
            evidence.screen_error(unsafe_guard_response(operation.id)),
            None,
            dispatch,
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    let response = {
        let mut response = response;
        response.flow.typed = true;
        response
    };
    let output = T::decode_response(operation, &response).map_err(|error| {
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        evidence.discard_guards_after(checkpoint);
        let error = response.with_absence(*error);
        crate::Failure::new(evidence.screen_error(error), None, dispatch)
    })?;
    #[cfg(any(test, feature = "test-support"))]
    response.record_flow(&T::SCHEMA);
    response.accept_read();
    Ok((status, output))
}

#[derive(Clone, Copy)]
pub(crate) enum RouteAuth<'a> {
    Bearer(&'a dyn sender::BearerSource),
    CdnKey(Option<&'a crate::Secret>),
    PublicHtml,
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(crate) async fn execute_raw(
    runtime: sender::Runtime<'_>,
    base: &crate::endpoint::Base,
    operation: &Operation,
    options: &Options<'_>,
    path: &[&str],
    query: &[(&str, &str)],
    auth: RouteAuth<'_>,
    body: bytes::Bytes,
    evidence: &mut Evidence,
) -> Result<sender::Response, crate::Failure<()>> {
    let response = send_route(
        runtime,
        base,
        operation,
        options,
        path,
        query,
        auth,
        body,
        evidence,
        |_, _| None,
    )
    .await?;
    if operation.reflection == Reflection::Refuse
        && operation.success.contains(&response.status)
        && response.reflection.clean().is_none()
    {
        let dispatch = if matches!(operation.class, redirect::Classification::Write) {
            crate::WriteDispatch::MayHaveBeenSent
        } else {
            crate::WriteDispatch::NotAWrite
        };
        #[cfg(any(test, feature = "test-support"))]
        response.discard_flow();
        return Err(crate::Failure::new(
            evidence.screen_error(invalid_response(operation, response.status)),
            None,
            dispatch,
        ));
    }
    Ok(response)
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
async fn send_route<T>(
    runtime: sender::Runtime<'_>,
    base: &crate::endpoint::Base,
    operation: &Operation,
    options: &Options<'_>,
    path: &[&str],
    query: &[(&str, &str)],
    auth: RouteAuth<'_>,
    body: bytes::Bytes,
    evidence: &mut Evidence,
    credential_error: impl Fn(&Operation, &sender::SentCredentials) -> Option<Box<crate::Error>> + Send,
) -> Result<sender::Response, crate::Failure<T>> {
    #[cfg(test)]
    tests::status_flags::assert_matches_go(operation, options);
    let guard;
    let operation = if GuardOperation::applies(operation, evidence)
        && operation.reflection != Reflection::Guard
    {
        guard = GuardOperation::new(operation.clone());
        &*guard
    } else {
        operation
    };
    if let Some(credentials) = runtime.configured_credentials {
        evidence.absorb(credentials);
    }
    let runtime = sender::Runtime {
        configured_credentials: Some(evidence.credentials()),
        client: runtime.client,
        ctx: runtime.ctx,
        clock: runtime.clock,
        deadline: runtime.deadline,
        sleeper: runtime.sleeper,
        discovery: runtime.discovery,
        jitter: runtime.jitter,
    };
    let dispatch = if matches!(operation.class, redirect::Classification::Write) {
        crate::WriteDispatch::NotSent
    } else {
        crate::WriteDispatch::NotAWrite
    };
    if dispatch == crate::WriteDispatch::NotSent
        && matches!(options.sources, Sources::Legacy)
        && evidence.has_unproved_read()
    {
        return Err(crate::Failure::new(
            crate::Error::new(crate::ErrorClass::InvalidInput)
                .with_cause(unsafe_guard_response(operation.id)),
            None,
            dispatch,
        ));
    }
    let invalid = || {
        crate::Failure::new(
            crate::Error::new(crate::ErrorClass::InvalidInput),
            None,
            dispatch,
        )
    };
    if path.iter().enumerate().any(|(index, id)| {
        if options.storage_bucket_segment == Some(index) {
            !super::options::allows_bucket(id)
        } else {
            !options.path_ids.allows(id)
        }
    }) {
        return Err(invalid());
    }
    if let Some(slot) = options.password_slot {
        let allowed = match slot {
            PasswordSlot::DatabaseUser(_) => operation.id == "database.CreateDatabaseInstance",
            PasswordSlot::IamUser(_) => {
                matches!(operation.id, "iam.CreateUser" | "iam.ResetUserPassword")
            }
        };
        if !allowed
            || operation.method != Method::POST
            || !matches!(operation.class, redirect::Classification::Write)
            || !matches!(auth, RouteAuth::Bearer(_))
        {
            return Err(invalid());
        }
    }
    let mut parts = operation.template.split("{}");
    let mut rendered = parts.next().ok_or_else(invalid)?.to_owned();
    for id in path {
        let suffix = parts.next().ok_or_else(invalid)?;
        rendered.push_str(id);
        rendered.push_str(suffix);
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    let route = if rendered.is_empty() {
        base.to_string()
    } else {
        base.route(&rendered, &[]).map_err(|_| invalid())?
    };
    let mut url = url::Url::parse(&route).map_err(|_| invalid())?;
    let mut pairs: Vec<_> = query.to_vec();
    pairs.sort_by(|left, right| left.0.cmp(right.0));
    if !pairs.is_empty() {
        let mut encoded = String::new();
        for (name, value) in pairs {
            if !encoded.is_empty() {
                encoded.push('&');
            }
            super::request_roles::encode_query(name, &mut encoded);
            encoded.push('=');
            super::request_roles::encode_query(value, &mut encoded);
        }
        url.set_query(Some(&encoded));
    }
    let mut key_evidence = Evidence::new();
    if let RouteAuth::CdnKey(Some(key)) = auth {
        key_evidence.add_secret(key);
        if matches!(operation.class, redirect::Classification::Read) && !body.is_empty() {
            use serde_json::{Map, Value};
            let fields: Map<String, Value> =
                serde_json::from_slice(&body).map_err(|_| invalid())?;
            if fields
                .values()
                .any(|value| evidence.output_reflects(value) || key_evidence.output_reflects(value))
            {
                return Err(invalid());
            }
        }
    }
    if matches!(auth, RouteAuth::CdnKey(Some(_)) | RouteAuth::PublicHtml)
        && (sender::uri_reflects_credential_forms(&url, &evidence.credentials().transport_only())
            || sender::uri_reflects_credential_forms(&url, key_evidence.credentials()))
    {
        return Err(invalid());
    }
    let (auth, accept, credentials) = match auth {
        RouteAuth::Bearer(source) => (sender::Auth::Bearer(source), "application/json", Vec::new()),
        RouteAuth::CdnKey(Some(key)) => (
            sender::Auth::Key,
            "application/json",
            vec![sender::CredentialHeader {
                name: http::header::AUTHORIZATION,
                value: key.clone(),
                bearer: true,
            }],
        ),
        RouteAuth::CdnKey(None) => {
            return Err(crate::Failure::new(
                crate::Error::new(crate::ErrorClass::NoCredentials),
                None,
                dispatch,
            ));
        }
        RouteAuth::PublicHtml => {
            if operation.method != Method::GET
                || !matches!(operation.class, redirect::Classification::Read)
                || !body.is_empty()
            {
                return Err(invalid());
            }
            (sender::Auth::None, "text/html", Vec::new())
        }
    };
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::ACCEPT, http::HeaderValue::from_static(accept));
    if !body.is_empty() {
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
    }
    options
        .apply_headers(&mut headers)
        .map_err(|()| invalid())?;
    let request = sender::Request {
        url,
        headers,
        credentials,
        body,
    };
    let recheck_legacy_reads =
        options.recheck_guards || matches!(operation.class, redirect::Classification::Write);
    let legacy_attempt_check = |credentials: &sender::SentCredentials| {
        evidence
            .check_attempt_proofs(credentials, recheck_legacy_reads)
            .or_else(|| {
                options
                    .attempt_check
                    .and_then(|check| (check.0)(credentials))
            })
    };
    #[cfg(any(test, feature = "test-support"))]
    super::migrated::assert_not_legacy(operation.id, &options.sources);
    let (attempt_check, sources) = match options.sources {
        Sources::Legacy => (Some(AttemptCheck(&legacy_attempt_check)), None),
        Sources::Declared(sources) => (options.attempt_check, Some(sources)),
    };
    let policy = sender::Operation {
        guard: (operation.reflection == Reflection::Guard).then_some(operation.id),
        pacing: options.pacing,
        project_discovery: options
            .project_discovery
            .then_some(super::response::ProjectDiscovery {
                id: operation.id,
                accepted: operation.success,
            }),
        catalogue_stream: options.catalogue_stream,
        response_guard: options.response_guard.map(|guard| (operation.id, guard)),
        attempt_check,
        method: operation.method.clone(),
        class: operation.class,
        retry: operation.retry,
        no_redirect: operation.no_redirect,
        report_redirect: operation.report_redirect,
        keep_status: operation.keep_status,
        allow_recovery: operation.allow_recovery,
        cap: operation.cap,
        encoding: send::Encoding::Gzip,
        retry_config: retry::Config {
            budget: operation.retry_config.budget,
            interval: operation.retry_config.interval,
        },
    };
    let discovery_rechecked = sources.is_none()
        && recheck_legacy_reads
        && runtime
            .discovery
            .is_some_and(|discovery| discovery.proof_retained(evidence));
    let response = sender::run(
        runtime,
        &policy,
        auth,
        &request,
        sender::RouteInputs {
            path,
            query,
            password_slot: options.password_slot,
            identifier_query_keys: options.identifier_query_keys,
            identifier_values: options.identifier_values,
            identifier_paths: options.identifier_paths,
            descriptor: Some((operation.id, operation.template)),
            project_output: matches!(operation.class, redirect::Classification::Read)
                && operation.reflection != Reflection::Guard,
            redact_output: operation.reflection == Reflection::Redact,
            subordinate_write: options.subordinate_write,
            dispatch_observer: options.dispatch_observer,
            receipt_policy: match operation.reflection {
                Reflection::PrivateDelivery(field) => {
                    super::guard::ReceiptPolicy::PrivateIssuance(field)
                }
                _ => options.receipt_policy,
            },
            discovery_rechecked,
            sources,
            catalogue_guard: options.keep_catalogue_receipt,
            terminal_redirect: options.terminal_redirect,
            #[cfg(any(test, feature = "test-support"))]
            flow_request: super::exit::flow::request(operation.id, sources.is_some()),
        },
    )
    .await;
    let catalogue_guard = options.keep_catalogue_receipt;
    if matches!(operation.class, redirect::Classification::Read)
        && operation.reflection != Reflection::Guard
        && !catalogue_guard
    {
        evidence.note_unproved_read();
    }
    let mut response = match response {
        Ok(response) => response,
        Err(failure) => {
            evidence.absorb(&failure.credentials);
            if let Some(error) = credential_error(operation, &failure.credentials) {
                let error = TerminalGuardRedirect::mark(*error, failure.terminal_guard_redirect);
                let error = evidence.screen_error(error);
                return Err(crate::Failure::new(error, None, failure.dispatch));
            }
            let dispatch = failure.dispatch;
            let error = evidence.screen_error(classify_failure(operation, failure));
            return Err(crate::Failure::new(error, None, dispatch));
        }
    };
    evidence.absorb(&response.credentials);
    response
        .check_write_acknowledgement(operation)
        .map_err(|error| {
            crate::Failure::new(
                evidence.screen_error(*error),
                None,
                crate::WriteDispatch::MayHaveBeenSent,
            )
        })?;
    #[cfg(any(test, feature = "test-support"))]
    if let Some(request) = response.request.as_mut() {
        if !response.status.is_success() || !operation.success.contains(&response.status) {
            request.start_flow(true);
        } else if !operation.no_output {
            request.start_flow(false);
        }
        response.flow.producer = request.flow_producer().cloned();
    }
    response.receipt.pool = evidence.receipt_pool();
    response.receipt.class = if catalogue_guard || options.catalogue_stream {
        super::guard::ReceiptClass::Page
    } else {
        options.receipt_class
    };
    response.receipt.discovery =
        options.project_discovery || catalogue_guard || options.catalogue_stream;
    response.receipt.classified = !response.status.is_success();
    let accepted = operation.success.contains(&response.status);
    let guard = operation.reflection == Reflection::Guard || (catalogue_guard && accepted);
    if guard && !redirect::is_redirect(response.status) && (!options.project_discovery || accepted)
    {
        let refused = |error| {
            #[cfg(any(test, feature = "test-support"))]
            response.discard_flow();
            crate::Failure::new(error, None, dispatch)
        };
        let receipt = response
            .clean_receipt()
            .ok_or_else(|| refused(unsafe_guard_response(operation.id)))?;
        if accepted && sources.is_none() {
            response.pending_read = Some(
                evidence
                    .keep_read_receipt(receipt)
                    .map_err(|error| refused(*error))?,
            );
        } else if !accepted && super::absence::is_not_found_status(response.status) {
            let pool = response
                .receipt
                .pool
                .as_ref()
                .ok_or_else(|| refused(unsafe_guard_response(operation.id)))?;
            response.pending_absence = Some(receipt.retain(pool).map_err(|error| refused(*error))?);
        }
    }
    Ok(response)
}

pub(crate) fn decode_response<T: Output>(
    operation: &Operation,
    response: &sender::Response,
) -> Result<T, Box<crate::Error>> {
    let status = response.status;
    let invalid = || {
        let status = operation.keep_status.then_some(status);
        let diagnostic = if operation.sensitive {
            FailureText::Message("response failed to decode; body withheld")
        } else {
            FailureText::Cause("response failed to decode")
        };
        Box::new(
            request_failure(operation.id, status, diagnostic, false, None)
                .with_outer_detail(DecodeFailure),
        )
    };
    let clean = response.reflection.clean();
    response.classify(
        operation.id,
        operation.success,
        (true, operation.sensitive, operation.retry),
        false,
    )?;
    if operation.reflection == Reflection::Refuse && clean.is_none() {
        return Err(invalid());
    }
    if operation.no_output {
        response.check_discarded_acknowledgement(operation.id)?;
        return Ok(T::default());
    }
    response.decode_typed_projection::<T>(|body| {
        decode(body, operation.allow_empty, operation.cap).map_err(|_| invalid())
    })
}

pub(crate) fn go_decode_failure(id: &'static str, sensitive: bool) -> crate::Error {
    let diagnostic = if sensitive {
        FailureText::MessageAndCause(
            "response failed to decode; body withheld",
            "response failed to decode",
        )
    } else {
        FailureText::Cause("response failed to decode")
    };
    request_failure(id, None, diagnostic, false, None).with_outer_detail(DecodeFailure)
}

pub(crate) trait Output: DeserializeOwned + Default {
    const SCHEMA: Shape<'static>;
    const RESPONSE_GUARD: Option<sender::ResponseGuard> = None;

    fn credential_error(
        _operation: &Operation,
        _credentials: &sender::SentCredentials,
    ) -> Option<Box<crate::Error>> {
        None
    }

    fn reflected_response(operation: &Operation, response: &sender::Response) -> Box<crate::Error> {
        Box::new(invalid_response(operation, response.status))
    }

    fn decode_response(
        operation: &Operation,
        response: &sender::Response,
    ) -> Result<Self, Box<crate::Error>> {
        decode_response(operation, response)
    }
}

fn decode<T: Output>(body: &[u8], allow_empty: bool, cap: usize) -> Result<T, ()> {
    if allow_empty && body.is_empty() {
        return Ok(T::default());
    }
    if body.len() > cap {
        return Err(());
    }
    lossy::with_normalized(body, |text| {
        crate::wire::strict_json::validate_shape(text.as_bytes(), &T::SCHEMA, text.len())
            .map_err(|_| ())?;
        serde_json::from_str(text).map_err(|_| ())
    })
}

#[cfg(test)]
pub(crate) use tests::status_flags::assert_nat_region_matches_go;

#[cfg(test)]
mod tests {
    mod flow;

    use super::*;
    use crate::wire::{
        connection::{HeadLimit, OneSendClient, PooledClient, Trust},
        test_server::{Response, Server},
    };
    use crate::{Clock, TestClock};
    use std::{future::Future, pin::Pin, time::Duration};

    struct Source(bool, &'static str);
    impl sender::BearerSource for Source {
        fn token<'a>(
            &'a self,
            _: &'a crate::RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<sender::BearerToken, crate::Error>> + Send + 'a>>
        {
            Box::pin(async move {
                Ok(sender::BearerToken {
                    token: crate::Token::new(crate::Secret::new(self.1), None),
                    obtained_at: None,
                    signin_credentials: None,
                })
            })
        }
        fn rejected<'a>(
            &'a self,
            _: &'a crate::RequestContext,
            _: &'a crate::Secret,
            _: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            Box::pin(async move {
                if self.0 {
                    Err(crate::Error::provider_failed())
                } else {
                    Ok(())
                }
            })
        }
    }
    struct Immediate;
    impl sender::Sleeper for Immediate {
        fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }
    fn declaration() -> Operation {
        Operation {
            id: "test.get",
            template: "items/{}",
            method: Method::GET,
            class: redirect::Classification::Read,
            retry: redirect::Retry::Once,
            success: &[StatusCode::OK],
            cap: 100,
            allow_recovery: false,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: false,
            reflection: Reflection::Refuse,
            no_redirect: false,
            report_redirect: false,
            retry_config: retry::Config::default(),
        }
    }
    fn response(status: &str, body: &[u8]) -> Response {
        Response::Http {
            status: status.into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.to_vec(),
        }
    }
    #[allow(clippy::result_large_err)]
    async fn call(
        server: &Server,
        op: &Operation,
        path: &[&str],
    ) -> Result<(StatusCode, Example), crate::Failure<Example>> {
        call_with_query(server, op, path, &[]).await
    }
    #[allow(clippy::result_large_err)]
    async fn call_with_query(
        server: &Server,
        op: &Operation,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<(StatusCode, Example), crate::Failure<Example>> {
        call_with_body(server, op, path, query, bytes::Bytes::new()).await
    }
    #[allow(clippy::result_large_err)]
    async fn call_with_body(
        server: &Server,
        op: &Operation,
        path: &[&str],
        query: &[(&str, &str)],
        body: bytes::Bytes,
    ) -> Result<(StatusCode, Example), crate::Failure<Example>> {
        call_with_source(server, op, path, query, body, &Source(false, "toy-token")).await
    }
    #[allow(clippy::result_large_err)]
    async fn call_with_source(
        server: &Server,
        op: &Operation,
        path: &[&str],
        query: &[(&str, &str)],
        body: bytes::Bytes,
        source: &dyn sender::BearerSource,
    ) -> Result<(StatusCode, Example), crate::Failure<Example>> {
        let clients = sender::Clients {
            pooled: PooledClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
            one_send: OneSendClient::new(HeadLimit::Api, Trust::test(server.root_der.clone()))
                .unwrap(),
        };
        let (ctx, _) = crate::RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let deadline = clock.monotonic_now() + Duration::from_secs(5);
        let base = crate::endpoint::Base::parse(&server.origin).unwrap();
        execute(
            sender::Runtime {
                configured_credentials: None,
                client: &clients,
                ctx: &ctx,
                clock: &clock,
                deadline,
                sleeper: &Immediate,
                discovery: None,
                jitter: &mut || 0,
            },
            &base,
            op,
            path,
            query,
            source,
            body,
        )
        .await
    }

    mod evidence;
    mod failures;
    pub(super) mod status_flags;

    #[tokio::test]
    async fn a_write_cannot_reuse_evidence_from_an_unproved_read() {
        for guarded in [true, false] {
            let server = Server::start(vec![response("200 OK", b"{}"), response("200 OK", b"{}")]);
            let mut ledger = if guarded {
                Evidence::for_write()
            } else {
                Evidence::new()
            };
            let options = Options::default();
            let read = declaration();
            let write = Operation {
                class: redirect::Classification::Write,
                method: Method::POST,
                ..declaration()
            };
            assert!(
                evidence::call_evidence(&server, &read, &options, "one", "toy-first", &mut ledger)
                    .await
                    .is_ok()
            );
            let result =
                evidence::call_evidence(&server, &write, &options, "one", "toy-next", &mut ledger)
                    .await;
            assert_eq!(
                result
                    .map(|_| ())
                    .map_err(|failure| failure.write_dispatch()),
                if guarded {
                    Ok(())
                } else {
                    Err(crate::WriteDispatch::NotSent)
                }
            );
            assert_eq!(server.requests(), if guarded { 2 } else { 1 });
        }
    }

    #[tokio::test]
    async fn bearer_matching_static_json_headers_sends() {
        let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
        assert!(
            call_with_source(
                &server,
                &declaration(),
                &["one"],
                &[],
                bytes::Bytes::from_static(b"{}"),
                &Source(false, "json")
            )
            .await
            .is_ok()
        );
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Go encoding/json and RFC 9110 fixtures here use ASCII"
    )]
    async fn json_headers_match_body_presence() {
        let server = Server::start(vec![
            response("200 OK", br#"{"id":"one"}"#),
            response("200 OK", br#"{"id":"one"}"#),
        ]);
        assert!(call(&server, &declaration(), &["one"]).await.is_ok());
        assert!(
            call_with_body(
                &server,
                &declaration(),
                &["one"],
                &[],
                bytes::Bytes::from_static(b"{}")
            )
            .await
            .is_ok()
        );
        let heads = server.heads();
        let first = String::from_utf8_lossy(&heads[0]).to_ascii_lowercase();
        let second = String::from_utf8_lossy(&heads[1]).to_ascii_lowercase();
        assert!(first.contains("accept: application/json"));
        assert!(!first.contains("content-type:"));
        assert!(second.contains("accept: application/json"));
        assert!(second.contains("content-type: application/json"));
    }

    #[tokio::test]
    async fn response_decodes_surrogates_and_screens_raw_spelling() {
        for (wire, expected) in [
            (br#"{"id":"\ud800"}"#.as_slice(), "\u{fffd}"),
            (br#"{"id":"\ud800\udc00"}"#, "\u{10000}"),
            (br#"{"id":"\ud800\u0041\udc00"}"#, "\u{fffd}A\u{fffd}"),
            (br#"{"id":"\\ud800"}"#, "\\ud800"),
            (b"{\"id\":\"\xff|\xc0\xaf|\xe2\x82|\xf0\x9f\x92|\xe2(\xa1|\xed\xa0\x80|\xf4\x90\x80\x80|\xef\xbf\xbd\"}",
             "�|��|��|���|�(�|���|����|�"),
        ] {
            let server = Server::start(vec![response("200 OK", wire)]);
            assert_eq!(
                call(&server, &declaration(), &["one"]).await.unwrap().1.id,
                expected
            );
        }
        let server = Server::start(vec![response("200 OK", br#"{"id":"\ud800"}"#)]);
        let projected = call_with_source(
            &server,
            &declaration(),
            &["one"],
            &[],
            bytes::Bytes::new(),
            &Source(false, "ud800"),
        )
        .await;
        assert!(projected.is_err());
    }

    #[tokio::test]
    async fn get_decodes_typed_response() {
        let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
        let (status, output) = call(&server, &declaration(), &["one"]).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            output,
            Example {
                id: "one".into(),
                ..Example::default()
            }
        );
        assert_eq!(server.requests(), 1);
    }

    #[derive(Debug, Default, serde::Deserialize, PartialEq)]
    struct Example {
        id: String,
        status: Option<String>,
    }

    impl Output for Example {
        const SCHEMA: Shape<'static> = Shape::Object(&[
            crate::wire::strict_json::ShapeField {
                name: "id",
                shape: Shape::Any,
            },
            crate::wire::strict_json::ShapeField {
                name: "status",
                shape: Shape::Any,
            },
        ]);
    }

    #[tokio::test]
    async fn typed_guard_schemas_reject_case_variants_that_output_reads_ignore() {
        let cases = [
            (br#"{"id":"one","STATUS":"READY"}"#.as_slice(), false, true),
            (br#"{"id":"one","STATUS":"READY"}"#, true, false),
            (br#"{"id":"one"}"#, true, true),
        ];
        for (body, guarded, allowed) in cases {
            let server = Server::start(vec![response("200 OK", body)]);
            let guard;
            let ordinary = declaration();
            let op = if guarded {
                guard = GuardOperation::new(declaration());
                &*guard
            } else {
                &ordinary
            };
            let result = call(&server, op, &["one"]).await;
            assert_eq!(result.is_ok(), allowed);
            if let Ok((_, value)) = &result {
                assert_eq!(value.id, "one");
                assert!(value.status.is_none());
            }
            if let Err(failure) = result {
                assert_eq!(
                    failure.error().api_error().map(crate::ApiError::code),
                    Some("InvalidResponse")
                );
            }
            assert_eq!(server.requests(), 1);
        }
    }

    #[tokio::test]
    async fn paged_get_encodes_query() {
        let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
        assert!(
            call_with_query(
                &server,
                &declaration(),
                &["one"],
                &[
                    ("size", "20"),
                    ("page", "2"),
                    ("ignored", ""),
                    ("filter", "a b~*")
                ]
            )
            .await
            .is_ok()
        );
        assert!(
            server.heads()[0]
                .starts_with(b"GET /items/one?filter=a+b~%2A&ignored=&page=2&size=20 ")
        );
    }

    #[tokio::test]
    async fn path_identifiers_fill_template() {
        let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
        let mut op = declaration();
        op.template = "projects/{}/items/{}";
        assert!(call(&server, &op, &["project-1", "item-1"]).await.is_ok());
        let heads = server.heads();
        assert!(heads[0].starts_with(b"GET /projects/project-1/items/item-1 "));
    }

    #[tokio::test]
    async fn declared_empty_body_decodes() {
        let server = Server::start(vec![response("200 OK", b"")]);
        let mut op = declaration();
        op.allow_empty = true;
        assert_eq!(
            call(&server, &op, &["one"]).await.unwrap().1,
            Example::default()
        );
    }

    #[tokio::test]
    async fn no_output_discards_only_a_clean_success_body() {
        let mut op = declaration();
        op.no_output = true;
        for (body, accepted) in [
            (br#"{"ignored":true}"#.as_slice(), true),
            (b"", true),
            (b"not json", false),
        ] {
            let server = Server::start(vec![response("200 OK", body)]);
            let result = call(&server, &op, &["one"]).await;
            assert_eq!(result.is_ok(), accepted);
            if let Ok((_, output)) = result {
                assert_eq!(output, Example::default());
            }
        }
    }

    #[tokio::test]
    async fn malformed_success_only_keeps_opted_in_status() {
        let server = Server::start(vec![response("200 OK", b"{")]);
        let error = call(&server, &declaration(), &["one"]).await.unwrap_err();
        assert_eq!(error.error().http_status(), Some(StatusCode::OK));
        assert_eq!(error.error().class(), crate::ErrorClass::Api);
    }

    struct StaticSource;
    impl sender::BearerSource for StaticSource {
        fn token<'a>(
            &'a self,
            _: &'a crate::RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<sender::BearerToken, crate::Error>> + Send + 'a>>
        {
            Box::pin(async {
                Ok(sender::BearerToken {
                    token: crate::Token::new(crate::Secret::new("toy-token"), None),
                    obtained_at: None,
                    signin_credentials: None,
                })
            })
        }
        fn rejected<'a>(
            &'a self,
            _: &'a crate::RequestContext,
            _: &'a crate::Secret,
            _: bool,
        ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
        fn refreshable(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn static_bearer_is_not_retried_on_unauthorized() {
        let server = Server::start(vec![
            response("401 Unauthorized", b"{}"),
            response("200 OK", br#"{"id":"one"}"#),
        ]);
        let mut op = declaration();
        op.retry = redirect::Retry::Repeatable;
        op.allow_recovery = true;
        assert!(
            call_with_source(
                &server,
                &op,
                &["one"],
                &[],
                bytes::Bytes::new(),
                &StaticSource
            )
            .await
            .is_err()
        );
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn opted_in_failed_invalidation_keeps_unauthorized_status() {
        let server = Server::start(vec![response("401 Unauthorized", b"{}")]);
        let op = Operation {
            keep_status: true,
            ..declaration()
        };
        let error = call_with_source(
            &server,
            &op,
            &["one"],
            &[],
            bytes::Bytes::new(),
            &Source(true, "toy-token"),
        )
        .await
        .unwrap_err();
        assert_eq!(error.error().http_status(), Some(StatusCode::UNAUTHORIZED));
        assert_eq!(error.error().class(), crate::ErrorClass::Auth);
    }

    #[tokio::test]
    async fn oversized_success_retains_identity_and_status() {
        let server = Server::start(vec![response("200 OK", b"0123456789")]);
        let mut op = declaration();
        op.cap = 4;
        let error = call(&server, &op, &["one"]).await.unwrap_err();
        assert!(error.error().is_body_too_large());
        assert_eq!(error.error().class(), crate::ErrorClass::Api);
        assert_eq!(error.error().http_status(), Some(StatusCode::OK));
    }

    #[tokio::test]
    async fn overflow_override_retains_identity_and_status() {
        let server = Server::start(vec![response("404 Not Found", b"0123456789")]);
        let mut op = declaration();
        op.cap = 4;
        op.overflow_overrides_status = true;
        let error = call(&server, &op, &["one"]).await.unwrap_err();
        assert!(error.error().is_body_too_large());
        assert_eq!(error.error().class(), crate::ErrorClass::Api);
        assert_eq!(error.error().http_status(), Some(StatusCode::NOT_FOUND));
        assert!(!error.error().has_class(crate::ErrorClass::NotFound));
        assert_eq!(error.error().api_error().unwrap().status(), Some(404));
    }

    #[tokio::test]
    async fn oversized_error_respects_status_precedence() {
        let server = Server::start(vec![response("404 Not Found", b"0123456789")]);
        let mut op = declaration();
        op.cap = 4;
        let error = call(&server, &op, &["one"]).await.unwrap_err();
        assert_eq!(error.error().class(), crate::ErrorClass::NotFound);
        assert_eq!(error.error().api_error().unwrap().status(), Some(404));
    }

    #[tokio::test]
    async fn reflected_success_bearer_is_rejected_when_enabled() {
        let escaped = format!(r#"{{"id":"toy{}u002dtoken"}}"#, char::from(92));
        for body in [br#"{"id":"toy-token"}"#.as_slice(), escaped.as_bytes()] {
            let server = Server::start(vec![response("200 OK", body)]);
            let mut op = declaration();
            op.reflection = Reflection::Refuse;
            op.keep_status = true;
            let Err(failure) = call(&server, &op, &["one"]).await else {
                panic!("reflected response accepted");
            };
            assert_eq!(failure.error().class(), crate::ErrorClass::Api);
            assert_eq!(failure.error().http_status(), Some(StatusCode::OK));
        }
        let server = Server::start(vec![response("200 OK", br#"{"id":"toy-token"}"#)]);
        let mut op = declaration();
        op.reflection = Reflection::Redact;
        assert!(call(&server, &op, &["one"]).await.is_ok());
    }

    #[tokio::test]
    async fn rejects_escaped_bearer_with_invalid_ignored_string() {
        let body = format!(
            r#"{{"id":"one","ignored":"{}ud800","name":"toy{}u002dtoken"}}"#,
            char::from(92),
            char::from(92)
        );
        assert!(serde_json::from_slice::<serde_json::Value>(body.as_bytes()).is_err());
        let server = Server::start(vec![response("200 OK", body.as_bytes())]);
        let mut op = declaration();
        op.reflection = crate::wire::product::operation::Reflection::Refuse;
        op.no_output = true;
        assert!(call(&server, &op, &["one"]).await.is_err());
        let server = Server::start(vec![response(
            "200 OK",
            br#"{"id":"one","ignored":1e1000}"#,
        )]);
        assert!(call(&server, &op, &["one"]).await.is_ok());
    }

    #[tokio::test]
    async fn safe_error_omits_reflected_bearer() {
        let server = Server::start(vec![response(
            "403 Forbidden",
            br#"{"code":"Denied","message":"toy-token"}"#,
        )]);
        let error = call(&server, &declaration(), &["one"]).await.unwrap_err();
        assert_eq!(error.error().class(), crate::ErrorClass::PermissionDenied);
        let api = error.error().api_error().unwrap();
        assert_eq!(api.code(), "Denied");
        assert!(api.message() == "Forbidden");
    }

    #[tokio::test]
    async fn invalid_path_is_rejected_before_send() {
        let server = Server::start(vec![response("200 OK", br#"{"id":"one"}"#)]);
        let error = call(&server, &declaration(), &["bad_id"])
            .await
            .unwrap_err();
        assert_eq!(error.error().class(), crate::ErrorClass::InvalidInput);
        assert_eq!(server.requests(), 0);
        assert!(call(&server, &declaration(), &["one"]).await.is_ok());
    }

    #[tokio::test]
    async fn once_does_not_retry_503() {
        let server = Server::start(vec![
            response("503 Service Unavailable", b"{}"),
            response("200 OK", br#"{"id":"one"}"#),
        ]);
        assert!(call(&server, &declaration(), &["one"]).await.is_err());
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn write_redirect_is_refused() {
        let server = Server::start(vec![
            Response::Http {
                status: "302 Found".into(),
                headers: vec![
                    ("Location".into(), "/other".into()),
                    ("Content-Length".into(), "0".into()),
                ],
                body: Vec::new(),
            },
            response("200 OK", br#"{"id":"one"}"#),
        ]);
        let mut op = declaration();
        op.method = Method::POST;
        op.class = redirect::Classification::Write;
        op.retry = redirect::Retry::Repeatable;
        let error = call(&server, &op, &["one"]).await.unwrap_err();
        assert_eq!(
            error.write_dispatch(),
            crate::WriteDispatch::MayHaveBeenSent
        );
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn reported_redirect_keeps_the_status() {
        let failure = refused_redirect(true).await;
        let api = failure.error().api_error().unwrap();
        assert_eq!(failure.error().class(), crate::ErrorClass::Api);
        assert_eq!(api.status(), Some(302));
        assert_eq!(api.code(), "Moved");
        assert_eq!(api.message(), "moved elsewhere");
    }

    #[tokio::test]
    async fn unreported_redirect_drops_the_status() {
        let failure = refused_redirect(false).await;
        assert_eq!(failure.error().api_error().unwrap().status(), None);
    }

    async fn refused_redirect(report: bool) -> crate::Failure<Example> {
        let body = br#"{"code":"Moved","message":"moved elsewhere"}"#.to_vec();
        let server = Server::start(vec![Response::Http {
            status: "302 Found".into(),
            headers: vec![
                ("Location".into(), "/other".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body,
        }]);
        let op = Operation {
            no_redirect: true,
            report_redirect: report,
            ..declaration()
        };
        call(&server, &op, &["one"]).await.unwrap_err()
    }

    #[derive(Default, serde::Deserialize)]
    struct Wrapped {
        inner: Example,
    }
    impl Output for Wrapped {
        const SCHEMA: Shape<'static> = Shape::Object(&[crate::wire::strict_json::ShapeField {
            name: "inner",
            shape: Shape::Object(&[crate::wire::strict_json::ShapeField {
                name: "id",
                shape: Shape::Any,
            }]),
        }]);
    }
    #[test]
    fn nested_schema_rejects_sequence_form() {
        assert!(decode::<Wrapped>(br#"{"inner":["one"]}"#, false, 128).is_err());
        assert!(decode::<Wrapped>(br#"{"inner":{"id":"one","ID":"two"}}"#, false, 128).is_err());
        assert!(
            decode::<Wrapped>(
                br#"{"inner":{"id":"one"},"unknown":{"a":1,"a":2}}"#,
                false,
                128
            )
            .is_err()
        );
        let valid = decode::<Wrapped>(br#"{"inner":{"id":"one"}}"#, false, 128).unwrap();
        assert_eq!(valid.inner.id, "one");
    }

    #[test]
    fn struct_output_rejects_sequence_form() {
        assert!(decode::<Example>(br#"["one"]"#, false, 64).is_err());
        assert!(decode::<Example>(br#"{"id":"one"}"#, false, 64).is_ok());
    }

    #[test]
    fn rejects_duplicate_keys() {
        assert!(decode::<Example>(br#"{"id":"one","Id":"two"}"#, false, 64).is_err());
        assert!(decode::<Example>(br#"{"id":"one"}"#, false, 64).is_ok());
    }

    #[test]
    fn decodes_typed_response() {
        assert_eq!(
            decode::<Example>(br#"{"id":"one"}"#, false, 64),
            Ok(Example {
                id: "one".into(),
                ..Example::default()
            })
        );
    }
}
