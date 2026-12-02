use bytes::Bytes;
use http::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use super::Client;
use crate::error::SafeText;
use crate::model::wire::go_json;
use crate::wire::product::options::PathIds;
use crate::wire::product::{
    evidence::Evidence,
    operation::{self, Operation, RouteAuth, execute_raw},
    options::Options,
    redirect::{Classification, Retry},
    retry,
};
use crate::wire::strict_json::{FieldNames, Shape, ShapeFailure, response_shape};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

#[derive(Clone, Copy)]
pub(super) enum Family {
    Plain { strict: bool },
    Dashboard,
    CheckAlarm,
    Quota { no_redirect: bool },
}

#[derive(Debug)]
pub(super) struct ResponseReadFailure;

impl crate::error::DetailValue for ResponseReadFailure {}

pub(crate) fn response_read_failure(error: Error, safe: Error) -> Error {
    let safe = safe.with_outer_detail(ResponseReadFailure);
    let class = error.class();
    if matches!(class, ErrorClass::Cancelled | ErrorClass::DeadlineExceeded) {
        Error::new(class).with_cause(safe.with_cause(error))
    } else {
        safe
    }
}

pub(super) struct Read {
    pub(super) id: &'static str,
    pub(super) route: &'static str,
    pub(super) limit: usize,
    pub(super) family: Family,
}

impl Read {
    fn no_redirect(&self) -> bool {
        match self.family {
            Family::Dashboard => true,
            Family::Plain { .. } | Family::CheckAlarm => false,
            Family::Quota { no_redirect } => no_redirect,
        }
    }

    pub(super) fn invalid(&self, evidence: &Evidence) -> Error {
        let message = match self.family {
            Family::Plain { .. } => "response failed to decode; body withheld",
            Family::Dashboard => "vMonitor response withheld",
            Family::Quota { .. } => "quota response had invalid structure",
            Family::CheckAlarm => "check alarm response rejected; body withheld",
        };
        self.error(Some(200), "InvalidResponse", message, false, evidence)
    }

    pub(super) fn decode_failed(&self, evidence: &Evidence) -> Error {
        self.error(
            None,
            "",
            &format!("{}: request failed: response failed to decode", self.id),
            false,
            evidence,
        )
    }

    pub(super) fn error(
        &self,
        status: Option<u16>,
        code: &str,
        message: &str,
        retryable: bool,
        evidence: &Evidence,
    ) -> Error {
        evidence.screen_error(Error::from_api(ApiError::new(
            self.id,
            status,
            SafeText::new(code, &[]),
            SafeText::new(message, &[]),
            retryable,
        )))
    }

    fn failure(&self, error: Error, evidence: &Evidence) -> Error {
        if matches!(self.family, Family::Plain { .. }) {
            return evidence.screen_error(error);
        }
        let api = error.api_error();
        let status = api.and_then(ApiError::observed_status);
        if error.is_body_too_large() {
            if matches!(self.family, Family::Quota { .. })
                && error.detail::<operation::RefusedGuard>().is_some()
                && let Some(status) = error.http_status().filter(|status| status.as_u16() >= 400)
            {
                let status = status.as_u16();
                return self.request_failed(
                    Some(status),
                    matches!(status, 429 | 502 | 503 | 504),
                    evidence,
                );
            }
            return if matches!(self.family, Family::Dashboard) && status != Some(200) {
                Error::bare_body_limit()
            } else {
                self.overflow(status, evidence)
            };
        }
        if matches!(self.family, Family::Quota { .. } | Family::CheckAlarm)
            && operation::is_active_transport_failure(&error)
        {
            return response_read_failure(error, self.request_failed(status, false, evidence));
        }
        if matches!(self.family, Family::Quota { .. } | Family::CheckAlarm) && status.is_some() {
            return self
                .request_failed(status, api.is_some_and(ApiError::retryable), evidence)
                .retain_status_visibility(api);
        }
        if matches!(self.family, Family::Dashboard) && status.is_none()
            || error.class() != ErrorClass::Api
            || api.is_none()
        {
            return evidence.screen_error(error);
        }
        self.request_failed(status, api.is_some_and(ApiError::retryable), evidence)
    }

