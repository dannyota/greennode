mod guards;
mod model;

pub use model::*;

use guards::{AlarmIdentity, check_alarm_output};
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::time::Duration;

use super::log_alarm_body::{
    body, number, prepare_filter, usage, validate_channels, validate_filter, validate_request,
    validate_threshold,
};
use super::mutation::{
    Mutation, Reply, SendGuard, before_write, fallback_sources, maybe_sent, not_sent,
    screen_details,
};
use super::settlement::uncertain;
use super::wire::{check_path_id, requires_failure};
use super::{Alarm, Client};
use crate::wire::product::{
    evidence::Evidence,
    guard::{ReceiptClass, SourceSet},
    options::PathIds,
    redirect::Retry,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

macro_rules! object {
    ($($name:literal $(=> $shape:expr)?),+ $(,)?)=>{Shape::Object(&[$(ShapeField {name:$name,shape:object!(@shape $($shape)?) }),+])};
    (@shape $shape:expr)=>{$shape};(@shape)=>{Shape::Any};
}

const LOGS: &str = "vmonitor-api/api/v1/alarms/logs";
const LOG: &str = "vmonitor-api/api/v1/alarms/logs/{}";
const CREATE: Mutation = Mutation {
    success: &[StatusCode::OK, StatusCode::CREATED],
    retry: Retry::NonIdempotent,
    private: false,
    ..Mutation::standard("monitor.CreateLogAlarm", LOGS, &Method::POST)
};
const UPDATE: Mutation = Mutation {
    discard_ack: true,
    retry: Retry::Repeatable,
    private: false,
    ..Mutation::standard("monitor.UpdateLogAlarm", LOG, &Method::PUT)
};
const DELETE: Mutation = Mutation {
    discard_ack: true,
    success: &[StatusCode::OK, StatusCode::NO_CONTENT],
    retry: Retry::Repeatable,
    private: false,
    fallback_absence: true,
    ..Mutation::standard("monitor.DeleteLogAlarm", LOG, &Method::DELETE)
};
const TWO_SECONDS: Duration = Duration::from_secs(2);

impl Client {
    /// Creates a log alarm and waits for settlement unless requested to skip it.
    pub async fn create_log_alarm(
        &self,
        ctx: &RequestContext,
        mut input: CreateLogAlarmInput,
    ) -> Result<CreateLogAlarmOutput, Failure<CreateLogAlarmOutput>> {
        crate::wire::product::exit::finish!("monitor.CreateLogAlarm", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            if input.name.is_empty() {
                return Err(before_write(requires_failure(CREATE.id, "Name")));
            }
            check_path_id(CREATE.id, "LogProjectID", &input.log_project_id).map_err(before_write)?;
            validate_threshold(CREATE.id, input.threshold_value)?;
            validate_channels(CREATE.id, "InAlarm", &input.in_alarm)?;
            validate_channels(CREATE.id, "OK", &input.ok)?;
            validate_filter(CREATE.id, &input.query_string, &input.filter).map_err(not_sent)?;
            prepare_filter(CREATE.id, &mut input.filter).map_err(not_sent)?;
            let mut evidence = self
                .write_evidence(
                    ctx,
                    &[
                        &input.name,
                        &input.log_project_id,
                        &input.description,
                        &input.query_string,
                    ],
                )
                .map_err(not_sent)?;
            let (alarm, mut detail, no_wait) = input.resolved().map_err(not_sent)?;
            let preliminary = body(&alarm, &detail, false, true)
                .ok_or_else(|| not_sent(CREATE.invalid(200, &evidence)))?;
            validate_request(&CREATE, &alarm, &detail, &preliminary, &evidence).map_err(not_sent)?;
            let (existing, mut sources) = self
                .find_log_alarm(ctx, &CREATE, &alarm.name, &mut evidence, &SourceSet::default())
                .await
                .map_err(not_sent)?;
            if existing.is_some() {
                return Err(not_sent(super::wire::input_error(format!(
                    "vngcloud: invalid input: {} requires Name a name not already used by a log alarm", CREATE.id
                ))));
            }
            let (project, project_source) = self
                .read_guarded_log_project(ctx, &CREATE, &detail.log_project_id, &mut evidence, &sources)
                .await
                .map_err(not_sent)?;
            sources.extend(&project_source);
            detail.log_project_name = project.project_name;
            let wire = body(&alarm, &detail, false, true)
                .ok_or_else(|| not_sent(CREATE.invalid(200, &evidence)))?;
            validate_request(&CREATE, &alarm, &detail, &wire, &evidence).map_err(not_sent)?;
            let reply = self
                .mutate_guarded(
                    ctx,
                    &CREATE,
                    &[],
                    Some(&wire),
                    &mut evidence,
                    SendGuard {
                        sources: Some(&sources),
                        ..SendGuard::default()
                    },
                )
                .await
                .map_err(|failure| with_advice(failure, "monitor.CreateLogAlarm: create may have already reached the server; list log alarms by name before creating again"))?;
            drop(sources);
            let alarm_id = ack_id(&reply, &CREATE, &evidence).map_err(maybe_sent)?;
            let (acknowledged, stable) = if !alarm_id.is_empty() {
                let id = reply
                    .acknowledged_id(&alarm_id)
                    .map_err(maybe_sent)?
                    .ok_or_else(|| maybe_sent(CREATE.invalid(reply.status, &evidence)))?;
                id.recheck(&evidence).map_err(|error| maybe_sent(*error))?;
                let sources = id.sources();
                (Some(id), sources)
            } else {
                let sources = reply
                    .clean_receipt()
                    .ok_or_else(|| maybe_sent(CREATE.invalid(reply.status, &evidence)))?
                    .guard_source((), ReceiptClass::Ordinary, &evidence)
                    .map_err(|error| maybe_sent(*error))?
                    .sources()
                    .map_err(|error| maybe_sent(*error))?
                    .clone();
                (None, sources)
            };
            if no_wait {
                return Ok(CreateLogAlarmOutput {
                    alarm_id,
                    alarm: Alarm::default(),
                });
            }
            let mut last = Alarm::default();
            let identity = if let Some(acknowledged) = &acknowledged {
                AlarmIdentity::Acknowledged(acknowledged)
            } else {
                AlarmIdentity::Name(&alarm.name)
            };
            let result = self
                .wait_log_alarm(
                    ctx,
                    &CREATE,
                    identity,
                    &mut evidence,
                    &mut last,
                    (stable.clone(), stable),
                )
                .await;
            if let Some(id) = &acknowledged {
                id.recheck(&evidence).map_err(|error| maybe_sent(*error))?;
            }
            let output = CreateLogAlarmOutput {
                alarm_id: if last.id.is_empty() {
                    alarm_id
                } else {
                    last.id.clone()
                },
                alarm: last,
            };
            finish(result, &CREATE, output, &evidence, |output| {
                (&output.alarm, &output.alarm_id)
            })
        }; monitor)
    }

    /// Replaces supplied log alarm fields and keeps the rest of the guarded configuration.
    pub async fn update_log_alarm(
        &self,
        ctx: &RequestContext,
        input: UpdateLogAlarmInput,
    ) -> Result<UpdateLogAlarmOutput, Failure<UpdateLogAlarmOutput>> {
        crate::wire::product::exit::finish!("monitor.UpdateLogAlarm", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            check_path_id(UPDATE.id, "AlarmID", &input.alarm_id).map_err(before_write)?;
            if let Some(id) = &input.log_project_id {
                check_path_id(UPDATE.id, "LogProjectID", id).map_err(before_write)?;
            }
            if let Some(value) = input.threshold_value {
                validate_threshold(UPDATE.id, value)?;
            }
            if let Some(values) = &input.in_alarm {
                validate_channels(UPDATE.id, "InAlarm", values)?;
            }
            if let Some(values) = &input.ok {
                validate_channels(UPDATE.id, "OK", values)?;
            }
            if input.query_string.is_some() != input.filter.is_some() {
                return Err(not_sent(usage(
                    UPDATE.id,
                    "QueryString and Filter must both be set or both left nil",
                )));
            }
            if let (Some(query), Some(filter)) = (&input.query_string, &input.filter) {
                validate_filter(UPDATE.id, query, filter).map_err(not_sent)?;
            }
            let mut evidence = self
                .write_evidence(
                    ctx,
                    &[
                        &input.alarm_id,
                        input.name.as_deref().unwrap_or_default(),
                        input.description.as_deref().unwrap_or_default(),
                        input.query_string.as_deref().unwrap_or_default(),
                        input.log_project_id.as_deref().unwrap_or_default(),
                    ],
                )
                .map_err(not_sent)?;
            let id = input.alarm_id.clone();
            let (mut alarm, mut sources) = self
                .log_alarm_guard(ctx, &UPDATE, &id, &mut evidence, &SourceSet::default())
                .await
                .map_err(not_sent)?;
            if alarm.status != "ACTIVE" {
                return Err(not_sent(usage(
                    UPDATE.id,
                    "alarm is still settling; retry once it reads ACTIVE",
                )));
            }
            let mut detail = alarm.log.take().ok_or_else(|| {
                not_sent(super::wire::input_error(format!(
                    "vngcloud: invalid input: {} requires AlarmID an alarm whose read includes log alarm detail", UPDATE.id
                )))
            })?;
            if [
                &alarm.name,
                &alarm.severity,
                &detail.id,
                &detail.log_project_id,
                &detail.log_project_name,
                &detail.threshold_type,
                &detail.condition,
            ]
            .into_iter()
            .any(|value| value.is_empty())
                || number(detail.time_frame) == Some(0)
            {
                return Err(not_sent(super::wire::input_error(format!(
                    "vngcloud: invalid input: {} requires AlarmID an alarm whose read includes the fields needed for an update", UPDATE.id
                ))));
            }
            let project = if let Some(id) = &input.log_project_id {
                let (project, project_source) = self
                    .read_guarded_log_project(ctx, &UPDATE, id, &mut evidence, &sources)
                    .await
                    .map_err(not_sent)?;
                sources.extend(&project_source);
                Some(project)
            } else {
                None
            };
            let no_wait = input.no_wait;
            let send_resend = input.resend.is_some() || number(detail.resend.enabled) == Some(true);
            input
                .apply(&mut alarm, &mut detail, project)
                .map_err(not_sent)?;
            prepare_filter(UPDATE.id, &mut detail.filter).map_err(not_sent)?;
            let wire = body(&alarm, &detail, true, send_resend)
                .ok_or_else(|| not_sent(UPDATE.invalid(200, &evidence)))?;
            validate_request(&UPDATE, &alarm, &detail, &wire, &evidence).map_err(not_sent)?;
            self.mutate_guarded(
                ctx,
                &UPDATE,
                &[&id],
                Some(&wire),
                &mut evidence,
                SendGuard {
                    sources: Some(&sources),
                    ..SendGuard::default()
                },
            )
            .await?;
            let mut last = Alarm::default();
            if no_wait {
                return Ok(UpdateLogAlarmOutput { alarm: last });
            }
            let result = self
                .wait_log_alarm(
                    ctx,
                    &UPDATE,
                    AlarmIdentity::Id(&id),
                    &mut evidence,
                    &mut last,
                    (SourceSet::default(), sources),
                )
                .await;
            finish(
                result,
                &UPDATE,
                UpdateLogAlarmOutput { alarm: last },
                &evidence,
                |output| (&output.alarm, ""),
            )
        }; monitor)
    }

    /// Deletes an alarm after verifying that it is a log alarm.
    pub async fn delete_log_alarm(
        &self,
        ctx: &RequestContext,
        input: DeleteLogAlarmInput,
    ) -> Result<DeleteLogAlarmOutput, Failure<DeleteLogAlarmOutput>> {
        crate::wire::product::exit::finish!("monitor.DeleteLogAlarm", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            check_path_id(DELETE.id, "AlarmID", &input.alarm_id).map_err(before_write)?;
            let id = &input.alarm_id;
            let mut evidence = self.write_evidence(ctx, &[id]).map_err(not_sent)?;
            let (_, preflight) = self
                .log_alarm_guard(ctx, &DELETE, id, &mut evidence, &SourceSet::default())
                .await
                .map_err(not_sent)?;
            let delete = self
                .mutate_guarded::<DeleteLogAlarmOutput>(
                    ctx,
                    &DELETE,
                    &[id],
                    None,
                    &mut evidence,
                    SendGuard {
                        sources: Some(&preflight),
                        ..SendGuard::default()
                    },
                )
                .await;
            if let Err(failure) = delete {
                let Some(base) = self.session.endpoints().monitor.as_ref() else {
                    return Err(failure);
                };
                let fallback = match fallback_sources(failure.error(), base, &DELETE, &[id]) {
                    Ok(source) => source,
                    Err(refusal) => {
                        let (error, _, dispatch) = failure.into_parts();
                        let error = refusal.map_terminal(error, |error| screen_details(error, &evidence));
                        return Err(Failure::new(error, None, dispatch));
                    }
                };
                if let Some(fallback) = fallback {
                    let mut trigger = preflight;
                    trigger.extend(&fallback);
                    if self
                        .wait_alarm_absent(ctx, id, &trigger, &mut evidence)
                        .await
                        .unwrap_or(false)
                    {
                        let message = format!("vngcloud: not found: {}: alarm {id}", DELETE.id);
                        let error = screen_details(
                            Error::new(ErrorClass::NotFound).with_outer_detail(message),
                            &evidence,
                        );
                        return Err(Failure::new(error, None, failure.write_dispatch()));
                    }
                }
                let (error, _, dispatch) = failure.into_parts();
                return Err(Failure::new(
                    screen_details(error, &evidence),
                    None,
                    dispatch,
                ));
            }
            Ok(DeleteLogAlarmOutput {})
        }; monitor)
    }
}

