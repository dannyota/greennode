use std::task::Poll;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::Value;
use tokio::sync::{Mutex, MutexGuard};

use super::wire::{Body, ObservedResponse, Wire};
use super::{Api, Client, DEFAULT_CAP, OBJECT_CAP, read_operation, require_identity, screen_error};
use crate::error::RecoveryAdvice;
use crate::wire::product::{
    evidence::Evidence,
    guard::{CachedValue, Guarded, SourceSet, decide_with_sources},
    operation::{self, Operation, RefusedGuard},
    options::{Options, PasswordSlot, Sources},
    redirect::{Classification, Retry},
};
use crate::{Error, ErrorClass, Failure, RequestContext, Secret, WriteDispatch};

/// IAM-specific write outcome, available through [`Error::detail`].
#[derive(Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum WriteError {
    /// The target could be the current caller.
    SelfChange,
    /// The caller or target cannot be proved safe for a guarded write.
    PrivilegedChange,
    /// The create returned but could not be confirmed.
    CreateUnconfirmed,
    /// The service acknowledged a write without returning its one-time credential.
    NoSecret,
    /// The requested user could not be verified as an IAM user.
    OriginNotIam,
    /// A user creation may have reached the service without proving ownership.
    UserCreateUncertain,
    /// A user administration write may have reached the service.
    UserWriteUncertain,
    /// The policy is managed by GreenNode.
    ManagedPolicy,
    /// A resource still has an attachment that prevents deletion.
    ResourceInUse,
}

