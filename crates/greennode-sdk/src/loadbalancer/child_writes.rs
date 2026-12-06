mod support;

use support::{busy_message, screen_body, validate_guard_string};
pub(super) use support::{canonical_field, child_busy, encode_body, lb_busy, not_sent, progress};

use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Serialize;

use crate::model::wire::{WireField, go_json};
use crate::wire::product::{
    evidence::Evidence,
    guard::{AcknowledgedId, Guarded, SourceSet, decide_with_sources, guarded_poll},
    operation::{self, Operation, RouteAuth},
    options::{Options, PathIds},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
};
use crate::wire::strict_json::Shape;
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::wire::{DecodeError, Envelope, Read, screen_input, validate_ids};
use super::{Client, Listener, Policy, Pool, ZonedLoadBalancer, guard};

pub(super) const INTERVAL: Duration = Duration::from_secs(5);
pub(super) const BOUND: Duration = Duration::from_secs(600);
const LOAD_BALANCER: Read = Read {
    id: "loadbalancer.GetLoadBalancer",
    route: "v2/{}/loadBalancers/{}",
};

#[derive(Debug)]
pub(super) struct CompleteRefusal;

impl crate::error::DetailValue for CompleteRefusal {}

pub(super) type WriteResult<T> = Result<T, Failure<T>>;

type Validate = fn(&Read, &str, &Evidence) -> Result<(), Box<Error>>;

pub(super) struct ChildTarget<'a> {
    pub(super) kind: &'static str,
    pub(super) id: &'a str,
    pub(super) read: &'a Read,
    pub(super) ids: &'a [(&'static str, &'a str)],
    pub(super) shape: &'static Shape<'static>,
    pub(super) guard_field: Option<&'static str>,
    pub(super) validate: Validate,
}

pub(super) struct ChildWriter<'a> {
    pub(super) client: &'a Client,
    pub(super) operation: &'static str,
    pub(super) lb_id: &'a str,
    pub(super) evidence: Evidence,
    pub(super) report_redirect: bool,
    acknowledgement: Option<AcknowledgedId>,
    project: Option<String>,
}

pub(super) struct ReadyParent {
    pub(super) lb_type: String,
    pub(super) sources: SourceSet,
}

