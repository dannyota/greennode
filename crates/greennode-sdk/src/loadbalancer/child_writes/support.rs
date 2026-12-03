use std::collections::BTreeMap;

use bytes::Bytes;
use serde::Serialize;
use serde_json::value::RawValue;

use crate::model::wire::WireField;
use crate::wire::product::evidence::Evidence;
use crate::wire::strict_json::field_matches;
use crate::{Error, Failure, WriteDispatch};

use super::super::wire::{DecodeError, Envelope, Read, invalid_input, screen_input};

pub(in crate::loadbalancer) fn progress(
    read: &Read,
    data: &str,
    id: &str,
    evidence: &Evidence,
) -> Result<String, Box<Error>> {
    let fields = Envelope::parse(data, read, evidence)?;
    let uuid: String = canonical_field(&fields, read, evidence, "uuid")?;
    let progress: String = canonical_field(&fields, read, evidence, "progressStatus")?;
    if uuid != id || progress.is_empty() {
        return Err(read.decode_error(evidence, DecodeError::InvalidShape));
    }
    screen_input(evidence, [uuid.as_str(), progress.as_str()])?;
    Ok(progress)
}

pub(in crate::loadbalancer) fn child_busy(progress: &str) -> bool {
    matches!(progress, "CREATING" | "UPDATING" | "DELETING")
}

pub(in crate::loadbalancer) fn lb_busy(progress: &str) -> bool {
    progress == "CREATING-BILLING" || child_busy(progress)
}

pub(super) fn validate_guard_string(
    read: &Read,
    body: &str,
    field: &str,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    let invalid = || read.decode_error(evidence, DecodeError::InvalidShape);
    let fields: BTreeMap<String, &RawValue> = serde_json::from_str(body).map_err(|_| invalid())?;
    if fields.into_iter().any(|(name, value)| {
        field_matches(field, &name) && (name != field || !value.get().starts_with('"'))
    }) {
        return Err(invalid());
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md withholds non-ASCII authenticated error messages"
)]
pub(super) fn busy_message(message: &str) -> bool {
    [
        b"is not ready".as_slice(),
        b"is updating",
        b"is creating",
        b"is deleting",
    ]
    .iter()
    .any(|phrase| {
        message
            .as_bytes()
            .windows(phrase.len())
            .any(|part| part.eq_ignore_ascii_case(phrase))
    })
}

pub(in crate::loadbalancer) fn canonical_field<T: WireField>(
    fields: &Envelope<'_>,
    read: &Read,
    evidence: &Evidence,
    name: &str,
) -> Result<T, Box<Error>> {
    read.parse(fields.canonical_raw(read, evidence, name)?, evidence)
}

pub(in crate::loadbalancer) fn encode_body(
    body: &impl Serialize,
    evidence: &Evidence,
) -> Result<Bytes, Box<Error>> {
    let body = Bytes::from(
        serde_json::to_vec(body).map_err(|_| invalid_input("cannot encode request body"))?,
    );
    screen_body(&body, evidence)?;
    Ok(body)
}

pub(super) fn screen_body(body: &Bytes, evidence: &Evidence) -> Result<(), Box<Error>> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| invalid_input("cannot encode request body"))?;
    if evidence.output_reflects(&value) || evidence.text_reflects(&String::from_utf8_lossy(body)) {
        return Err(invalid_input("request contains credential material"));
    }
    Ok(())
}

#[expect(
    clippy::boxed_local,
    reason = "Private request errors are boxed until building a public Failure"
)]
pub(in crate::loadbalancer) fn not_sent<O>(error: Box<Error>) -> Failure<O> {
    Failure::new(*error, None, WriteDispatch::NotSent)
}

pub(super) fn public_reason(error: &Error) -> String {
    let Some(api) = error.api_error() else {
        return "request failed".into();
    };
    if error.detail::<DecodeError>().is_some() && !api.message().is_empty() {
        return api.message().into();
    }
    api.go_text()
}

