use bytes::Bytes;
use http::{Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;

use super::Client;
use super::wire::{Family, Read, input_error};
use crate::model::wire::go_json;
use crate::wire::product::{
    evidence::Evidence,
    guard::{AcknowledgedId, SourceSet},
    operation::{Operation, Reflection, RouteAuth, execute_raw},
    options::{DispatchObservation, DispatchObserver, FailureRule, Options},
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json::{Shape, validate_canonical_shape};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

/// Monitor write failure identities.
#[derive(Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum WriteError {
    /// The channel validation endpoint rejected the supplied OTP.
    OtpRejected,
    /// The current check status does not support a toggle.
    UnexpectedStatus,
    /// The toggle may have acted, but no confirmation reached its target.
    StatusUnconfirmed,
}

crate::error::debug_record!(WriteError; OtpRejected, UnexpectedStatus, StatusUnconfirmed);

pub(super) struct Mutation {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) method: &'static Method,
    pub(super) success: &'static [StatusCode],
    pub(super) limit: usize,
    pub(super) keep_status: bool,
    pub(super) discard_ack: bool,
    pub(super) retry: Retry,
    pub(super) no_redirect: bool,
    pub(super) private: bool,
    pub(super) absence_message: Option<(&'static str, &'static str, &'static str)>,
    pub(super) fallback_absence: bool,
}

impl Mutation {
    pub(super) const fn standard(
        id: &'static str,
        route: &'static str,
        method: &'static Method,
    ) -> Self {
        Self {
            id,
            route,
            method,
            success: &[StatusCode::OK],
            limit: 8 << 20,
            keep_status: false,
            discard_ack: false,
            retry: Retry::Once,
            no_redirect: false,
            private: true,
            absence_message: None,
            fallback_absence: false,
        }
    }

    pub(super) fn error(
        &self,
        status: Option<u16>,
        code: &str,
        message: &str,
        evidence: &Evidence,
    ) -> Error {
        Read {
            id: self.id,
            route: self.route,
            limit: self.limit,
            family: Family::Plain { strict: false },
        }
        .error(status, code, message, false, evidence)
    }

    pub(super) fn invalid(&self, status: u16, evidence: &Evidence) -> Error {
        self.error(
            Some(status),
            "InvalidResponse",
            "response withheld because credential safety could not be confirmed",
            evidence,
        )
    }
}

pub(super) struct Reply {
    pub(super) status: u16,
    response: Box<Response>,
}

impl Reply {
    pub(super) fn is_empty(&self) -> bool {
        let empty = self.response.empty_body();
        #[cfg(any(test, feature = "test-support"))]
        if empty {
            self.response.record_projection(&());
        }
        empty
    }

    pub(super) fn decode<T: DeserializeOwned + crate::wire::product::operation::FlowOutput>(
        &self,
        mutation: &Mutation,
        shape: &Shape<'_>,
        evidence: &Evidence,
    ) -> Result<T, Error> {
        self.response
            .decode_monitor_write(|bytes| {
                let text = if bytes.is_empty() {
                    std::borrow::Cow::Borrowed(if matches!(shape, Shape::Object(_)) {
                        "{}"
                    } else {
                        "null"
                    })
                } else {
                    go_json(bytes)
                };
                let invalid = || {
                    Box::new(mutation.error(
                        None,
                        "",
                        "response failed to decode; body withheld",
                        evidence,
                    ))
                };
                let raw: &RawValue = serde_json::from_str(&text).map_err(|_| invalid())?;
                validate_canonical_shape(raw.get().as_bytes(), shape, raw.get().len())
                    .map_err(|_| Box::new(mutation.invalid(self.status, evidence)))?;
                let body = if raw.get() == "null" && matches!(shape, Shape::Object(_)) {
                    "{}"
                } else {
                    raw.get()
                };
                serde_json::from_str(body).map_err(|_| invalid())
            })
            .map_err(|error| *error)
    }

    pub(super) fn clean_receipt(&self) -> Option<crate::wire::product::guard::CleanReceipt<'_>> {
        self.response.clean_receipt()
    }

    pub(super) fn acknowledged_id(&self, id: &str) -> Result<Option<AcknowledgedId>, Error> {
        self.clean_receipt()
            .map(|receipt| receipt.bind_id(id))
            .transpose()
            .map_err(|error| *error)
    }
}

