use super::{Client, Instance};
use crate::config::session::AuthKind;
use crate::endpoint::Base;
use crate::error::SafeText;
use crate::wire::product::guard::{
    ConfirmationTarget, SourceSet, decide_with_sources, guarded_poll,
};
use crate::wire::product::{
    evidence::Evidence,
    operation::{self, Operation, Output},
    options::Options,
    redirect::{Classification, Retry},
    retry,
};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::Value;
use std::{task::Poll, time::Duration};

const POLL_INTERVAL: Duration = Duration::from_secs(10);
const POLL_BOUND: Duration = Duration::from_secs(30 * 60);

pub(super) enum Settlement {
    NotSettled(&'static str),
    ReadFailed(&'static str, Box<Error>),
    Failed,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    pub(super) fn write_provenance<O>(&self) -> Result<(), Failure<O>> {
        let current = self.session.endpoints();
        let default = self.session.default_endpoints();
        let same_base = |current: &Option<Base>, default: &Option<Base>| {
            current.as_ref().map(Base::configured_url) == default.as_ref().map(Base::configured_url)
        };
        let trusted = self.session.auth_kind() == AuthKind::IamUser
            && self.session.uses_default_auth_endpoints()
            && same_base(&current.database, &default.database);
        #[cfg(any(test, feature = "test-support"))]
        let trusted = trusted
            || self
                .session
                .is_write_fixture(crate::testing::Product::Database);
        let vserver_trusted = same_base(&current.vserver, &default.vserver);
        #[cfg(test)]
        let vserver_trusted = vserver_trusted
            || (self
                .session
                .is_write_fixture(crate::testing::Product::Database)
                && self
                    .session
                    .is_write_fixture(crate::testing::Product::Vserver));
        if self.supported_region && trusted && vserver_trusted {
            return Ok(());
        }
        Err(not_sent(local_error(
            ErrorClass::InvalidConfig,
            "InvalidConfig",
            "vngcloud: invalid config: database writes require hcm-3, SDK IAM-user login, and default endpoints",
        )))
    }

    pub(super) async fn send_write<T: Output>(
        &self,
        ctx: &RequestContext,
        operation: &Operation,
        options: &Options<'_>,
        path: &[&str],
        body: Bytes,
        evidence: &mut Evidence,
    ) -> Result<T, Failure<T>> {
        let session = &self.session;
        let base = session
            .endpoints()
            .database
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        operation::execute_with_evidence(
            runtime,
            base,
            operation,
            options,
            path,
            &[],
            session.bearer_source(),
            body,
            evidence,
        )
        .await
        .map(|(_, output)| output)
    }

    pub(super) async fn poll_instance<T>(
        &self,
        context: &RequestContext,
        target: ConfirmationTarget<'_>,
        initial_sources: SourceSet,
        evidence: &mut Evidence,
        interrupted: Settlement,
        check: impl FnMut(Option<Instance>) -> Poll<Result<T, Settlement>>,
    ) -> Result<T, Settlement> {
        self.poll_instance_inner(
            context,
            target,
            initial_sources,
            evidence,
            (interrupted, None, true),
            check,
        )
        .await
    }

    pub(super) async fn poll_instance_locked<T>(
        &self,
        context: &RequestContext,
        target: ConfirmationTarget<'_>,
        initial_sources: SourceSet,
        evidence: &mut Evidence,
        (interrupted, target_lock): (
            Settlement,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        check: impl FnMut(Option<Instance>) -> Poll<Result<T, Settlement>>,
    ) -> Result<T, Settlement> {
        self.poll_instance_inner(
            context,
            target,
            initial_sources,
            evidence,
            (interrupted, target_lock, false),
            check,
        )
        .await
    }

    async fn poll_instance_inner<T>(
        &self,
        context: &RequestContext,
        target: ConfirmationTarget<'_>,
        initial_sources: SourceSet,
        evidence: &mut Evidence,
        (interrupted, target_lock, decision): (
            Settlement,
            Option<&crate::wire::product::target_lock::TargetLock>,
            bool,
        ),
        mut check: impl FnMut(Option<Instance>) -> Poll<Result<T, Settlement>>,
    ) -> Result<T, Settlement> {
        let clock = self.session.clock();
        let deadline = clock.monotonic_now() + POLL_BOUND;
        let ctx = context.child_with_deadline(deadline);
        let target_sources = match target {
            ConfirmationTarget::Explicit(_) => SourceSet::default(),
            ConfirmationTarget::Acknowledged(id) => id.sources(),
        };
        let stable = initial_sources.clone();
        let mut carried = initial_sources;
        let mut identities = SourceSet::default();
        guarded_poll!(evidence, {
            if ctx.check(clock).is_some() {
                break;
            }
            let refusal = |error| match &interrupted {
                Settlement::NotSettled(reason) | Settlement::ReadFailed(reason, _) => {
                    Settlement::ReadFailed(reason, error)
                }
                Settlement::Failed => Settlement::Failed,
            };
            let id = target.checked(evidence).map_err(refusal)?;
            let mut sources = target_sources.clone();
            sources.extend(&carried);
            sources.extend(&identities);
            if target_lock.is_some() {
                sources.extend(&stable);
            }
            let result = if decision {
                let (result, identity) = self
                    .decision_poll(&ctx, id, &sources, evidence)
                    .await
                    .map_err(refusal)?;
                identities.extend(&identity);
                sources.extend(&identity);
                result
            } else {
                self.get_instance_source_locked::<()>(&ctx, id, &sources, evidence, target_lock)
                    .await
            };
            target.checked(evidence).map_err(refusal)?;
            let (instance, next_carried) = match result {
                Ok(guarded) => {
                    let current = guarded.sources().map_err(refusal)?.clone();
                    sources.extend(&current);
                    let instance = guarded.into_checked(evidence).map_err(refusal)?;
                    (Some(instance), current)
                }
                Err(failure) => {
                    let route = crate::wire::product::absence::AbsenceRoute::global(
                        "GetDatabaseInstance",
                        "GET",
                        "vdb-relational/v1/database-instances/id/{}",
                    );
                    let absence = if matches!(target, ConfirmationTarget::Explicit(_)) {
                        failure.error().database_absence_sources(route, &[id])
                    } else {
                        failure.error().absence_sources(route, &[id])
                    };
                    let absence = match absence {
                        Ok(Some(absence)) => absence,
                        Ok(None) => return Err(refusal(Box::new(failure.into_parts().0))),
                        Err(guard) => {
                            return Err(refusal(guard.into_error(failure.into_parts().0)));
                        }
                    };
                    sources.extend(&absence);
                    (None, absence)
                }
            };
            if ctx.check(clock).is_some() {
                break;
            }
            let outcome =
                decide_with_sources(evidence, &sources, |_| check(instance)).map_err(refusal)?;
            if let Poll::Ready(result) = outcome {
                return result;
            }
            carried = next_carried;
            let wake = clock.monotonic_now() + POLL_INTERVAL;
            ctx.child_with_deadline(wake).wait(clock).await;
        });
        Err(interrupted)
    }
}

pub(super) fn local_error(class: ErrorClass, code: &str, message: &str) -> Error {
    Error::new(class).with_cause(api_error("", None, code, message, false))
}

pub(super) fn api_error(
    operation: &'static str,
    status: Option<u16>,
    code: &str,
    message: &str,
    retryable: bool,
) -> Error {
    Error::from_api(ApiError::new(
        operation,
        status,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        retryable,
    ))
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn preflight<T, O>(failure: Failure<T>, operation: &'static str) -> Failure<O> {
    let (error, _, _) = failure.into_parts();
    if error.class() == ErrorClass::InvalidInput
        && error
            .api_error()
            .is_none_or(|api| api.observed_status().is_none())
    {
        return not_sent(error);
    }
    if let Some(api) = error.api_error()
        && api.code() == "InvalidResponse"
    {
        return not_sent(api_error(
            operation,
            api.status(),
            api.code(),
            api.message(),
            api.retryable(),
        ));
    }
    not_sent(safe_rejection(
        operation,
        &error,
        "request failed; response withheld",
    ))
}

pub(super) fn safe_rejection(operation: &'static str, error: &Error, message: &str) -> Error {
    let api = error.api_error();
    let status = api.and_then(ApiError::status);
    let retryable = api.is_some_and(ApiError::retryable);
    let safe = api_error(operation, status, "", message, retryable);
    for class in [
        ErrorClass::Cancelled,
        ErrorClass::DeadlineExceeded,
        ErrorClass::Auth,
        ErrorClass::PermissionDenied,
        ErrorClass::NotFound,
        ErrorClass::RateLimited,
    ] {
        if error.has_class(class) {
            return safe.with_cause(Error::new(class));
        }
    }
    safe
}

pub(super) fn rejection<T, O>(failure: Failure<T>, operation: &'static str) -> Option<Failure<O>> {
    let (error, _, dispatch) = failure.into_parts();
    let status = error.api_error().and_then(ApiError::observed_status);
    if dispatch != WriteDispatch::NotSent
        && !status.is_some_and(|status| (400..500).contains(&status))
    {
        return None;
    }
    let message = match error.detail::<super::create::RejectedFields>() {
        Some(fields) if !fields.0.is_empty() => {
            format!("invalid input rejected by the API: {}", fields.0.join(", "))
        }
        _ if status.is_some_and(|status| status >= 400) => "request rejected by the API".to_owned(),
        _ => "request failed; response withheld".to_owned(),
    };
    Some(Failure::new(
        safe_rejection(operation, &error, &message),
        None,
        dispatch,
    ))
}

pub(super) fn unsettled<O>(
    operation: &'static str,
    settlement: Settlement,
    id: Option<String>,
    evidence: &Evidence,
    partial: impl FnOnce(String) -> O,
) -> Failure<O> {
    let (class, reason, cause) = match settlement {
        Settlement::NotSettled(reason) => (ErrorClass::NotSettled, reason, None),
        Settlement::ReadFailed(reason, cause) => (ErrorClass::NotSettled, reason, Some(cause)),
        Settlement::Failed => (ErrorClass::Failed, "vngcloud: write failed", None),
    };
    let message =
        format!("{operation}: inspect inventory and billing before another mutation: {reason}");
    let error = local_error(class, "", &message);
    let error = match cause {
        Some(cause) => error.with_cause(*cause),
        None => error,
    };
    let dispatch = WriteDispatch::MayHaveBeenSent;
    let Some(id) = id else {
        return Failure::new(error, None, dispatch);
    };
    let failure = evidence.with_partial(
        Failure::<()>::new(error, None, dispatch),
        Value::String(id),
        dispatch,
    );
    let (error, value, dispatch) = failure.into_parts();
    Failure::new(
        error,
        value.and_then(|value| match value {
            Value::String(id) => Some(partial(id)),
            _ => None,
        }),
        dispatch,
    )
}

pub(super) fn write_operation(
    id: &'static str,
    template: &'static str,
    success: &'static [StatusCode],
    allow_empty: bool,
) -> Operation {
    Operation {
        id,
        template,
        method: Method::POST,
        class: Classification::Write,
        retry: Retry::Once,
        success,
        cap: 1 << 20,
        allow_recovery: false,
        allow_empty,
        no_output: false,
        keep_status: true,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: crate::wire::product::operation::Reflection::Refuse,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    }
}