pub(super) struct ReadyChild<T> {
    pub(super) child: T,
    pub(super) sources: SourceSet,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl<'a> ChildWriter<'a> {
    pub(super) fn new(
        client: &'a Client,
        ctx: &RequestContext,
        operation: &'static str,
        lb_id: &'a str,
        ids: &[(&str, &str)],
    ) -> Result<Self, Box<Error>> {
        validate_ids(operation, ids, PathIds::Strict)?;
        let mut jitter = || client.session.retry_jitter();
        let runtime = client.session.runtime(ctx, &mut jitter)?;
        let mut evidence = Evidence::for_write();
        if let Some(credentials) = runtime.configured_credentials {
            evidence.absorb(credentials);
        }
        screen_input(&evidence, ids.iter().map(|(_, value)| *value))?;
        Ok(Self {
            client,
            operation,
            lb_id,
            evidence,
            report_redirect: false,
            acknowledgement: None,
            project: None,
        })
    }

    pub(super) async fn read_typed<T: PublicOutput + Serialize>(
        &mut self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[(&str, &str)],
        sources: &SourceSet,
        decode: impl FnOnce(&str, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        self.client
            .read_guard(
                ctx,
                super::wire::GuardRead(read),
                ids,
                &[],
                sources,
                &mut self.evidence,
                |text, evidence| {
                    let wrapper = Envelope::parse(text, read, evidence)?;
                    let data = wrapper.canonical_raw(read, evidence, "data")?;
                    decode(data, evidence)
                },
            )
            .await
    }

    pub(super) async fn ready_parent(
        &mut self,
        ctx: &RequestContext,
        gate: &SourceSet,
    ) -> Result<ReadyParent, Box<Error>> {
        let (lb_type, _, sources) = self
            .ready_loop::<()>(ctx, None, gate, |_, _, _| Ok(()), |_, _, _| Ok(()), |()| "")
            .await?;
        Ok(ReadyParent { lb_type, sources })
    }

    pub(super) async fn ready_child<T: WireField + PublicOutput + Serialize>(
        &mut self,
        ctx: &RequestContext,
        child: &ChildTarget<'_>,
        gate: &SourceSet,
        progress_of: impl Fn(&T) -> &str,
    ) -> Result<ReadyChild<T>, Box<Error>> {
        self.ready_child_with(
            ctx,
            child,
            gate,
            |_, _, _| Ok(()),
            |read, row, evidence| read.parse(row, evidence),
            progress_of,
        )
        .await
    }

    pub(super) async fn ready_child_with<T: PublicOutput + Serialize>(
        &mut self,
        ctx: &RequestContext,
        child: &ChildTarget<'_>,
        gate: &SourceSet,
        validate_raw: impl Fn(&Read, &str, &Evidence) -> Result<(), Box<Error>>,
        parse: impl Fn(&Read, &str, &Evidence) -> Result<T, Box<Error>>,
        progress_of: impl Fn(&T) -> &str,
    ) -> Result<ReadyChild<T>, Box<Error>> {
        let (_, child, sources) = self
            .ready_loop(ctx, Some(child), gate, validate_raw, parse, progress_of)
            .await?;
        Ok(ReadyChild {
            child: child
                .ok_or_else(|| Box::new(operation::unsafe_guard_response(self.operation)))?,
            sources,
        })
    }

    async fn ready_loop<T: PublicOutput + Serialize>(
        &mut self,
        ctx: &RequestContext,
        child: Option<&ChildTarget<'_>>,
        gate: &SourceSet,
        validate_raw: impl Fn(&Read, &str, &Evidence) -> Result<(), Box<Error>>,
        parse: impl Fn(&Read, &str, &Evidence) -> Result<T, Box<Error>>,
        progress_of: impl Fn(&T) -> &str,
    ) -> Result<(String, Option<T>, SourceSet), Box<Error>> {
        let clock = self.client.session.clock();
        let wait = ctx.child_with_deadline(clock.monotonic_now() + BOUND);
        let mut continuation = SourceSet::default();
        guarded_poll!(self.evidence, {
            self.ready_time(ctx, &wait, child)?;
            let mut lb_req = gate.clone();
            lb_req.extend(&continuation);
            let lb = self.parent(&wait, &lb_req).await;
            self.ready_time(ctx, &wait, child)?;
            let lb = lb?;
            let lb_sources = lb.sources()?.clone();
            let (status, lb_type) = lb.recheck(&self.evidence)?;
            if !lb_busy(status) {
                let Some(child) = child else {
                    return Ok((lb_type.clone(), None, lb_sources));
                };
                let mut child_req = gate.clone();
                child_req.extend(&lb_sources);
                let row = self
                    .read_typed(&wait, child.read, child.ids, &child_req, |raw, evidence| {
                        if let Some(field) = child.guard_field {
                            validate_guard_string(child.read, raw, field, evidence)?;
                        }
                        validate_raw(child.read, raw, evidence)?;
                        let canonical =
                            guard::canonical_json(child.read, raw, child.shape, evidence)?;
                        (child.validate)(child.read, &canonical, evidence)?;
                        progress(child.read, &canonical, child.id, evidence)?;
                        parse(child.read, &canonical, evidence)
                    })
                    .await;
                self.ready_time(ctx, &wait, Some(child))?;
                let row = row?;
                let child_sources = row.sources()?.clone();
                let (lb_status, lb_type) = lb.recheck(&self.evidence)?;
                let lb_type = lb_type.clone();
                let value = row.into_checked(&self.evidence)?;
                if !child_busy(progress_of(&value)) && !lb_busy(lb_status) {
                    let mut sources = lb_sources;
                    sources.extend(&child_sources);
                    return Ok((lb_type, Some(value), sources));
                }
                continuation = lb_sources;
                continuation.extend(&child_sources);
            } else {
                continuation = lb_sources;
            }
            wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                .wait(clock)
                .await;
        });
    }

    async fn ready_for_retry(
        &mut self,
        ctx: &RequestContext,
        child: Option<&ChildTarget<'_>>,
        gate: &SourceSet,
    ) -> Result<SourceSet, Box<Error>> {
        let Some(child) = child else {
            return self
                .ready_parent(ctx, gate)
                .await
                .map(|ready| ready.sources);
        };
        match child.read.id {
            "loadbalancer.GetListener" => self
                .ready_child::<Listener>(ctx, child, gate, |row| &row.progress_status)
                .await
                .map(|ready| ready.sources),
            "loadbalancer.GetPool" => self
                .ready_child::<Pool>(ctx, child, gate, |row| &row.progress_status)
                .await
                .map(|ready| ready.sources),
            _ => self
                .ready_child::<Policy>(ctx, child, gate, |row| &row.progress_status)
                .await
                .map(|ready| ready.sources),
        }
    }

    pub(super) async fn parent(
        &mut self,
        ctx: &RequestContext,
        sources: &SourceSet,
    ) -> Result<Guarded<(String, String)>, Box<Error>> {
        let lb_id = self.lb_id;
        let row = self
            .read_typed(
                ctx,
                &LOAD_BALANCER,
                &[("LoadBalancerID", lb_id)],
                sources,
                |data, evidence| {
                    let ZonedLoadBalancer(parent) =
                        guard::parse(&LOAD_BALANCER, data, &guard::LOAD_BALANCER, evidence)?;
                    validate_guard_string(&LOAD_BALANCER, data, "type", evidence)?;
                    screen_input(evidence, [parent.r#type.as_str()])?;
                    progress(&LOAD_BALANCER, data, lb_id, evidence)?;
                    Ok(guard::ParentState {
                        uuid: parent.uuid,
                        r#type: parent.r#type,
                        progress_status: parent.progress_status,
                    })
                },
            )
            .await?;
        row.try_map(&self.evidence, |parent| {
            Ok((parent.progress_status, parent.r#type))
        })
    }

    pub(super) async fn settle_child<T: WireField + PublicOutput + Serialize>(
        &mut self,
        ctx: &RequestContext,
        wait: &RequestContext,
        target: &ChildTarget<'_>,
        creating: bool,
        last: &mut T,
        fields: impl Fn(&T) -> (&str, &str),
    ) -> Result<SourceSet, Box<Error>> {
        let clock = self.client.session.clock();
        let ack_sources = self
            .acknowledgement
            .as_ref()
            .map_or_else(SourceSet::default, AcknowledgedId::sources);
        let mut continuation = SourceSet::default();
        guarded_poll!(self.evidence, {
            wait.child_with_deadline(clock.monotonic_now() + INTERVAL)
                .wait(clock)
                .await;
            self.confirm_time(ctx, wait, target)?;
            self.check_acknowledgement(target)?;
            let mut req_sources = ack_sources.clone();
            req_sources.extend(&continuation);
            let row = self
                .read_typed(
                    wait,
                    target.read,
                    target.ids,
                    &req_sources,
                    |data, evidence| {
                        let row: T = guard::parse(target.read, data, target.shape, evidence)?;
                        let (id, status) = fields(&row);
                        if id != target.id || status.is_empty() {
                            return Err(target
                                .read
                                .decode_error(evidence, DecodeError::InvalidShape));
                        }
                        screen_input(evidence, [id, status])?;
                        Ok(row)
                    },
                )
                .await;
            self.confirm_time(ctx, wait, target)?;
            self.check_acknowledgement(target)?;
            let row = match row {
                Ok(row) => row,
                Err(error) if creating => {
                    let absence = match error.absence_sources(
                        target.read.absence(),
                        &super::child_deletes::path_values(target.ids),
                    ) {
                        Ok(Some(absence)) => absence,
                        Ok(None) => return Err(self.unconfirmed(target, *error)),
                        Err(refusal) => {
                            return Err(self.unconfirmed(target, *refusal.into_error(*error)));
                        }
                    };
                    let mut decision = ack_sources.clone();
                    decision.extend(&absence);
                    decide_with_sources(&self.evidence, &decision, |_| ())
                        .map_err(|error| self.unconfirmed(target, *error))?;
                    continuation = absence;
                    continue;
                }
                Err(error) => return Err(self.unconfirmed(target, *error)),
            };
            let row_sources = row
                .sources()
                .map_err(|error| self.unconfirmed(target, *error))?
                .clone();
            let created = fields(
                row.recheck(&self.evidence)
                    .map_err(|error| self.unconfirmed(target, *error))?,
            )
            .1 == "CREATED";
            let parent = if created {
                let mut parent_req = ack_sources.clone();
                parent_req.extend(&row_sources);
                let parent = self.parent(wait, &parent_req).await;
                self.confirm_time(ctx, wait, target)?;
                self.check_acknowledgement(target)?;
                Some(parent.map_err(|error| self.unconfirmed(target, *error))?)
            } else {
                None
            };
            let parent_sources = parent
                .as_ref()
                .map(|parent| parent.sources().cloned())
                .transpose()
                .map_err(|error| self.unconfirmed(target, *error))?;
            if self.child_settled(target, row, parent, last, &fields)? {
                let mut settled = row_sources;
                if let Some(parent_sources) = parent_sources {
                    settled.extend(&parent_sources);
                }
                return Ok(settled);
            }
            continuation = row_sources;
            if let Some(parent_sources) = parent_sources {
                continuation.extend(&parent_sources);
            }
        });
    }

    fn child_settled<T>(
        &self,
        target: &ChildTarget<'_>,
        row: Guarded<T>,
        parent: Option<Guarded<(String, String)>>,
        last: &mut T,
        fields: impl Fn(&T) -> (&str, &str),
    ) -> Result<bool, Box<Error>> {
        let unconfirmed = |error: Box<Error>| self.unconfirmed(target, *error);
        let row = row.into_checked(&self.evidence).map_err(unconfirmed)?;
        let parent = parent
            .map(|parent| parent.into_checked(&self.evidence))
            .transpose()
            .map_err(unconfirmed)?;
        let failed = fields(&row).1 == "ERROR";
        *last = row;
        if failed {
            return Err(self.failed(target.kind, target.id));
        }
        match parent {
            Some((status, _)) if status == "ERROR" => Err(self.failed("load balancer", self.lb_id)),
            Some((status, _)) => Ok(!lb_busy(&status)),
            None => Ok(false),
        }
    }

    pub(super) fn fallback_sources(
        &self,
        error: &Error,
        method: Method,
        target: &ChildTarget<'_>,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        self.client.fallback_sources(
            error,
            (self.operation, method, target.read.route, target.ids),
            (self.project.as_deref(), &self.evidence),
            |_, body, evidence| {
                crate::wire::product::response::inspect_error_body_message(
                    body,
                    evidence.credentials(),
                    busy_message,
                ) == Some(true)
            },
        )
    }

    pub(super) async fn send<O>(
        &mut self,
        ctx: &RequestContext,
        method: Method,
        target: &ChildTarget<'_>,
        body: Bytes,
        busy_child: Option<&ChildTarget<'_>>,
        sources: &SourceSet,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        let retry = if method == Method::POST {
            Retry::NonIdempotent
        } else {
            Retry::Repeatable
        };
        let failure = match self
            .send_once(ctx, &method, target, body.clone(), retry, sources)
            .await
        {
            Ok(reply) => return Ok(reply),
            Err(failure) => failure,
        };
        let busy_sources = match self.fallback_sources(failure.error(), method.clone(), target) {
            Ok(Some(sources)) => sources,
            Ok(None) => return Err(failure),
            Err(refusal) => {
                let (error, partial, dispatch) = failure.into_parts();
                return Err(Failure::new(*refusal.into_error(error), partial, dispatch));
            }
        };
        let mut retry_gate = sources.clone();
        retry_gate.extend(&busy_sources);
        let retry_ready = self
            .ready_for_retry(ctx, busy_child, &retry_gate)
            .await
            .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
        let mut retry_sources = retry_gate;
        retry_sources.extend(&retry_ready);
        self.send_once(ctx, &method, target, body, retry, &retry_sources)
            .await
            .map_err(|failure: Failure<O>| {
                Failure::new(failure.into_parts().0, None, WriteDispatch::MayHaveBeenSent)
            })
    }

    pub(super) async fn send_once<O>(
        &mut self,
        ctx: &RequestContext,
        method: &Method,
        target: &ChildTarget<'_>,
        body: Bytes,
        retry: Retry,
        sources: &SourceSet,
    ) -> Result<crate::wire::product::sender::Response, Failure<O>> {
        let session = &self.client.session;
        let mut jitter = || session.retry_jitter();
        let runtime = session.runtime(ctx, &mut jitter).map_err(not_sent)?;
        screen_body(&body, &self.evidence).map_err(not_sent)?;
        let project = session
            .require_project_id_with_evidence(ctx, &mut self.evidence)
            .await
            .map_err(|error| {
                Failure::new(
                    self.evidence.screen_error(*error),
                    None,
                    WriteDispatch::NotSent,
                )
            })?;
        self.project = Some(project);
        let path: Vec<_> = std::iter::once(self.project.as_deref().unwrap_or_default())
            .chain(target.ids.iter().map(|(_, id)| *id))
            .collect();
        screen_input(&self.evidence, path.iter().copied()).map_err(not_sent)?;
        screen_body(&body, &self.evidence).map_err(not_sent)?;
        let base = session.endpoints().vlb.as_ref().ok_or_else(|| {
            Failure::new(
                Error::new(ErrorClass::InvalidConfig),
                None,
                WriteDispatch::NotSent,
            )
        })?;
        let op = Operation {
            id: self.operation,
            template: target.read.route,
            method: method.clone(),
            class: Classification::Write,
            retry,
            success: &[StatusCode::OK, StatusCode::ACCEPTED],
            cap: 8 << 20,
            allow_recovery: true,
            allow_empty: true,
            no_output: *method != Method::POST,
            keep_status: false,
            raw_body: false,
            overflow_overrides_status: false,
            sensitive: false,
            reflection: crate::wire::product::operation::Reflection::Redact,
            no_redirect: false,
            report_redirect: self.report_redirect,
            retry_config: retry::Config::default(),
        };
        let reply = operation::execute_raw(
            runtime,
            base,
            &op,
            &Options {
                failure_rule: super::write::busy_rule(),
                ..Options::with_sources(sources)
            },
            &path,
            &[],
            RouteAuth::Bearer(session.bearer_source()),
            body,
            &mut self.evidence,
        )
        .await
        .map_err(|failure| {
            let (error, _, dispatch) = failure.into_parts();
            Failure::new(self.evidence.screen_error(error), None, dispatch)
        })?;
        let status = reply.status;
        if op.success.contains(&status) {
            return Ok(reply);
        }
        let refusal = status.is_client_error();
        reply
            .classify(op.id, op.success, (true, false, op.retry), false)
            .map_err(|error| {
                let error = reply.with_absence(*error);
                if let Some(guard) = super::write::busy_capture_failure(
                    &reply,
                    &error,
                    &self.evidence,
                    |body, evidence| {
                        crate::wire::product::response::inspect_error_body_message(
                            body,
                            evidence.credentials(),
                            busy_message,
                        ) == Some(true)
                    },
                ) {
                    return Failure::new(*guard, None, WriteDispatch::MayHaveBeenSent);
                }
                let mut error = self.evidence.screen_error(error);
                if refusal {
                    error = error.with_outer_detail(CompleteRefusal);
                }
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
        Ok(reply)
    }

    pub(super) fn acknowledged_id<O>(
        &mut self,
        reply: &crate::wire::product::sender::Response,
        list: &str,
        no_wait: bool,
    ) -> Result<String, Failure<O>> {
        let status = reply.status;
        let receipt = reply.clean_receipt().ok_or_else(|| {
            self.create_failure(
                Failure::new(
                    operation::unsafe_guard_response(self.operation),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                ),
                list,
            )
        })?;
        let id = receipt.decode(|body| {
            let text = go_json(body);
            let read = Read {
                id: self.operation,
                route: "",
            };
            let parsed_id = if body.is_empty() {
                Ok(String::new())
            } else {
                crate::wire::strict_json::validate(text.as_bytes(), &[], text.len())
                    .map_err(|_| read.decode_error(&self.evidence, DecodeError::InvalidShape))
                    .and_then(|()| Envelope::parse(&text, &read, &self.evidence))
                    .and_then(|fields| {
                        canonical_field::<String>(&fields, &read, &self.evidence, "uuid")
                    })
            };
            let id = parsed_id.map_err(|error| {
                self.create_failure(
                    Failure::new(*error, None, WriteDispatch::MayHaveBeenSent),
                    list,
                )
            })?;
            let valid = if no_wait {
                PathIds::WithUnderscore
            } else {
                PathIds::Strict
            };
            let id = (valid.allows(&id) && !self.evidence.id_reflects(&id)).then_some(id);
            let id = id.ok_or_else(|| {
                let message = format!("create response had no id; the resource may exist, check with {list} and match the name exactly");
                let error = self.evidence.screen_error(Error::from_api(ApiError::without_fallback(
                    self.operation, Some(status.as_u16()), crate::error::SafeText::new("", &[]),
                    crate::error::SafeText::new(&message, &[]), false,
                )));
                Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
            })?;
            Ok(id)
        })?;
        let acknowledgement = receipt
            .bind_id(&id)
            .and_then(|acknowledgement| {
                acknowledgement.recheck(&self.evidence)?;
                Ok(acknowledgement)
            })
            .map_err(|error| {
                self.create_failure(
                    Failure::new(*error, None, WriteDispatch::MayHaveBeenSent),
                    list,
                )
            })?;
        self.acknowledgement = Some(acknowledgement);
        Ok(id)
    }

    pub(super) fn check_acknowledgement(&self, target: &ChildTarget<'_>) -> Result<(), Box<Error>> {
        self.acknowledgement.as_ref().map_or(Ok(()), |receipt| {
            receipt
                .recheck(&self.evidence)
                .map(drop)
                .map_err(|error| self.unconfirmed(target, *error))
        })
    }
}