#[derive(Default)]
pub(super) struct SendGuard<'a> {
    pub(super) ids: &'a [&'a str],
    pub(super) sources: Option<&'a SourceSet>,
    pub(super) privacy: Option<&'a Evidence>,
    pub(super) dispatch: Option<DispatchObserver<'a>>,
    pub(super) target_lock: Option<&'a crate::wire::product::target_lock::TargetLock>,
}

impl Client {
    pub(super) fn write_evidence(
        &self,
        ctx: &RequestContext,
        operands: &[&str],
    ) -> Result<Evidence, Error> {
        super::credit_inputs(operands);
        let mut evidence = Evidence::for_write();
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| *error)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if operands.iter().any(|value| evidence.text_reflects(value)) {
            return Err(input_error("monitor request operand withheld".into()));
        }
        Ok(evidence)
    }

    pub(super) async fn mutate<T>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        path: &[&str],
        body: Option<&dyn SerializeBody>,
        evidence: &mut Evidence,
    ) -> Result<Reply, Failure<T>> {
        self.mutate_guarded(ctx, mutation, path, body, evidence, SendGuard::default())
            .await
    }

    pub(super) async fn mutate_guarded<T>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        path: &[&str],
        body: Option<&dyn SerializeBody>,
        evidence: &mut Evidence,
        guard: SendGuard<'_>,
    ) -> Result<Reply, Failure<T>> {
        if guard.privacy.is_some() && super::privacy::check_budget().is_err() {
            return Err(not_sent(super::privacy::privacy_limit(
                mutation.id,
                evidence,
            )));
        }
        let base = self
            .session
            .endpoints()
            .monitor
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let identifiers = if guard.ids.is_empty() {
            body.map_or(&[][..], SerializeBody::identifiers)
        } else {
            guard.ids
        };
        if path
            .iter()
            .chain(identifiers)
            .any(|segment| evidence.id_reflects(segment))
        {
            return Err(not_sent(input_error(
                "monitor request identifier withheld".into(),
            )));
        }
        let body = body
            .map(SerializeBody::encode)
            .transpose()
            .map_err(|_| {
                not_sent(input_error(
                    "monitor request body could not be encoded".into(),
                ))
            })?
            .map_or_else(Bytes::new, Bytes::from);
        let operation = Operation {
            id: mutation.id,
            template: mutation.route,
            method: (*mutation.method).clone(),
            class: Classification::Write,
            retry: mutation.retry,
            success: mutation.success,
            cap: mutation.limit,
            allow_recovery: !matches!(mutation.retry, Retry::Once),
            allow_empty: true,
            no_output: mutation.discard_ack,
            keep_status: mutation.keep_status,
            overflow_overrides_status: false,
            sensitive: mutation.private,
            raw_body: false,
            reflection: Reflection::Redact,
            no_redirect: mutation.no_redirect,
            report_redirect: mutation.no_redirect || matches!(mutation.retry, Retry::Once),
            retry_config: retry::Config::default(),
        };
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let empty = SourceSet::default();
        let response = execute_raw(
            runtime,
            base,
            &operation,
            &Options {
                failure_rule: if mutation.fallback_absence {
                    FailureRule::statuses(&FALLBACK_STATUSES, false)
                } else {
                    None
                },
                subordinate_write: mutation.route == super::channel_writes::VALIDATE_ROUTE,
                dispatch_observer: guard.dispatch.map(DispatchObservation),
                target_lock: guard.target_lock,
                identifier_values: identifiers,
                identifier_paths: identifier_paths(mutation),
                receipt_policy: crate::wire::product::guard::ReceiptPolicy::Transport,
                ..Options::with_sources(guard.sources.unwrap_or(&empty))
            },
            path,
            &[],
            RouteAuth::Bearer(self.session.bearer_source()),
            body,
            evidence,
        )
        .await
        .map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            Failure::new(
                error.screen_api(&|text| evidence.text_reflects(text)),
                None,
                dispatch,
            )
        })?;
        response
            .classify(
                mutation.id,
                mutation.success,
                (true, mutation.private, mutation.retry),
                true,
            )
            .map_err(|error| {
                let mut error = *error;
                if let (Some((resource, prefix, suffix)), [id]) = (mutation.absence_message, path) {
                    let target = crate::wire::product::absence::AbsenceRoute::global(
                        mutation.id,
                        "DELETE",
                        mutation.route,
                    );
                    error = response
                        .with_bad_request_absence(target, (prefix, suffix), id, error)
                        .classify_bad_request_absence(resource, id, evidence);
                }
                maybe_sent(screen_details(error, evidence))
            })?;
        Ok(Reply {
            status: response.status.as_u16(),
            response: Box::new(response),
        })
    }
}