crate::error::debug_record!(WriteError; SelfChange, PrivilegedChange, CreateUnconfirmed, NoSecret, OriginNotIam, UserCreateUncertain, UserWriteUncertain, ManagedPolicy, ResourceInUse);

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
impl Client {
    pub(super) fn write_evidence<O>(
        &self,
        ctx: &RequestContext,
        op: &str,
        ids: &[(&str, &str)],
        fields: &[&str],
    ) -> Result<Evidence, Failure<O>> {
        super::validate_ids::<O>(op, ids).map_err(guard_failed)?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|e| not_sent(*e))?;
        let mut evidence = Evidence::for_write();
        if let Some(configured) = runtime.configured_credentials {
            evidence.absorb(configured);
        }
        if ids.iter().any(|(_, id)| evidence.id_reflects(id))
            || fields.iter().any(|field| evidence.text_reflects(field))
        {
            return Err(withheld_operand());
        }
        Ok(evidence)
    }

    pub(super) async fn write<T: Wire, O>(
        &self,
        ctx: &RequestContext,
        api: Api,
        operation: &Operation,
        path: &[&str],
        body: Option<Value>,
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        self.write_with_sources(ctx, api, operation, path, (body, Sources::Legacy), evidence)
            .await
    }

    pub(super) async fn write_with_sources<T: Wire, O>(
        &self,
        ctx: &RequestContext,
        api: Api,
        operation: &Operation,
        path: &[&str],
        (body, sources): (Option<Value>, Sources<'_>),
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        let body = match body {
            Some(body) => {
                if evidence.output_reflects(&body) {
                    return Err(withheld_operand());
                }
                crate::model::sorted_value::to_vec(&body)
                    .map(Bytes::from)
                    .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?
            }
            None => Bytes::new(),
        };
        self.send_write(
            ctx,
            api,
            operation,
            path,
            (
                body,
                Options {
                    sources,
                    ..Options::DEFAULT
                },
            ),
            evidence,
        )
        .await
    }

    pub(super) async fn write_user_password<T: Wire, O>(
        &self,
        ctx: &RequestContext,
        operation: &Operation,
        path: &[&str],
        (username, password): (Option<&str>, &Secret),
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        #[derive(serde::Serialize)]
        struct UserPassword<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            username: Option<&'a str>,
            password: &'a str,
        }

        let body = serde_json::to_vec(&UserPassword {
            username,
            password: password.expose_secret(),
        })
        .map(Bytes::from)
        .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?;
        evidence.add_operation_password(password);
        let options = Options {
            password_slot: Some(PasswordSlot::IamUser(password)),
            ..Options::DEFAULT
        };
        self.send_write(
            ctx,
            Api::Accounts,
            operation,
            path,
            (body, options),
            evidence,
        )
        .await
    }

    async fn send_write<T: Wire, O>(
        &self,
        ctx: &RequestContext,
        api: Api,
        operation: &Operation,
        path: &[&str],
        (body, options): (Bytes, Options<'_>),
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        let session = &self.session;
        let endpoints = session.endpoints();
        let base = match api {
            Api::Accounts => endpoints.dashboard.as_ref(),
            Api::Policies => endpoints.iam.as_ref(),
        }
        .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(ctx, &mut jitter)
            .map_err(|e| not_sent(*e))?;
        operation::execute_with_evidence::<Body<T>>(
            runtime,
            base,
            operation,
            &options,
            path,
            &[],
            session.bearer_source(),
            body,
            evidence,
        )
        .await
        .map(|(_, Body(value))| value)
        .map_err(|failed| {
            let (error, _, dispatch) = failed.into_parts();
            let error = match options.sources {
                Sources::Declared(_) => cached_guard_attempt_error(error),
                Sources::Legacy => error,
            };
            let observed = ObservedResponse::status(&error).map(ObservedResponse::from_status);
            let error = super::wire::private_status_error(operation, error, evidence);
            let error = screen_error(error, evidence);
            let error = match observed {
                Some(outcome) => error.with_outer_detail(outcome),
                None => error,
            };
            Failure::new(error, None, dispatch)
        })
    }

    pub(super) async fn require_classified_caller<O>(
        &self,
        ctx: &RequestContext,
        op: &str,
        evidence: &mut Evidence,
    ) -> Result<super::GetCallerIdentityOutput, Failure<O>> {
        self.load_caller(ctx, op, true, evidence)
            .await
            .map(|(caller, _)| caller)
    }

    pub(super) async fn classified_caller_source<O>(
        &self,
        ctx: &RequestContext,
        op: &str,
        evidence: &mut Evidence,
    ) -> Result<(super::GetCallerIdentityOutput, SourceSet), Failure<O>> {
        self.load_caller(ctx, op, false, evidence).await
    }

    async fn load_caller<O>(
        &self,
        ctx: &RequestContext,
        op: &str,
        legacy: bool,
        evidence: &mut Evidence,
    ) -> Result<(super::GetCallerIdentityOutput, SourceSet), Failure<O>> {
        let mut slot = self.lock_bounded(&self.guard.caller, ctx).await?;
        if let Some(cached) = slot.as_ref() {
            let (caller, proof) = cached.get();
            check_cached_caller(caller, evidence)?;
            let sources = if legacy {
                keep_caller_check(caller, evidence).map_err(|error| not_sent(*error))?;
                SourceSet::default()
            } else {
                proof
                    .recheck(evidence)
                    .map_err(|_| unsafe_cached("iam.GetCallerIdentity"))?;
                proof.sources(evidence).map_err(|error| not_sent(*error))?
            };
            return Ok((caller.clone(), sources));
        }
        let fetched: Guarded<super::GetCallerIdentityOutput> = self
            .fetch_source(
                ctx,
                Api::Accounts,
                &Operation {
                    sensitive: matches!(
                        op,
                        "iam.UpdateServiceAccount"
                            | "iam.DeleteServiceAccount"
                            | "iam.ResetServiceAccountSecret"
                            | "iam.DeleteUser"
                            | "iam.ResetUserPassword"
                            | "iam.EnableUserMFA"
                            | "iam.DisableUserMFA"
                    ),
                    ..read_operation(
                        "iam.GetCallerIdentity",
                        "accounts-api/v1/auth/userinfo",
                        OBJECT_CAP,
                        false,
                    )
                },
                (&[], &[]),
                &SourceSet::default(),
                evidence,
            )
            .await
            .map_err(guard_failed)?;
        let sources = fetched.sources().map_err(|error| not_sent(*error))?.clone();
        let caller = fetched
            .recheck(evidence)
            .map_err(|error| not_sent(*error))?
            .clone();
        if caller_reflected(&caller, evidence) {
            return Err(guard_refusal(
                "iam: iam.GetCallerIdentity: unsafe caller identity",
                None,
            ));
        }
        if !matches!(
            caller.user_type.as_str(),
            "iam-user" | "user-sa" | "service-sa"
        ) {
            let refused = decide_with_sources(evidence, &sources, |decision| {
                decided_refusal(
                    decision,
                    ProofRefusal::Privileged,
                    &format!(
                        "iam: refused: target is protected: {op}: the caller's user type is not recognized"
                    ),
                )
            });
            return Err(refused.unwrap_or_else(|error| not_sent(*error)));
        }
        let cached: CachedValue<_> = fetched.into_cached().map_err(|error| not_sent(*error))?;
        if legacy {
            cached
                .get()
                .1
                .retain(evidence)
                .map_err(|error| not_sent(*error))?;
            keep_caller_check(&caller, evidence).map_err(|error| not_sent(*error))?;
        }
        *slot = Some(cached);
        Ok((caller, sources))
    }

    pub(super) async fn lock_bounded<'a, T, O>(
        &self,
        mutex: &'a Mutex<T>,
        ctx: &RequestContext,
    ) -> Result<MutexGuard<'a, T>, Failure<O>> {
        let clock = self.session.clock();
        if let Some(end) = ctx.check(clock) {
            return Err(not_sent(end.into()));
        }
        let mut end = Box::pin(ctx.wait(clock));
        let mut lock = Box::pin(mutex.lock());
        std::future::poll_fn(|cx| {
            if let Poll::Ready(end) = end.as_mut().poll(cx) {
                return Poll::Ready(Err(not_sent(end.into())));
            }
            lock.as_mut().poll(cx).map(Ok)
        })
        .await
    }
}