    fn overflow(&self, status: Option<u16>, evidence: &Evidence) -> Error {
        let (code, message) = match self.family {
            Family::Plain { .. } => ("", "transport: response body exceeds limit"),
            Family::Dashboard => ("", "vMonitor response withheld"),
            Family::Quota { .. } => ("ResponseTooLarge", "quota response exceeded size limit"),
            Family::CheckAlarm => (
                "ResponseLimitExceeded",
                "check alarm response exceeds safety limit",
            ),
        };
        self.error(status, code, message, false, evidence)
            .with_body_too_large()
    }

    fn request_failed(&self, status: Option<u16>, retryable: bool, evidence: &Evidence) -> Error {
        let (code, message) = match self.family {
            Family::Plain { .. } => ("", "response failed to decode; body withheld"),
            Family::Dashboard => ("", "vMonitor response withheld"),
            Family::CheckAlarm | Family::Quota { .. } => (
                if status.is_some_and(|status| status >= 400) {
                    ""
                } else {
                    "InvalidResponse"
                },
                match self.family {
                    Family::Quota { .. } => "quota response withheld",
                    _ => "check alarm request failed; response withheld",
                },
            ),
        };
        self.error(status, code, message, retryable, evidence)
    }
}

pub(super) type CredentialObserver<'a> = &'a (
        dyn Fn(&crate::wire::product::evidence::SentCredentials, bool) -> Result<(), Error> + Sync
    );

#[derive(Default)]
pub(super) struct ReadGuards<'a> {
    pub(super) accept_not_found: bool,
    pub(super) recheck_guards: bool,
    pub(super) receipt_class: crate::wire::product::guard::ReceiptClass,
    pub(super) observe: Option<CredentialObserver<'a>>,
}

impl ReadGuards<'_> {
    pub(super) fn page() -> Self {
        Self {
            receipt_class: crate::wire::product::guard::ReceiptClass::Page,
            ..Self::default()
        }
    }
}

impl Client {
    pub(super) async fn read(
        &self,
        ctx: &RequestContext,
        read: &Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
    ) -> Result<Box<RawValue>, Error> {
        self.read_status(ctx, read, path, query, evidence, false)
            .await
            .map(|(_, raw, _, _)| raw)
    }

    pub(super) async fn read_status(
        &self,
        ctx: &RequestContext,
        read: &Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        accept_not_found: bool,
    ) -> Result<
        (
            StatusCode,
            Box<RawValue>,
            Option<crate::wire::product::absence::CleanAbsence>,
            usize,
        ),
        Error,
    > {
        self.read_status_projected(
            ctx,
            read,
            (path, query),
            evidence,
            ReadGuards {
                accept_not_found,
                ..ReadGuards::default()
            },
            |raw, _| Ok(raw),
        )
        .await
    }

