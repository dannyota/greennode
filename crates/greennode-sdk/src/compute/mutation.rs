use crate::wire::product::guard::guarded_poll;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::model::wire::WireField;
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    operation::{self, Operation, RouteAuth},
    options::{AttemptCheck, Options},
    redirect::{Classification, Retry},
    retry,
};
use crate::{
    ApiError, ContextEnd, Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch,
};

use super::wire::api;
use super::{Client, Server};

pub(super) struct Mutation {
    pub(super) id: &'static str,
    pub(super) template: &'static str,
    pub(super) method: Method,
    pub(super) retry: Retry,
    pub(super) success: &'static [StatusCode],
    pub(super) overflow_overrides_status: bool,
}

#[derive(Clone, Copy)]
pub(super) enum ReplyPolicy<'a> {
    Ordinary,
    UserData,
    PrivateKey,
    SshPublic,
    Floating(AttemptCheck<'a>),
}

impl From<bool> for ReplyPolicy<'_> {
    fn from(sensitive: bool) -> Self {
        if sensitive {
            Self::UserData
        } else {
            Self::Ordinary
        }
    }
}

pub(super) enum Settlement<'a> {
    Created(&'a crate::wire::product::guard::AcknowledgedId),
    FloatingAddress(&'a crate::wire::product::guard::AcknowledgedId),
    Deleted,
    Status(&'static str),
    Rebooted(tokio::time::Instant),
    Resized(&'a str),
}

impl Settlement<'_> {
    pub(super) fn matches(&self, server: &Server, now: tokio::time::Instant) -> bool {
        let has_status = |status| crate::go_text::go_equal_fold(&server.status, status);
        match self {
            Self::Created(_) => has_status("ACTIVE"),
            Self::FloatingAddress(_) => false,
            Self::Deleted => has_status("DELETED"),
            Self::Status(status) => has_status(status),
            Self::Rebooted(earliest) => has_status("ACTIVE") && now >= *earliest,
            Self::Resized(flavor) => {
                server.flavor.flavor_id == *flavor
                    && (has_status("ACTIVE") || has_status("STOPPED"))
            }
        }
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    pub(super) async fn send_mutation<'a, O>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        (ids, body): (&[&str], Option<&Value>),
        policy: impl Into<ReplyPolicy<'a>>,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        self.send_mutation_locked(
            ctx,
            mutation,
            (ids, body),
            (policy.into(), sources, None),
            evidence,
        )
        .await
    }

    pub(super) async fn send_mutation_locked<'a, O>(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        (ids, body): (&[&str], Option<&Value>),
        (policy, sources, target_lock): (
            ReplyPolicy<'a>,
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        let project = self
            .session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|error| not_sent(*error))?;
        let path: Vec<_> = std::iter::once(project.as_str())
            .chain(ids.iter().copied())
            .collect();
        let body = body
            .map(crate::model::sorted_value::to_vec)
            .transpose()
            .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?
            .map_or_else(Bytes::new, Bytes::from);
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| not_sent(*error))?;
        let base = self
            .session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
        let once = matches!(mutation.retry, Retry::Once);
        let operation = Operation {
            id: mutation.id,
            template: mutation.template,
            method: mutation.method.clone(),
            class: Classification::Write,
            retry: mutation.retry,
            success: mutation.success,
            cap: 8 << 20,
            allow_recovery: !once,
            allow_empty: true,
            no_output: !matches!(
                mutation.id,
                "compute.CreateServer"
                    | "compute.RenameServer"
                    | "compute.CreateServerGroup"
                    | "compute.CreateSSHKey"
                    | "compute.DeleteSSHKey"
                    | "compute.DeleteServer"
                    | "compute.ImportSSHKey"
            ),
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: mutation.overflow_overrides_status,
            sensitive: !matches!(policy, ReplyPolicy::Ordinary),
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: matches!(
                mutation.id,
                "compute.CreateServer"
                    | "compute.StartServer"
                    | "compute.StopServer"
                    | "compute.RebootServer"
                    | "compute.ResizeServer"
                    | "compute.RenameServer"
                    | "compute.ImportSSHKey"
                    | "compute.CreateSSHKey"
                    | "compute.DeleteSSHKey"
                    | "compute.DeleteServer"
            ),
            report_redirect: matches!(
                mutation.id,
                "compute.CreateServer"
                    | "compute.StartServer"
                    | "compute.StopServer"
                    | "compute.RebootServer"
                    | "compute.ResizeServer"
                    | "compute.RenameServer"
                    | "compute.ImportSSHKey"
                    | "compute.CreateSSHKey"
                    | "compute.DeleteSSHKey"
                    | "compute.DeleteServer"
            ),
            retry_config: retry::Config::default(),
        };
        let options = Options {
            target_lock,
            attempt_check: if let ReplyPolicy::Floating(check) = policy {
                Some(check)
            } else {
                None
            },
            receipt_policy: if matches!(policy, ReplyPolicy::PrivateKey) {
                crate::wire::product::guard::ReceiptPolicy::Transport
            } else {
                crate::wire::product::guard::ReceiptPolicy::All
            },
            ..Options::with_sources(sources)
        };
        let reply = operation::execute_raw(
            runtime,
            base,
            &operation,
            &options,
            &path,
            &[],
            RouteAuth::Bearer(self.session.bearer_source()),
            body,
            evidence,
        )
        .await
        .map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            let error = match status(&error) {
                Some(status)
                    if error.is_body_too_large()
                        && matches!(
                            mutation.id,
                            "compute.CreateServer"
                                | "compute.RenameServer"
                                | "compute.ImportSSHKey"
                                | "compute.CreateSSHKey"
                                | "compute.DeleteSSHKey"
                                | "compute.DeleteServer"
                        ) =>
                {
                    api(
                        mutation.id,
                        Some(status),
                        "InvalidResponse",
                        "invalid server response; body withheld",
                        evidence,
                    )
                    .with_cause(error)
                }
                _ => error,
            };
            Failure::new(evidence.screen_error(error), None, dispatch)
        })?;
        if operation.success.contains(&reply.status) {
            if mutation.id == "compute.DeleteServer" {
                reply
                    .check_opaque_acknowledgement(operation.id)
                    .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?;
            }
            if matches!(
                mutation.id,
                "compute.CreateServer" | "compute.RenameServer" | "compute.CreateServerGroup"
            ) && !reply.empty_body()
                && reply.malformed_json()
            {
                let error = operation::go_decode_failure(
                    mutation.id,
                    mutation.id != "compute.CreateServerGroup",
                );
                return Err(Failure::new(error, None, WriteDispatch::MayHaveBeenSent));
            }
            return Ok(reply);
        }
        let withhold = matches!(policy, ReplyPolicy::PrivateKey)
            || (matches!(policy, ReplyPolicy::SshPublic)
                && !operation.success.contains(&reply.status)
                && reply
                    .clean_receipt()
                    .is_none_or(|receipt| super::ssh_keys::withhold_key_error(receipt.body())));
        reply
            .classify(
                operation.id,
                operation.success,
                (true, withhold, operation.retry),
                false,
            )
            .map_err(|error| {
                let error = reply.with_absence(*error);
                let error = if matches!(policy, ReplyPolicy::SshPublic) && !withhold {
                    super::ssh_keys::key_already_gone(&reply, ids, error)
                } else {
                    error
                };
                Failure::new(
                    evidence.screen_error(error),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                )
            })?;
        Ok(reply)
    }

    pub(super) async fn settle_server(
        &self,
        ctx: &RequestContext,
        id: &str,
        mode: Settlement<'_>,
        initial_sources: &SourceSet,
        latest: &mut Server,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        self.settle_server_with_attempt(ctx, (id, mode), initial_sources, latest, evidence, None)
            .await
    }

    pub(super) async fn settle_server_with_attempt(
        &self,
        ctx: &RequestContext,
        (id, mode): (&str, Settlement<'_>),
        initial_sources: &SourceSet,
        latest: &mut Server,
        evidence: &mut Evidence,
        attempt_check: Option<AttemptCheck<'_>>,
    ) -> Result<SourceSet, Box<Error>> {
        self.settle_server_locked(
            ctx,
            (id, mode),
            initial_sources,
            latest,
            evidence,
            (attempt_check, None),
        )
        .await
    }

    pub(super) async fn settle_server_locked(
        &self,
        ctx: &RequestContext,
        (id, mode): (&str, Settlement<'_>),
        initial_sources: &SourceSet,
        latest: &mut Server,
        evidence: &mut Evidence,
        (attempt_check, target_lock): (
            Option<AttemptCheck<'_>>,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<SourceSet, Box<Error>> {
        let clock = self.session.clock();
        let duration = match mode {
            Settlement::Created(_) | Settlement::Resized(_) => Duration::from_secs(15 * 60),
            Settlement::Deleted => Duration::from_secs(10 * 60),
            Settlement::Status(_) | Settlement::Rebooted(_) => Duration::from_secs(5 * 60),
            Settlement::FloatingAddress(_) => super::floating::ADDRESS_WAIT,
        };
        let wait = ctx.child_with_deadline(clock.monotonic_now() + duration);
        let stable = match mode {
            Settlement::Created(receipt) | Settlement::FloatingAddress(receipt) => {
                receipt.sources()
            }
            _ => SourceSet::default(),
        };
        let mut carried = initial_sources.clone();
        guarded_poll!(evidence, {
            check(&wait, clock)?;
            if let Settlement::Created(receipt) | Settlement::FloatingAddress(receipt) = mode {
                receipt.recheck(evidence)?;
            }
            let mut poll_sources = stable.clone();
            poll_sources.extend(&carried);
            if target_lock.is_some() {
                poll_sources.extend(initial_sources);
            }
            let result = self
                .server_guard_source_locked::<()>(
                    &wait,
                    id,
                    evidence,
                    (attempt_check, &poll_sources, target_lock),
                )
                .await;
            check(&wait, clock)?;
            if let Settlement::Created(receipt) | Settlement::FloatingAddress(receipt) = mode {
                receipt.recheck(evidence)?;
            }
            match result {
                Err(error) if matches!(mode, Settlement::Deleted | Settlement::Created(_)) => {
                    let absence = if matches!(mode, Settlement::Deleted) {
                        error
                            .error()
                            .message_id_absence_sources(super::inventory::GET_SERVER_ABSENCE, &[id])
                    } else {
                        error
                            .error()
                            .absence_sources(super::inventory::GET_SERVER_ABSENCE, &[id])
                    };
                    let absence = match absence {
                        Ok(Some(absence)) => absence,
                        Ok(None) => return Err(Box::new(error.into_parts().0)),
                        Err(refusal) => return Err(refusal.into_error(error.into_parts().0)),
                    };
                    decide_with_sources(evidence, &absence, |_| ())?;
                    match mode {
                        Settlement::Deleted => return Ok(absence),
                        Settlement::Created(_) => carried = absence,
                        _ => return Err(Box::new(error.into_parts().0)),
                    }
                }
                Err(error) => return Err(Box::new(error.into_parts().0)),
                Ok(server) => {
                    let server_sources = server.sources()?.clone();
                    let server = server.into_checked(evidence)?;
                    let invalid = |evidence| {
                        Box::new(api(
                            "compute.GetServer",
                            Some(200),
                            "InvalidResponse",
                            "invalid server response; body withheld",
                            evidence,
                        ))
                    };
                    if evidence.output_reflects(&json!([server.uuid, server.status]))
                        || (matches!(mode, Settlement::Resized(_))
                            && evidence.text_reflects(&server.flavor.flavor_id))
                    {
                        return Err(invalid(evidence));
                    }
                    *latest = server;
                    if crate::go_text::go_equal_fold(&latest.status, "ERROR") {
                        return Err(Box::new(Error::new(ErrorClass::Failed)));
                    }
                    if mode.matches(latest, clock.monotonic_now())
                        || (matches!(mode, Settlement::FloatingAddress(_))
                            && super::floating::address_settled(latest, evidence))
                    {
                        return Ok(server_sources);
                    }
                    carried = server_sources;
                }
            }
            let tick = wait.child_with_deadline(clock.monotonic_now() + Duration::from_secs(5));
            if tick.wait(clock).await == ContextEnd::Cancelled {
                return Err(Box::new(ContextEnd::Cancelled.into()));
            }
        });
    }

    pub(super) fn guard_write(
        &self,
        ctx: &RequestContext,
        value: &Value,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let mut jitter = || self.session.retry_jitter();
        let runtime = self.session.runtime(ctx, &mut jitter)?;
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        if evidence.output_reflects(value) || !evidence.can_retain_partial() {
            return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
        }
        Ok(())
    }
}

fn check(ctx: &RequestContext, clock: &dyn crate::Clock) -> Result<(), Box<Error>> {
    ctx.check(clock)
        .map_or(Ok(()), |end| Err(Box::new(end.into())))
}

pub(super) fn not_sent<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotSent)
}