const fn fallback_statuses() -> [StatusCode; 101] {
    let mut statuses = [StatusCode::BAD_REQUEST; 101];
    let mut index = 1;
    while index < statuses.len() {
        statuses[index] = match StatusCode::from_u16(499 + index as u16) {
            Ok(status) => status,
            Err(_) => StatusCode::BAD_REQUEST,
        };
        index += 1;
    }
    statuses
}

const FALLBACK_STATUSES: [StatusCode; 101] = fallback_statuses();

pub(super) fn fallback_sources(
    error: &Error,
    base: &crate::endpoint::Base,
    mutation: &Mutation,
    path: &[&str],
) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
    error.check_receipt_refusal()?;
    let Some(status) = error
        .api_error()
        .and_then(crate::ApiError::observed_response_status)
        .and_then(|status| StatusCode::from_u16(status).ok())
    else {
        return Ok(None);
    };
    let target = crate::wire::product::operation::RequestTarget::new(
        base,
        mutation.id,
        mutation.method.clone(),
        mutation.route,
        path,
        &[],
    )?;
    error.declared_failure_sources(status, &target, |_| true)
}

pub(super) struct GuardedBody<'a, T> {
    pub(super) value: &'a T,
    pub(super) ids: &'a [&'a str],
}
impl<T: Serialize + Send + Sync> SerializeBody for GuardedBody<'_, T> {
    fn identifiers(&self) -> &[&str] {
        self.ids
    }
    fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self.value)
    }
}

pub(super) trait SerializeBody: Send + Sync {
    fn identifiers(&self) -> &[&str] {
        &[]
    }
    fn encode(&self) -> Result<Vec<u8>, serde_json::Error>;
}
impl<T: Serialize + Send + Sync> SerializeBody for T {
    fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

fn identifier_paths(
    mutation: &Mutation,
) -> &'static [crate::wire::product::request_roles::IdentifierPath] {
    if mutation.route == super::channel_writes::VALIDATE_ROUTE {
        return &[&["ref"]];
    }
    match mutation.id {
        "monitor.CreateLogAlarm" | "monitor.UpdateLogAlarm" => {
            &[&["logProjectId"], &["inAlarm"], &["ok"]]
        }
        "monitor.CreateCheck" | "monitor.UpdateCheck" => &[
            &["locations"],
            &["notifications", "In-alarm"],
            &["notifications", "Up"],
            &["notifications", "Undetermined"],
        ],
        "monitor.CreateChannel" | "monitor.UpdateChannel" => &[&["otpCode"]],
        "monitor.CreateLogProject"
        | "monitor.CreateNotificationQuota"
        | "monitor.CreateSyntheticQuota" => &[&["packageId"]],
        _ => &[],
    }
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}
pub(super) fn maybe_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
}
pub(super) fn before_write<T>(failure: Failure<T>) -> Failure<T> {
    not_sent(failure.into_parts().0)
}