use super::super::WriteError;
use super::super::deletes::{context_error, local, safe_text};
use super::{ChildTarget, ChildWriter, CompleteRefusal, LOAD_BALANCER};
use crate::{ContextEnd, ErrorClass, RequestContext};

impl ChildWriter<'_> {
    pub(in crate::loadbalancer) fn ready_time(
        &self,
        ctx: &RequestContext,
        wait: &RequestContext,
        child: Option<&ChildTarget<'_>>,
    ) -> Result<(), Box<Error>> {
        let clock = self.client.session.clock();
        if let Some(end) = ctx.check(clock) {
            return Err(Box::new(context_error(end)));
        }
        if wait.check(clock).is_none() {
            return Ok(());
        }
        let resource = child.map_or_else(String::new, |child| format!(" or {}", child.kind));
        let message = format!(
            "loadbalancer: resource busy: {}: load balancer{resource} is not ready within 10m0s; nothing sent",
            self.operation
        );
        Err(Box::new(
            local(ErrorClass::Api, &message, &self.evidence)
                .with_outer_detail(WriteError::ResourceBusy),
        ))
    }

    pub(in crate::loadbalancer) fn create_failure<O>(
        &self,
        failure: Failure<O>,
        list: &str,
    ) -> Failure<O> {
        if failure.write_dispatch() == WriteDispatch::NotSent
            || failure.error().detail::<CompleteRefusal>().is_some()
            || crate::confirms_absence(
                failure.error(),
                LOAD_BALANCER.id,
                "GET",
                LOAD_BALANCER.route,
            )
        {
            return failure;
        }
        let (error, partial, dispatch) = failure.into_parts();
        let cause = public_reason(&error);
        let message = format!(
            "{}: create may have already reached the server; check with {list} and match the name exactly: {cause}",
            self.operation
        );
        Failure::new(
            local(error.class(), &message, &self.evidence).with_cause(error),
            partial,
            dispatch,
        )
    }

    pub(in crate::loadbalancer) fn unconfirmed(
        &self,
        target: &ChildTarget<'_>,
        cause: Error,
    ) -> Box<Error> {
        let id = safe_text(target.id, &self.evidence);
        let reason = public_reason(&cause);
        let message = format!(
            "vngcloud: write outcome not confirmed: {}: {} {id}: {reason}",
            self.operation, target.kind
        );
        Box::new(local(ErrorClass::NotSettled, &message, &self.evidence).with_cause(cause))
    }

    pub(in crate::loadbalancer) fn failed(&self, kind: &str, id: &str) -> Box<Error> {
        let id = safe_text(id, &self.evidence);
        let message = format!(
            "vngcloud: write failed: {}: {kind} {id} is ERROR",
            self.operation
        );
        Box::new(local(ErrorClass::Failed, &message, &self.evidence))
    }

    pub(in crate::loadbalancer) fn confirm_time(
        &self,
        ctx: &RequestContext,
        wait: &RequestContext,
        target: &ChildTarget<'_>,
    ) -> Result<(), Box<Error>> {
        let Some(end) = wait.check(self.client.session.clock()) else {
            return Ok(());
        };
        let reason = match end {
            ContextEnd::Cancelled => "confirmation cancelled by caller",
            ContextEnd::DeadlineExceeded if ctx.deadline() == wait.deadline() => {
                "confirmation stopped at the caller's deadline"
            }
            ContextEnd::DeadlineExceeded => "did not settle within 10m0s",
        };
        let id = safe_text(target.id, &self.evidence);
        let message = format!(
            "vngcloud: write outcome not confirmed: {}: {} {id} {reason}; the write was accepted and must not be repeated",
            self.operation, target.kind
        );
        let error = local(ErrorClass::NotSettled, &message, &self.evidence);
        let error = if let Some(end) = ctx.check(self.client.session.clock()) {
            error.with_cause(context_error(end))
        } else {
            error
        };
        Err(Box::new(error))
    }
}