fn finish<T>(
    result: Result<(), Error>,
    mutation: &Mutation,
    output: T,
    evidence: &Evidence,
    retained: impl FnOnce(&T) -> (&Alarm, &str),
) -> Result<T, Failure<T>> {
    if let Err(cause) = result {
        let (alarm, id) = retained(&output);
        let safe = evidence.can_retain_partial()
            && !evidence.id_reflects(id)
            && check_alarm_output(alarm, mutation, evidence).is_ok();
        let error = uncertain(mutation, "log alarm was accepted", cause);
        return Err(Failure::new(
            screen_details(error, evidence),
            safe.then_some(output),
            WriteDispatch::MayHaveBeenSent,
        ));
    }
    Ok(output)
}

fn with_advice<T>(failure: Failure<T>, message: &str) -> Failure<T> {
    if failure.write_dispatch() != WriteDispatch::MayHaveBeenSent
        || failure
            .error()
            .api_error()
            .and_then(crate::ApiError::observed_status)
            .is_some_and(|status| (400..500).contains(&status))
    {
        return failure;
    }
    let (error, partial, dispatch) = failure.into_parts();
    Failure::new(
        error.with_outer_detail(message.to_owned()),
        partial,
        dispatch,
    )
}

fn ack_id(reply: &Reply, mutation: &Mutation, evidence: &Evidence) -> Result<String, Error> {
    #[derive(Default, Deserialize)]
    struct Ack {
        id: Option<Box<RawValue>>,
        data: Option<Box<RawValue>>,
    }
    let raw: Box<RawValue> = reply.decode(mutation, &Shape::Any, evidence)?;
    fn read(
        raw: &RawValue,
        mutation: &Mutation,
        reply: &Reply,
        evidence: &Evidence,
    ) -> Result<Ack, Error> {
        let text = raw.get();
        if !text.starts_with('{') {
            return Ok(Ack::default());
        }
        crate::wire::strict_json::validate_canonical_shape(text.as_bytes(), &ACK, text.len())
            .map_err(|_| mutation.invalid(reply.status, evidence))?;
        serde_json::from_str(text).map_err(|_| mutation.invalid(reply.status, evidence))
    }
    let ack = read(&raw, mutation, reply, evidence)?;
    let outer = ack.id.as_deref().and_then(scalar_id);
    let inner = if let Some(data) = ack.data {
        read(&data, mutation, reply, evidence)?
            .id
            .as_deref()
            .and_then(scalar_id)
    } else {
        None
    };
    if outer
        .as_ref()
        .zip(inner.as_ref())
        .is_some_and(|(left, right)| left != right)
    {
        return Err(mutation.invalid(reply.status, evidence));
    }
    let id = outer.or(inner).unwrap_or_default();
    if !id.is_empty() && (!PathIds::Strict.allows(&id) || evidence.id_reflects(&id)) {
        return Err(mutation.invalid(reply.status, evidence));
    }
    Ok(id)
}
fn scalar_id(raw: &RawValue) -> Option<String> {
    let value = raw.get();
    match value.as_bytes().first() {
        Some(b'"') => serde_json::from_str::<String>(value)
            .ok()
            .filter(|value| !value.is_empty()),
        Some(b'-' | b'0'..=b'9') => Some(value.into()),
        _ => None,
    }
}

const ACK: Shape<'static> = object!("id", "data");