    pub(super) async fn read_projected<T>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        project: impl FnOnce(Box<RawValue>, &Evidence) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.read_status_projected(
            ctx,
            read,
            (path, query),
            evidence,
            ReadGuards::default(),
            project,
        )
        .await
        .map(|(_, value, _, _)| value)
    }

    pub(super) async fn read_status_guarded(
        &self,
        ctx: &RequestContext,
        read: &Read,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
    ) -> Result<
        (
            StatusCode,
            Box<RawValue>,
            Option<crate::wire::product::absence::CleanAbsence>,
            usize,
        ),
        Error,
    > {
        self.read_status_projected(ctx, read, (path, query), evidence, guards, |raw, _| Ok(raw))
            .await
    }

    pub(super) async fn read_status_projected<T>(
        &self,
        ctx: &RequestContext,
        read: &Read,
        (path, query): (&[&str], &[(&str, &str)]),
        evidence: &mut Evidence,
        guards: ReadGuards<'_>,
        project: impl FnOnce(Box<RawValue>, &Evidence) -> Result<T, Error>,
    ) -> Result<
        (
            StatusCode,
            T,
            Option<crate::wire::product::absence::CleanAbsence>,
            usize,
        ),
        Error,
    > {
        let base = self
            .session
            .endpoints()
            .monitor
            .as_ref()
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| *error)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if path.iter().any(|segment| evidence.id_reflects(segment)) {
            return Err(Error::new(ErrorClass::InvalidInput));
        }
        let operation = Operation {
            id: read.id,
            template: read.route,
            method: Method::GET,
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: if guards.accept_not_found {
                &[StatusCode::OK, StatusCode::NOT_FOUND]
            } else {
                &[StatusCode::OK]
            },
            cap: read.limit,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: !matches!(read.family, Family::Plain { .. }),
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: read.no_redirect(),
            report_redirect: read.no_redirect(),
            retry_config: retry::Config::default(),
        };
        let observe = |credentials: &crate::wire::product::evidence::SentCredentials| {
            guards
                .observe
                .and_then(|observe| observe(credentials, !path.is_empty()).err())
                .map(Box::new)
        };
        let result = execute_raw(
            runtime,
            base,
            &operation,
            &Options {
                recheck_guards: guards.recheck_guards,
                receipt_class: guards.receipt_class,
                attempt_check: guards
                    .observe
                    .map(|_| crate::wire::product::options::AttemptCheck(&observe)),
                identifier_query_keys: if read.route == "vmonitor-api/api/v1/statistics/synthetics"
                {
                    &["alarm", "dimensions"]
                } else {
                    &[]
                },
                ..Options::DEFAULT
            },
            path,
            query,
            RouteAuth::Bearer(self.session.bearer_source()),
            Bytes::new(),
            evidence,
        )
        .await;
        let reply = match result {
            Ok(reply) => reply,
            Err(failure) => {
                let error = failure.into_parts().0;
                let terminal = operation::TerminalGuardRedirect::is_in(&error);
                return Err(operation::TerminalGuardRedirect::mark(
                    read.failure(error, evidence),
                    terminal,
                ));
            }
        };
        let absence = reply
            .clean_absence()
            .map_err(|refusal| evidence.screen_error(*refusal))?;
        if !operation.success.contains(&reply.status) {
            if matches!(read.family, Family::Plain { .. }) {
                return Err(reply
                    .classify(
                        read.id,
                        operation.success,
                        (true, false, operation.retry),
                        false,
                    )
                    .err()
                    .map_or_else(
                        || read.invalid(evidence),
                        |error| evidence.screen_error(*error),
                    ));
            }
            let retryable = matches!(reply.status.as_u16(), 429 | 502 | 503 | 504);
            let error = read.request_failed(Some(reply.status.as_u16()), retryable, evidence);
            return Err(reply.with_terminal_guard_redirect(error.with_clean_absence(absence)));
        }
        if reply.status != StatusCode::OK && absence.is_none() {
            return Err(read.error(
                Some(reply.status.as_u16()),
                "InvalidResponse",
                "quota response withheld",
                false,
                evidence,
            ));
        }
        if reply.empty_body() && matches!(read.family, Family::CheckAlarm) {
            return Err(read.invalid(evidence));
        }
        if reply.empty_body() && matches!(read.family, Family::Quota { .. }) {
            let status = reply.status.as_u16();
            let code = if absence.is_some() {
                "NotFound"
            } else {
                "InvalidResponse"
            };
            return Err(read
                .error(
                    Some(status),
                    code,
                    "quota response had invalid structure",
                    false,
                    evidence,
                )
                .with_clean_absence(absence));
        }
        let (raw, value_len) = reply
            .decode_projection(|body| {
                if crate::wire::product::response::active_budget()
                    .is_some_and(|budget| !budget.charge(body.len().saturating_mul(4)))
                {
                    return Err(Box::new(read.invalid(evidence)));
                }
                let text =
                    if body.is_empty() && matches!(read.family, Family::Plain { strict: false }) {
                        std::borrow::Cow::Borrowed("null")
                    } else {
                        go_json(body)
                    };
                let raw = serde_json::from_str(&text).map_err(|_| {
                    Box::new(match read.family {
                        Family::Plain { .. } => read.decode_failed(evidence),
                        Family::Dashboard => read.invalid(evidence),
                        Family::Quota { .. } if absence.is_some() => read
                            .error(
                                Some(reply.status.as_u16()),
                                "NotFound",
                                "quota response withheld",
                                false,
                                evidence,
                            )
                            .with_clean_absence(absence.clone()),
                        Family::CheckAlarm | Family::Quota { .. } => {
                            read.request_failed(Some(reply.status.as_u16()), false, evidence)
                        }
                    })
                })?;
                let value = project(raw, evidence).map_err(Box::new)?;
                Ok((value, body.trim_ascii().len()))
            })
            .map_err(|error| *error)?;
        Ok((reply.status, raw, absence, value_len))
    }
}