pub(super) fn settlement_error(
    operation: &'static str,
    error: Error,
    message: &str,
    evidence: &Evidence,
) -> Error {
    let class = if error.has_class(ErrorClass::Failed) {
        ErrorClass::Failed
    } else {
        ErrorClass::NotSettled
    };
    let reason = error.api_error().map(ApiError::go_text).unwrap_or_else(|| {
        match error.class() {
            ErrorClass::Failed => "server reached ERROR",
            ErrorClass::Cancelled => "context canceled",
            ErrorClass::DeadlineExceeded => "context deadline exceeded",
            _ => "",
        }
        .to_owned()
    });
    let advice = if reason.is_empty() {
        format!("{operation}: {message}")
    } else {
        format!("{operation}: {message}: {reason}")
    };
    let code = if class == ErrorClass::Failed {
        "WriteFailed"
    } else {
        "NotSettled"
    };
    let error = Error::new(class).with_cause(error).with_cause(api(
        "",
        None,
        code,
        &format!("{operation}: {message}"),
        evidence,
    ));
    with_screened_advice(error, &advice, evidence)
}

pub(super) fn with_screened_advice(error: Error, message: &str, evidence: &Evidence) -> Error {
    let advice = RecoveryAdvice::new(message);
    if advice.message().is_empty()
        || evidence.text_reflects(message)
        || evidence.text_reflects(advice.message())
    {
        error
    } else {
        error.with_outer_detail(advice)
    }
}