pub(super) fn screen_details(error: Error, evidence: &Evidence) -> Error {
    let mut error = error.screen_api(&|text| evidence.text_reflects(text));
    if error
        .detail::<String>()
        .is_some_and(|detail| evidence.text_reflects(detail))
    {
        error.remove_details::<String>(|detail| evidence.text_reflects(detail));
        let fixed = "monitor: request failed; details withheld";
        if !evidence.text_reflects(fixed) {
            error = error.with_outer_detail(fixed.to_owned());
        }
    }
    error
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use crate::wire::{
        product::{exit, operation::RefusedGuard},
        test_server::{Response, Server},
    };
    use crate::{Config, ConfigOptions, EndpointOverrides, Secret};

    #[test]
    fn fallback_rule_accepts_only_bad_request_and_server_errors() {
        let rule = FailureRule::statuses(&FALLBACK_STATUSES, false).unwrap();
        for status in 400..=599 {
            let code = StatusCode::from_u16(status).unwrap();
            assert_eq!(rule.permits(code), status == 400 || status >= 500);
        }
        assert!(!rule.permits_no_response());
    }

    #[tokio::test]
    async fn fallback_source_refuses_terminal_capture_failure() {
        let server = Server::start(vec![Response::Http {
            status: "400 Bad Request".into(),
            headers: vec![("Content-Length".into(), "2".into())],
            body: b"{}".to_vec(),
        }]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-initial"))
                .with_endpoint_overrides(EndpointOverrides {
                    monitor: Some(server.origin.clone()),
                    ..EndpointOverrides::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let mutation = Mutation {
            fallback_absence: true,
            retry: Retry::Repeatable,
            ..Mutation::standard("monitor.TestFallback", "fixture/{}", &Method::DELETE)
        };
        let base = client.session.endpoints().monitor.as_ref().unwrap();
        exit::scope(async {
            let mut evidence = Evidence::for_write();
            let error = client
                .mutate::<()>(
                    &RequestContext::new().0,
                    &mutation,
                    &["one"],
                    None,
                    &mut evidence,
                )
                .await
                .err()
                .unwrap()
                .into_parts()
                .0;
            assert!(
                fallback_sources(&error, base, &mutation, &["one"])
                    .unwrap()
                    .is_some()
            );
            assert!(
                fallback_sources(&error, base, &mutation, &["other"])
                    .unwrap()
                    .is_none()
            );
            let other_method = Mutation {
                fallback_absence: true,
                ..Mutation::standard("monitor.TestFallback", "fixture/{}", &Method::GET)
            };
            assert!(
                fallback_sources(&error, base, &other_method, &["one"])
                    .unwrap()
                    .is_none()
            );
            let refused = error
                .with_cause(Error::new(ErrorClass::InvalidInput).with_outer_detail(RefusedGuard));
            assert!(fallback_sources(&refused, base, &mutation, &["one"]).is_err());
        })
        .await;
    }

    #[tokio::test]
    async fn monitor_write_decode_ignores_dropped_fields() {
        use crate::monitor::wire::{Family, Read, ReadGuards};
        use crate::testing::{Product, flow_check_scope, with_write_loopback};
        use crate::wire::strict_json::ShapeField;
        #[derive(serde::Deserialize, serde::Serialize)]
        struct Ack {
            id: String,
        }
        const SHAPE: Shape<'static> = Shape::Object(&[ShapeField {
            name: "id",
            shape: Shape::Any,
        }]);
        let response = |status: &str, body: &str| Response::Http {
            status: status.into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let server = Server::start(vec![
            response(
                "200 OK",
                r#"{"id":"accepted-value","ignored":"independent-value"}"#,
            ),
            response("200 OK", "{}"),
            response("200 OK", "{}"),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-monitor-token"));
        let config = Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
        let client = Client::new(&config);
        let ctx = RequestContext::new().0;
        let (independent, known) = flow_check_scope(
            "monitor write projection",
            None,
            RequestContext::with_response_screening(async {
                let mut evidence = Evidence::for_write();
                let mutation = Mutation {
                    retry: Retry::NonIdempotent,
                    ..Mutation::standard("monitor.TestReceipt", "fixture", &Method::POST)
                };
                let body = serde_json::json!({});
                let reply = client
                    .mutate::<()>(&ctx, &mutation, &[], Some(&body), &mut evidence)
                    .await
                    .unwrap();
                let _: Ack = reply.decode(&mutation, &SHAPE, &evidence).unwrap();
                let read = Read {
                    id: "monitor.TestRead",
                    route: "fixture/{}",
                    limit: 1024,
                    family: Family::Plain { strict: true },
                };
                let independent = client
                    .read_status_projected(
                        &ctx,
                        &read,
                        (&["independent-value"], &[]),
                        &mut evidence,
                        ReadGuards::default(),
                        |_, _| Ok(()),
                    )
                    .await;
                let known = client
                    .read_status_projected(
                        &ctx,
                        &read,
                        (&["accepted-value"], &[]),
                        &mut evidence,
                        ReadGuards::default(),
                        |_, _| Ok(()),
                    )
                    .await;
                (independent, known)
            }),
        )
        .await;
        assert_eq!(server.requests(), 2);
        assert!(independent.is_ok());
        assert_eq!(
            known.err().unwrap().api_error().unwrap().code(),
            "ResponseSourceCheck"
        );
    }

    #[tokio::test]
    async fn dispatch_observer_stays_quiet_when_order_sources_refuse_a_retry() {
        use crate::monitor::wire::{Read, ReadGuards};
        use crate::testing::{Product, with_write_loopback};
        use crate::{CredentialsProvider, Token};
        use std::{
            future::Future,
            pin::Pin,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };

        const LATE: &str = "fixture-later-order-bearer";
        struct Provider(AtomicUsize);
        impl CredentialsProvider for Provider {
            fn token<'a>(
                &'a self,
                _: &'a RequestContext,
            ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
                Box::pin(async move {
                    let index = self.0.fetch_add(1, Ordering::SeqCst);
                    let value = if index >= 2 {
                        LATE
                    } else {
                        "fixture-first-order-bearer"
                    };
                    Ok(Token::new(Secret::new(value), None))
                })
            }
            fn invalidate<'a>(
                &'a self,
                _: &'a RequestContext,
                _: &'a Secret,
            ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
                Box::pin(async { Ok(()) })
            }
        }
        let response = |status: &str, body: &str| Response::Http {
            status: status.into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        for (body, requests, observed) in [(LATE, 2, 1), ("unrelated", 3, 2)] {
            let server = Server::start(vec![
                response("200 OK", &serde_json::json!({"noise": body}).to_string()),
                response("401 Unauthorized", ""),
                response("200 OK", "{}"),
            ]);
            let config = Config::new(with_write_loopback(
                Product::Monitor,
                ConfigOptions::default()
                    .with_region("hcm-3".into())
                    .with_credentials_provider(Arc::new(Provider(AtomicUsize::new(0)))),
                &server,
            ))
            .unwrap();
            let client = Client::new(&config);
            let (ctx, _) = RequestContext::new();
            exit::scope(async {
                let mut evidence = Evidence::for_write();
                let read = Read {
                    id: "monitor.TestOrder",
                    route: "fixture/offer",
                    limit: 1024,
                    family: Family::Plain { strict: true },
                };
                let (_, sources) = client
                    .read_source(
                        &ctx,
                        &read,
                        (&[], &[]),
                        &mut evidence,
                        ReadGuards::default(),
                        |_, _| Ok(()),
                    )
                    .await
                    .unwrap();
                let mutation = Mutation {
                    retry: Retry::Repeatable,
                    ..Mutation::standard(read.id, "fixture/order", &Method::POST)
                };
                let dispatches = AtomicUsize::new(0);
                let observer = |_: &crate::wire::product::evidence::SentCredentials,
                                _: Option<StatusCode>| {
                    dispatches.fetch_add(1, Ordering::SeqCst);
                };
                let result = client
                    .mutate_guarded::<()>(
                        &ctx,
                        &mutation,
                        &[],
                        None,
                        &mut evidence,
                        SendGuard {
                            sources: Some(&sources),
                            dispatch: Some(&observer),
                            ..SendGuard::default()
                        },
                    )
                    .await;
                assert_eq!(server.requests(), requests);
                assert_eq!(dispatches.load(Ordering::SeqCst), 2 * observed);
                if body == LATE {
                    let Err(failure) = result else {
                        panic!("order retry reached the peer")
                    };
                    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
                    assert!(failure.error().detail::<RefusedGuard>().is_some());
                } else {
                    assert!(result.is_ok());
                }
            })
            .await;
        }
    }

    #[tokio::test]
    async fn receipt_regression_monitor_binding_reports_the_cap_refusal() {
        let server = Server::start(vec![Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), "2".into())],
            body: b"{}".to_vec(),
        }]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-initial"))
                .with_endpoint_overrides(EndpointOverrides {
                    monitor: Some(server.origin.clone()),
                    ..EndpointOverrides::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        exit::scope(async {
            let mut evidence = Evidence::new();
            let _held: Vec<_> = (0..512)
                .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
                .collect();
            let op = Mutation {
                retry: Retry::NonIdempotent,
                ..Mutation::standard("monitor.TestReceipt", "fixture", &Method::POST)
            };
            let reply = client
                .mutate::<()>(&ctx, &op, &[], None, &mut evidence)
                .await
                .unwrap();
            let failure: Failure<()> = maybe_sent(reply.acknowledged_id("record-one").unwrap_err());
            assert!(failure.error().detail::<RefusedGuard>().is_some());
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        })
        .await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn empty_declared_monitor_requests_ignore_unrelated_dirty_receipts() {
        use crate::monitor::wire::{Family, Read};
        use crate::testing::{Product, with_write_loopback};

        const LATE: &str = "fixture-unrelated-dirty-monitor-bearer";
        let ok = || Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), "2".into())],
            body: b"{}".to_vec(),
        };
        let server = Server::start(vec![ok(), ok()]);
        let config = Config::new(with_write_loopback(
            Product::Monitor,
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new(LATE)),
            &server,
        ))
        .unwrap();
        let client = Client::new(&config);
        let (ctx, _) = RequestContext::new();
        exit::scope(async {
            let mut evidence = Evidence::for_write();
            let _held = evidence
                .retain_test_receipt("monitor.unrelated", LATE.as_bytes())
                .unwrap();
            let read = Read {
                id: "monitor.GetCheck",
                route: "vmonitor-uptime-manager/v1/uptimes/{}",
                limit: 1024,
                family: Family::Plain { strict: true },
            };
            client
                .read_projected(&ctx, &read, &["chk-1"], &[], &mut evidence, |_, _| Ok(()))
                .await
                .unwrap();
            let delete = Mutation {
                discard_ack: true,
                retry: Retry::Repeatable,
                ..Mutation::standard(
                    "monitor.DeleteCheck",
                    "vmonitor-uptime-manager/v1/uptimes/{}",
                    &Method::DELETE,
                )
            };
            client
                .mutate::<()>(&ctx, &delete, &["chk-1"], None, &mut evidence)
                .await
                .unwrap();
        })
        .await;
        assert_eq!(server.requests(), 2);
    }
}