pub(super) fn decode_typed<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
) -> Result<T, Error> {
    let failure = || match read.family {
        Family::CheckAlarm => read.request_failed(Some(200), false, evidence),
        _ => read.decode_failed(evidence),
    };
    decode_with(raw, shape, read, evidence, failure)
}

pub(super) fn decode_projected<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
) -> Result<T, Error> {
    decode_with(raw, shape, read, evidence, || read.invalid(evidence))
}

fn decode_with<T: DeserializeOwned>(
    raw: &RawValue,
    shape: &Shape<'_>,
    read: &Read,
    evidence: &Evidence,
    decode_error: impl Fn() -> Error,
) -> Result<T, Error> {
    response_shape(raw, shape, FieldNames::Canonical).map_err(|failure| match failure {
        ShapeFailure::Field => read.invalid(evidence),
        ShapeFailure::Type => decode_error(),
    })?;
    serde_json::from_str(raw.get()).map_err(|_| decode_error())
}

pub(super) fn nullable_rows<'de, D, T>(decoder: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    use serde::Deserialize;
    Option::<Vec<Option<T>>>::deserialize(decoder)
        .map(|rows| rows.map(|rows| rows.into_iter().map(Option::unwrap_or_default).collect()))
}

pub(super) fn failure<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotAWrite)
}

pub(super) fn input_error(text: String) -> Error {
    Error::new(ErrorClass::InvalidInput).with_outer_detail(text)
}

pub(super) fn requires_failure<T>(op: &str, field: &str) -> Failure<T> {
    failure(input_error(format!(
        "vngcloud: invalid input: {op} requires {field}"
    )))
}

pub(super) fn path_id_failure<T>(op: &str, field: &str) -> Failure<T> {
    failure(input_error(format!(
        "vngcloud: invalid input: {op} requires {field} to match ^[A-Za-z0-9-]+$"
    )))
}