pub(super) fn rejected(error: &Error) -> bool {
    !error.is_body_too_large() && status(error).is_some_and(|status| (400..500).contains(&status))
}

pub(super) fn status(error: &Error) -> Option<u16> {
    error.api_error().and_then(ApiError::observed_status)
}

pub(super) fn safe_server(mut server: Server, evidence: &Evidence) -> Option<Server> {
    (evidence.can_retain_partial() && server.redact(evidence)).then_some(server)
}

pub(super) fn decode_data<T: WireField>(
    body: &[u8],
    mutation: &Mutation,
    evidence: &Evidence,
) -> Result<T, Box<Error>> {
    use crate::model::wire::{Field, go_json};
    use crate::wire::strict_json;

    #[derive(serde::Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow, default)]
        data: Option<&'a serde_json::value::RawValue>,
    }

    let text = go_json(body);
    let invalid = || Box::new(invalid_mutation_response(mutation, evidence));
    let raw: &serde_json::value::RawValue = serde_json::from_str(&text).map_err(|_| {
        Box::new(api(
            mutation.id,
            None,
            "",
            "response failed to decode; body withheld",
            evidence,
        ))
    })?;
    strict_json::validate(
        text.as_bytes(),
        &[strict_json::Field {
            name: "data",
            children: &[],
        }],
        text.len(),
    )
    .map_err(|_| invalid())?;
    if !raw.get().trim_start().starts_with('{') {
        return Err(invalid());
    }
    let envelope: Option<Envelope<'_>> = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    let Some(data) = envelope.and_then(|envelope| envelope.data) else {
        return Ok(T::default());
    };
    serde_json::from_str::<Field<T>>(data.get())
        .map(|field| field.0)
        .map_err(|_| invalid())
}

pub(super) fn invalid_mutation_response(mutation: &Mutation, evidence: &Evidence) -> Error {
    api(
        mutation.id,
        mutation.success.first().map(StatusCode::as_u16),
        "InvalidResponse",
        "invalid server response; body withheld",
        evidence,
    )
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    #[expect(
        clippy::field_reassign_with_default,
        reason = "Server has private generated fields"
    )]
    fn settlement_matches_go_simple_fold() {
        let mut server = Server::default();
        server.status = "ſtopped".into();
        let now = tokio::time::Instant::now();
        assert!(Settlement::Status("STOPPED").matches(&server, now));
        server.status = "ßtopped".into();
        assert!(!Settlement::Status("STOPPED").matches(&server, now));
    }
}