pub(super) fn write_operation(
    id: &'static str,
    method: Method,
    template: &'static str,
    retry: Retry,
    success: &'static [StatusCode],
) -> Operation {
    Operation {
        method,
        class: Classification::Write,
        retry,
        success,
        allow_recovery: !matches!(retry, Retry::Once),
        no_output: success == [StatusCode::NO_CONTENT],
        report_redirect: matches!(
            id,
            "iam.CreateGroup"
                | "iam.CreatePolicy"
                | "iam.UpdatePolicy"
                | "iam.CreateServiceAccount"
                | "iam.ResetServiceAccountSecret"
        ),
        ..read_operation(id, template, DEFAULT_CAP, true)
    }
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
pub(super) fn take_source<T, O>(
    guarded: Guarded<T>,
    evidence: &Evidence,
) -> Result<(T, SourceSet), Failure<O>> {
    let sources = guarded.sources().map_err(|error| not_sent(*error))?.clone();
    let value = guarded
        .into_checked(evidence)
        .map_err(|error| not_sent(*error))?;
    Ok((value, sources))
}

pub(super) fn guard_failed<O>(failed: Failure<O>) -> Failure<O> {
    not_sent(failed.into_parts().0)
}

pub(super) fn not_sent<O>(error: Error) -> Failure<O> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn withheld_operand<O>() -> Failure<O> {
    not_sent(
        super::invalid_input::<O>("IAM request operand withheld".into())
            .into_parts()
            .0,
    )
}

#[derive(Clone, Copy)]
pub(super) enum ProofRefusal {
    Privileged,
    InUse,
}

pub(super) fn decided_refusal<O>(
    _: crate::wire::product::guard::Decision<'_>,
    reason: ProofRefusal,
    message: &str,
) -> Failure<O> {
    let detail = match reason {
        ProofRefusal::Privileged => WriteError::PrivilegedChange,
        ProofRefusal::InUse => WriteError::ResourceInUse,
    };
    guard_refusal(message, Some(detail))
}

pub(super) fn proved_refusal<O>(
    evidence: &Evidence,
    reason: ProofRefusal,
    message: &str,
) -> Failure<O> {
    crate::wire::product::guard::decide(evidence, |decision| {
        decided_refusal(decision, reason, message)
    })
    .unwrap_or_else(|error| not_sent(*error))
}

pub(super) fn guard_refusal<O>(message: &str, detail: Option<WriteError>) -> Failure<O> {
    let error = Error::new(ErrorClass::Api).with_outer_detail(RecoveryAdvice::new(message));
    not_sent(match detail {
        Some(detail) => error.with_outer_detail(detail),
        None => error,
    })
}

pub(super) fn settle<O>(
    failed: Failure<O>,
    partial: Option<O>,
    message: &str,
    evidence: &Evidence,
) -> Failure<O> {
    let cause = failed.into_parts().0;
    unsettled(cause, partial, evidence, |cause| {
        format!(
            "{message}: vngcloud: write outcome not confirmed: {}",
            error_reason(cause)
        )
    })
}

pub(super) fn unsettled<O>(
    cause: Error,
    partial: Option<O>,
    evidence: &Evidence,
    advice: impl FnOnce(&Error) -> String,
) -> Failure<O> {
    const UNCONFIRMED: &str = "vngcloud: write outcome not confirmed";
    let partial = partial.filter(|_| evidence.can_retain_partial());
    let advice = partial
        .is_some()
        .then(|| advice(&cause))
        .filter(|message| !evidence.text_reflects(message));
    let error = Error::new(ErrorClass::NotSettled)
        .with_cause(cause)
        .with_outer_detail(RecoveryAdvice::new(
            advice.as_deref().unwrap_or(UNCONFIRMED),
        ));
    Failure::new(error, partial, WriteDispatch::MayHaveBeenSent)
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
pub(super) fn confirmed_identity<O>(
    actual: &str,
    expected: &str,
    message: &'static str,
    evidence: &Evidence,
) -> Result<(), Failure<O>> {
    if evidence.id_reflects(actual) || evidence.id_reflects(expected) {
        return Err(guard_refusal(message, None));
    }
    require_identity(actual, expected, message)
}

pub(super) fn error_reason(error: &Error) -> String {
    if let Some(advice) = error.detail::<RecoveryAdvice>() {
        return advice.message().to_owned();
    }
    let Some(api) = error.api_error() else {
        return if error.has_identity(ErrorClass::Cancelled) {
            "context canceled"
        } else if error.has_identity(ErrorClass::DeadlineExceeded) {
            "context deadline exceeded"
        } else {
            "request failed"
        }
        .to_owned();
    };
    api.go_text()
}

fn caller_reflected(caller: &super::GetCallerIdentityOutput, evidence: &Evidence) -> bool {
    evidence.id_reflects(&caller.user_id)
        || evidence.id_reflects(&caller.account_id.to_string())
        || [&caller.user_type, &caller.username]
            .into_iter()
            .any(|v| evidence.text_reflects(v))
        || evidence.output_reflects(&Value::from(caller.account_id))
}

fn cached_guard_attempt_error(error: Error) -> Error {
    if error.detail::<RefusedGuard>().is_some()
        && let Some(op) = ["iam.GetCallerIdentity", "iam.ListActions"]
            .into_iter()
            .find(|op| {
                error
                    .api_error()
                    .is_some_and(|api| api.is_for_operation(op))
            })
    {
        return unsafe_cached_error(op);
    }
    error
}

fn unsafe_cached_error(op: &str) -> Error {
    Error::new(ErrorClass::Api).with_outer_detail(RecoveryAdvice::new(&format!(
        "iam: {op}: unsafe cached guard response"
    )))
}

pub(super) fn unsafe_cached<O>(op: &str) -> Failure<O> {
    not_sent(unsafe_cached_error(op))
}

fn cached_caller_bytes(caller: &super::GetCallerIdentityOutput) -> usize {
    let digits = caller
        .account_id
        .unsigned_abs()
        .checked_ilog10()
        .unwrap_or(0) as usize
        + 1;
    [
        caller.user_id.len(),
        caller.user_type.len(),
        caller.username.len(),
        digits,
        usize::from(caller.account_id < 0),
    ]
    .into_iter()
    .fold(0usize, usize::saturating_add)
}

fn cached_caller_reflects(
    caller: &super::GetCallerIdentityOutput,
    account_id: &str,
    matcher: &crate::wire::product::response::ReceiptMatcher<'_>,
) -> bool {
    matcher.reflects(caller.user_id.as_bytes(), true)
        || matcher.reflects(account_id.as_bytes(), true)
        || matcher.reflects(caller.user_type.as_bytes(), false)
        || matcher.reflects(caller.username.as_bytes(), false)
        || crate::output_number::any_spelling(caller.account_id as f64, false, |text| {
            matcher.rendered_reflects(text, false)
        })
}

fn keep_caller_check(
    caller: &super::GetCallerIdentityOutput,
    evidence: &mut Evidence,
) -> Result<(), Box<Error>> {
    let bytes = cached_caller_bytes(caller);
    evidence.keep_cached_check("iam.GetCallerIdentity", bytes, bytes, || {
        let caller = caller.clone();
        let account_id = caller.account_id.to_string();
        move |matcher| {
            cached_caller_reflects(&caller, &account_id, matcher)
                .then(|| Box::new(unsafe_cached_error("iam.GetCallerIdentity")))
        }
    })
}

fn cached_actions_reflect(
    names: &[String],
    matcher: &crate::wire::product::response::ReceiptMatcher<'_>,
) -> bool {
    names
        .iter()
        .any(|name| !matcher.budget().charge(1) || matcher.reflects(name.as_bytes(), false))
}

pub(super) fn keep_actions_check(
    names: &[String],
    evidence: &mut Evidence,
) -> Result<(), Box<Error>> {
    let bytes = names.iter().map(String::len).sum::<usize>();
    let retained_bytes = bytes.saturating_add(std::mem::size_of_val(names));
    evidence.keep_cached_check("iam.ListActions", retained_bytes, bytes, || {
        let names = names.to_vec();
        move |matcher| {
            cached_actions_reflect(&names, matcher)
                .then(|| Box::new(unsafe_cached_error("iam.ListActions")))
        }
    })
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
pub(super) fn check_cached_caller<O>(
    caller: &super::GetCallerIdentityOutput,
    evidence: &Evidence,
) -> Result<(), Failure<O>> {
    if evidence.cached_payload_reflects(cached_caller_bytes(caller), |matcher| {
        !matcher.budget().charge(20)
            || cached_caller_reflects(caller, &caller.account_id.to_string(), matcher)
    }) {
        return Err(unsafe_cached("iam.GetCallerIdentity"));
    }
    Ok(())
}

#[expect(clippy::result_large_err, reason = "The SDK returns Failure by value")]
pub(super) fn check_cached_actions<O>(
    names: &[String],
    evidence: &Evidence,
) -> Result<(), Failure<O>> {
    if evidence.cached_payload_reflects(names.iter().map(String::len).sum(), |matcher| {
        cached_actions_reflect(names, matcher)
    }) {
        return Err(unsafe_cached("iam.ListActions"));
    }
    Ok(())
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn receipt_regression_cached_actions_use_the_shared_byte_cap() {
        let mut evidence = Evidence::new();
        let body = vec![b' '; 8 << 20];
        keep_actions_check(&["CreateRecords".to_owned()], &mut evidence).unwrap();
        for _ in 0..7 {
            assert!(evidence.keep_guard_for_test("test.guard", &body));
        }
        assert!(!evidence.keep_guard_for_test("test.guard", &body));
    }

    #[test]
    fn receipt_rereview_iam_cached_checks_refuse_incomplete_signin_and_exhausted_setup() {
        let mut evidence = Evidence::new();
        keep_actions_check(&["CreateRecords".to_owned()], &mut evidence).unwrap();
        keep_caller_check(
            &super::super::GetCallerIdentityOutput::default(),
            &mut evidence,
        )
        .unwrap();
        let mut credentials = Evidence::new();
        credentials.add_secret(&crate::Secret::new("z".repeat(2048)));
        assert!(!credentials.text_reflects("ordinary"));
        let budget = crate::wire::product::response::ScanBudget::new(0);
        for check in evidence.cached_checks() {
            assert!(check.run(credentials.credentials(), &budget).is_none());
        }
        credentials.mark_incomplete();
        for check in evidence.cached_checks() {
            assert!(check.run(credentials.credentials(), &budget).is_some());
        }
        assert!(check_cached_actions::<()>(&["CreateRecords".into()], &credentials).is_err());
        assert!(
            check_cached_caller::<()>(
                &super::super::GetCallerIdentityOutput::default(),
                &credentials
            )
            .is_err()
        );
        let mut fresh_credentials = Evidence::new();
        fresh_credentials.add_secret(&crate::Secret::new("z".repeat(2048)));
        assert!(!fresh_credentials.text_reflects("ordinary"));
        let fresh = fresh_credentials.transport_only();
        for check in evidence.cached_checks() {
            let budget = crate::wire::product::response::ScanBudget::new(0);
            assert!(budget.charge(budget.remaining() - 1024));
            assert!(check.run(fresh.credentials(), &budget).is_some());
            assert_eq!(budget.remaining(), 0);
        }
    }
}