pub(super) fn check_path_id<T>(op: &str, field: &str, value: &str) -> Result<(), Failure<T>> {
    if value.is_empty() {
        return Err(requires_failure(op, field));
    }
    if !PathIds::Strict.allows(value) {
        return Err(path_id_failure(op, field));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::testing::Server;
    use crate::{Config, ConfigOptions, EndpointOverrides, RequestContext, Secret};

    #[tokio::test]
    async fn dashboard_oversized_redirect_keeps_the_bare_limit_error() {
        let server = Server::start(vec![Server::oversized("302 Found")]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-dashboard-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    monitor: Some(server.origin.clone()),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let (ctx, _) = RequestContext::new();
        let failure = crate::monitor::Client::new(&config)
            .list_dashboards(&ctx, Default::default())
            .await
            .unwrap_err();
        assert!(failure.error().is_body_too_large());
        assert!(failure.error().api_error().is_none());
        assert_eq!(
            failure.error().to_string(),
            "transport: response body exceeds limit"
        );
    }

    #[tokio::test]
    async fn monitor_active_interruptions_keep_the_service_envelope() {
        use crate::quote::request::{self, Product, Request};
        use crate::testing::{Response, ResponseBodyClock};
        use crate::{ErrorClass, monitor};
        use std::{sync::Arc, time::Duration};

        let mut mismatches = Vec::new();
        for (op, message) in [
            (
                "monitor.GetCheckAlarm",
                "check alarm request failed; response withheld",
            ),
            (
                "monitor.QuoteCreateSyntheticQuota",
                "quota response withheld",
            ),
        ] {
            for end in [ErrorClass::Cancelled, ErrorClass::DeadlineExceeded] {
                for stage in ["headers", "body", "backoff"] {
                    let clock = Arc::new(ResponseBodyClock::new());
                    let (head, request_sent) = tokio::sync::oneshot::channel();
                    let response = match stage {
                        "body" => Response::Stall(head, 10),
                        "backoff" => Response::Http {
                            status: "429 Too Many Requests".into(),
                            headers: vec![
                                ("Retry-After".into(), "1".into()),
                                ("Content-Length".into(), "0".into()),
                            ],
                            body: Vec::new(),
                        },
                        _ => Response::StallBeforeHead(head),
                    };
                    let server = Server::start(vec![response]);
                    let config = Config::new(
                        ConfigOptions::default()
                            .with_region("hcm-3".into())
                            .with_static_token(Secret::new("toy-monitor-token"))
                            .with_clock(clock.clone())
                            .with_endpoint_overrides(EndpointOverrides {
                                monitor: Some(server.origin.clone()),
                                ..Default::default()
                            }),
                    )
                    .unwrap();
                    config
                        .session()
                        .set_test_product_root(server.root_der.clone());
                    let (ctx, cancel) = RequestContext::new();
                    let work = async {
                        if op == "monitor.GetCheckAlarm" {
                            monitor::Client::new(&config)
                                .get_check_alarm(&ctx, monitor::GetCheckAlarmInput::new("check-1"))
                                .await
                                .unwrap_err()
                                .into_parts()
                                .0
                        } else {
                            *request::exchange(
                                config.session(),
                                &ctx,
                                &mut super::Evidence::new(),
                                Request {
                                    operation: op,
                                    template: "billing-api/v2/synthetic/prices/created-price",
                                    product: Product::Monitor {
                                        identifiers: &[],
                                        no_redirect: true,
                                    },
                                    body: Some(&serde_json::json!({})),
                                    path: &[],
                                    query: &[],
                                },
                                None,
                            )
                            .await
                            .unwrap_err()
                        }
                    };
                    let interrupt = async {
                        match stage {
                            "body" => clock.started().await,
                            "backoff" => clock.wait_for_one_second_retry().await,
                            _ => request_sent.await.unwrap(),
                        }
                        if end == ErrorClass::Cancelled {
                            cancel.cancel();
                        } else {
                            clock.advance(Duration::from_secs(120));
                        }
                    };
                    let (error, ()) = tokio::time::timeout(Duration::from_secs(60), async {
                        tokio::join!(work, interrupt)
                    })
                    .await
                    .unwrap();
                    if error.class() != end
                        || !error.has_identity(end)
                        || !error.api_error().is_some_and(|api| {
                            (api.operation(), api.status(), api.code(), api.message())
                                == (op, None, "InvalidResponse", message)
                        })
                    {
                        mismatches.push((op, end, stage));
                    }
                    assert_eq!(server.requests(), 1);
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "unexpected interruption outcomes: {mismatches:?}"
        );
    }

    #[tokio::test]
    async fn quota_cancellation_during_tls_keeps_the_service_envelope() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-monitor-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    monitor: Some(format!("https://{address}")),
                    ..Default::default()
                }),
        )
        .unwrap();
        let (ctx, cancel) = RequestContext::new();
        let client = crate::monitor::Client::new(&config);
        let work = client.list_synthetic_packages(&ctx, crate::monitor::ListSyntheticPackagesInput);
        tokio::pin!(work);
        let handshake = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.read_exact(&mut [0]).await.unwrap();
            stream
        };
        let stream = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            tokio::select! { stream = handshake => stream, _ = &mut work => panic!("request ended before TLS cancellation") }
        }).await.unwrap();
        cancel.cancel();
        let failure = work.await.unwrap_err();
        drop(stream);
        let error = failure.error();
        assert!(error.has_identity(crate::ErrorClass::Cancelled));
        let api = error.api_error().unwrap();
        assert_eq!(
            (api.operation(), api.status(), api.code(), api.message()),
            (
                "monitor.ListSyntheticPackages",
                None,
                "InvalidResponse",
                "quota response withheld"
            )
        );
    }

    mod remaining {
        use super::super::{Family, Read, failure};
        use crate::testing::{Product, Response, Server, with_product_loopback};
        use crate::wire::product::{evidence::Evidence, exit, sender::SentCredentials};
        use crate::{
            Config, ConfigOptions, ErrorClass, Failure, RequestContext, Secret, WriteDispatch,
        };

        fn canary(index: usize) -> Secret {
            Secret::new(format!(
                "toy-monitor-{index:04}-{}{index:08x}",
                "x".repeat(90)
            ))
        }

        async fn read_at_credential_limit(
            prior: usize,
            bearer: Secret,
            response: Response,
        ) -> (Failure<()>, usize, bool) {
            let server = Server::start(vec![response]);
            let options = ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(bearer);
            let client = crate::monitor::Client::new(
                &Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap(),
            );
            let read = Read {
                id: "monitor.ListCheckAlarmHistory",
                route: "test",
                limit: 16,
                family: Family::CheckAlarm,
            };
            let (ctx, _) = RequestContext::new();
            exit::scope(async {
                let mut credentials = SentCredentials::default();
                for i in 0..prior {
                    let bearer = canary(i);
                    credentials.record_bearer(&bearer);
                    credentials
                        .record_wire(&Secret::new(format!("Bearer {}", bearer.expose_secret())));
                }
                assert!(
                    exit::current_index()
                        .unwrap()
                        .admit(&credentials, false)
                        .is_some()
                );
                let mut evidence = Evidence::from_credentials(&credentials);
                let result: Result<(), Failure<()>> = exit::finish!("", async {
                    client
                        .read(&ctx, &read, &[], &[], &mut evidence)
                        .await
                        .map(|_| ())
                        .map_err(failure)
                });
                (
                    result.unwrap_err(),
                    server.requests(),
                    exit::admission_exhausted(),
                )
            })
            .await
        }

        fn oversized(status: &str) -> Response {
            Response::Http {
                status: status.into(),
                headers: vec![("Content-Length".into(), "64".into())],
                body: vec![b'x'; 64],
            }
        }

        #[tokio::test]
        async fn check_alarm_failed_request_retains_safe_status_at_credential_limit() {
            let (failure, requests, exhausted) =
                read_at_credential_limit(255, canary(255), oversized("404 Not Found")).await;
            assert_eq!(requests, 1);
            assert!(!exhausted);
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
            let api = failure.error().api_error().unwrap();
            assert_eq!(api.status(), Some(404));
            assert_eq!(api.code(), "NotFound");
            assert_eq!(
                api.message(),
                "check alarm request failed; response withheld"
            );
        }

        #[tokio::test]
        async fn check_alarm_limit_screens_observed_status_against_credentials() {
            let (failure, requests, exhausted) =
                read_at_credential_limit(255, Secret::new("404"), oversized("404 Not Found")).await;
            assert_eq!(requests, 1);
            assert!(!exhausted);
            let api = failure.error().api_error().unwrap();
            assert_eq!(api.observed_status(), Some(404));
            assert_eq!(api.status(), None);
        }

        #[tokio::test]
        async fn check_alarm_limit_distinguishes_overflow_and_truncated_body() {
            for (response, expected) in [
                (oversized("200 OK"), Some(200)),
                (
                    Response::RawClose(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{}"
                            .to_vec(),
                    ),
                    None,
                ),
            ] {
                let (failure, requests, exhausted) =
                    read_at_credential_limit(255, canary(255), response).await;
                assert_eq!(requests, 1);
                assert!(!exhausted);
                assert_eq!(failure.error().api_error().unwrap().status(), expected);
                assert_eq!(failure.error().is_body_too_large(), expected.is_some());
            }
        }

        #[tokio::test]
        async fn check_alarm_refuses_the_257th_credential_before_dispatch() {
            let (failure, requests, exhausted) =
                read_at_credential_limit(256, canary(256), oversized("404 Not Found")).await;
            assert_eq!(requests, 0);
            assert!(exhausted);
            assert_eq!(failure.error().class(), ErrorClass::Api);
            assert_eq!(
                failure.error().api_error().unwrap().code(),
                "InvalidResponse"
            );
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
        }
    }
}
