use super::*;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet, decide_with_sources},
    options::Options,
};
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct RawSnapshot {
    #[serde(skip_deserializing)]
    guarded: Option<Guarded<Vec<Tag>>>,
}

impl Output for RawSnapshot {
    const SCHEMA: Shape<'static> = TAG_SHAPE;

    fn decode_response(op: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        response.classify(op.id, op.success, (true, op.sensitive, op.retry), false)?;
        if response.clean_receipt().is_none() {
            return Err(Box::new(
                crate::wire::product::operation::unsafe_guard_response(op.id),
            ));
        }
        let evidence = Evidence::from_credentials(&response.credentials);
        let guarded = response.decode_source(&evidence, |body| {
            crate::wire::product::lossy::validate(body, op.cap, |bytes, limit| {
                strict_json::validate_shape(bytes, &Self::SCHEMA, limit)
            })
            .map_err(|_| Box::new(Error::new(ErrorClass::Api)))?;
            decode_snapshot(body).map_err(|_| Box::new(Error::new(ErrorClass::Api)))
        })?;
        Ok(Self {
            guarded: Some(guarded),
        })
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Acknowledgement {
    #[serde(skip)]
    sources: Option<SourceSet>,
}

impl Output for Acknowledgement {
    const SCHEMA: Shape<'static> = Shape::Any;

    fn decode_response(op: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        response.classify(op.id, op.success, (true, op.sensitive, op.retry), false)?;
        response.check_discarded_acknowledgement(op.id)?;
        let evidence = Evidence::from_credentials(&response.credentials);
        let ack = response.decode_source(&evidence, |_| Ok(()))?;
        Ok(Self {
            sources: Some(ack.sources()?.clone()),
        })
    }
}

fn redact_output(evidence: &Evidence, value: &mut Value) {
    if let Some(tags) = value.get_mut("Tags").and_then(Value::as_array_mut) {
        for tag in tags {
            if let Some(system) = tag.get_mut("SystemTag")
                && system.as_bool().is_some_and(|flag| {
                    evidence.credentials().reflects(flag.to_string().as_bytes())
                })
            {
                *system = Value::String("<redacted>".to_owned());
            }
        }
    }
    if let Some(changed) = value.get_mut("Changed")
        && changed
            .as_bool()
            .is_some_and(|flag| evidence.credentials().reflects(flag.to_string().as_bytes()))
    {
        *changed = Value::String("<redacted>".to_owned());
    }
    evidence.redact(value);
    value.sort_all_objects();
}

fn safe_partial(evidence: &Evidence, mut value: Value) -> Value {
    redact_output(evidence, &mut value);
    value
}

fn system_tag_error(op: &str) -> Error {
    Error::new(ErrorClass::Api)
        .with_detail(ErrorDetail::SystemTag)
        .with_outer_detail(SystemTagText(format!(
            "tagging: key is a system tag: {op}: Key must not be a system tag"
        )))
}

fn operation(id: &'static str, write: bool) -> Operation {
    Operation {
        id,
        template: "v2/{}/tag/resource/{}",
        method: if write { Method::PUT } else { Method::GET },
        class: if write {
            Classification::Write
        } else {
            Classification::Read
        },
        retry: if write {
            Retry::Once
        } else {
            Retry::Repeatable
        },
        success: &[StatusCode::OK],
        cap: 4 << 20,
        allow_recovery: !write,
        allow_empty: write,
        no_output: false,
        keep_status: write,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: false,
        reflection: crate::wire::product::operation::Reflection::Redact,
        no_redirect: false,
        report_redirect: write,
        retry_config: retry::Config::default(),
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Sets a user tag while preserving the resource's other user tags.
    pub async fn tag_resource(
        &self,
        ctx: &RequestContext,
        input: TagResourceInput,
    ) -> Result<Value, Failure<Value>> {
        crate::wire::product::exit::finish!("tagging.TagResource", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; resource_id, resource_type, key, value);
            self.replace_tag(
                ctx,
                &input.resource_id,
                &input.resource_type,
                &input.key,
                Some(&input.value),
            )
            .await
        })
    }

    /// Removes a user tag while preserving the resource's other user tags.
    pub async fn untag_resource(
        &self,
        ctx: &RequestContext,
        input: UntagResourceInput,
    ) -> Result<Value, Failure<Value>> {
        crate::wire::product::exit::finish!("tagging.UntagResource", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; resource_id, resource_type, key);
            self.replace_tag(
                ctx,
                &input.resource_id,
                &input.resource_type,
                &input.key,
                None,
            )
            .await
        })
    }

    #[expect(
        clippy::result_large_err,
        reason = "The public API returns Failure by value"
    )]
    async fn replace_tag(
        &self,
        ctx: &RequestContext,
        id: &str,
        resource_type: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<Value, Failure<Value>> {
        let mut evidence = Evidence::for_write();
        self.replace_tag_with_evidence(ctx, id, resource_type, key, value, &mut evidence)
            .await
    }

    #[expect(
        clippy::result_large_err,
        reason = "The public API returns Failure by value"
    )]
    pub(super) async fn replace_tag_with_evidence(
        &self,
        ctx: &RequestContext,
        id: &str,
        resource_type: &str,
        key: &str,
        value: Option<&str>,
        evidence: &mut Evidence,
    ) -> Result<Value, Failure<Value>> {
        let fail = |error| Failure::new(error, None, WriteDispatch::NotSent);
        if id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || resource_type.is_empty()
            || key.is_empty()
        {
            return Err(fail(Error::new(ErrorClass::InvalidInput)));
        }
        let op_id = if value.is_some() {
            "tagging.TagResource"
        } else {
            "tagging.UntagResource"
        };
        if key.starts_with("vng.") {
            return Err(fail(system_tag_error(op_id)));
        }
        let project = self
            .session
            .require_project_id_with_evidence(ctx, evidence)
            .await
            .map_err(|e| fail(*e))?;
        let base = self
            .session
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| fail(Error::new(ErrorClass::InvalidConfig)))?;
        let read = crate::wire::product::operation::GuardOperation::new(operation(op_id, false));
        let write = operation(op_id, true);
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|e| fail(*e))?;
        let empty = SourceSet::default();
        let initial_options = Options::with_sources(&empty);
        let (_, snapshot) = operation::execute_with_evidence::<RawSnapshot>(
            runtime,
            base,
            &read,
            &initial_options,
            &[&project, id],
            &[],
            self.session.bearer_source(),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map_err(|f| {
            let (e, _, _) = f.into_parts();
            fail(e)
        })?;
        let snapshot = snapshot
            .guarded
            .ok_or_else(|| fail(operation::unsafe_guard_response(op_id)))?;
        let snapshot_sources = snapshot.sources().map_err(|error| fail(*error))?.clone();
        let current = snapshot
            .into_checked(evidence)
            .map_err(|error| fail(*error))?;
        if current.iter().any(|tag| tag.system_tag && tag.key == key) {
            return Err(fail(system_tag_error(op_id)));
        }
        let mut next: Vec<Tag> = current.iter().filter(|t| !t.system_tag).cloned().collect();
        let index = next.iter().position(|tag| tag.key == key);
        let previous = index.map(|i| next[i].value.clone());
        let changed = match (index, value) {
            (Some(i), Some(value)) if next[i].value != value => {
                next[i].value = value.to_owned();
                true
            }
            (None, Some(value)) => {
                next.push(Tag {
                    key: key.to_owned(),
                    value: value.to_owned(),
                    ..Tag::default()
                });
                true
            }
            (Some(i), None) => {
                next.remove(i);
                true
            }
            _ => false,
        };
        let output = |tags: &[Tag]| json!({"Tags": tags, "Previous": previous, "Changed": changed});
        if !changed {
            let mut result = output(&current);
            redact_output(evidence, &mut result);
            return Ok(result);
        }
        let requests: Vec<Value> = next
            .iter()
            .map(|tag| json!({"key":tag.key,"value":tag.value}))
            .collect();
        let body = json!({"resourceId":id,"resourceType":resource_type,"tagRequestList":requests});
        let body = crate::model::sorted_value::to_vec(&body)
            .map_err(|_| fail(Error::new(ErrorClass::InvalidInput)))?;
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|e| fail(*e))?;
        let write_options = Options::with_sources(&snapshot_sources);
        let result = operation::execute_with_evidence::<Acknowledgement>(
            runtime,
            base,
            &write,
            &write_options,
            &[&project, id],
            &[],
            self.session.bearer_source(),
            bytes::Bytes::from(body),
            evidence,
        )
        .await;
        let ack_sources = match result {
            Ok((_, ack)) => match ack.sources {
                Some(sources) => sources,
                None => {
                    let failure = Failure::<Value>::new(
                        Error::new(ErrorClass::NotSettled)
                            .with_detail(ErrorDetail::NotSettled)
                            .with_cause(operation::unsafe_guard_response(op_id)),
                        None,
                        WriteDispatch::MayHaveBeenSent,
                    );
                    return Err(evidence.with_partial(
                        failure,
                        safe_partial(evidence, output(&current)),
                        WriteDispatch::MayHaveBeenSent,
                    ));
                }
            },
            Err(failure) => {
                let dispatch = failure.write_dispatch();
                let status = failure
                    .error()
                    .api_error()
                    .and_then(|api| StatusCode::from_u16(api.observed_status()?).ok());
                let rejected = status.is_some_and(|status| {
                    status.is_client_error() && status.as_u16() != 408 && status.as_u16() != 499
                });
                if dispatch == WriteDispatch::NotSent || rejected {
                    let (error, _, _) = failure.into_parts();
                    return Err(Failure::new(error, None, dispatch));
                }
                let failure = Failure::<Value>::wrap(
                    Error::new(ErrorClass::NotSettled).with_detail(ErrorDetail::NotSettled),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                    failure,
                );
                return Err(evidence.with_partial(
                    failure,
                    safe_partial(evidence, output(&current)),
                    WriteDispatch::MayHaveBeenSent,
                ));
            }
        };
        let runtime = self.session.runtime(ctx, &mut jitter).map_err(|e| {
            evidence.with_partial(
                Failure::<Value>::wrap(
                    Error::new(ErrorClass::NotSettled).with_detail(ErrorDetail::NotSettled),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                    fail(*e),
                ),
                safe_partial(evidence, output(&current)),
                WriteDispatch::MayHaveBeenSent,
            )
        })?;
        let mut confirm_sources = snapshot_sources;
        confirm_sources.extend(&ack_sources);
        let confirm_options = Options::with_sources(&confirm_sources);
        let confirmed = operation::execute_with_evidence::<RawSnapshot>(
            runtime,
            base,
            &read,
            &confirm_options,
            &[&project, id],
            &[],
            self.session.bearer_source(),
            bytes::Bytes::new(),
            evidence,
        )
        .await;
        let (_, snapshot) = confirmed.map_err(|failure| {
            let failure = Failure::<Value>::wrap(
                Error::new(ErrorClass::NotSettled).with_detail(ErrorDetail::NotSettled),
                None,
                WriteDispatch::MayHaveBeenSent,
                failure,
            );
            evidence.with_partial(
                failure,
                safe_partial(evidence, output(&current)),
                WriteDispatch::MayHaveBeenSent,
            )
        })?;
        let unconfirmed_guard = |error: Error| {
            evidence.with_partial(
                Failure::<Value>::new(
                    error.with_cause(Error::new(ErrorClass::NotSettled)),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                ),
                safe_partial(evidence, output(&current)),
                WriteDispatch::MayHaveBeenSent,
            )
        };
        let snapshot = snapshot
            .guarded
            .ok_or_else(|| unconfirmed_guard(operation::unsafe_guard_response(op_id)))?;
        let confirm_receipt = snapshot
            .sources()
            .map_err(|error| unconfirmed_guard(*error))?
            .clone();
        confirm_sources.extend(&confirm_receipt);
        let snapshot = snapshot
            .into_checked(evidence)
            .map_err(|error| unconfirmed_guard(*error))?;
        let matched = decide_with_sources(evidence, &confirm_sources, |_| {
            let observed: Vec<_> = snapshot
                .iter()
                .filter(|t| !t.system_tag)
                .map(|t| (&t.key, &t.value))
                .collect();
            observed.len() == next.len()
                && !next.iter().any(|t| !observed.contains(&(&t.key, &t.value)))
        })
        .map_err(|error| unconfirmed_guard(*error))?;
        if !matched {
            return Err(evidence.with_partial(
                Failure::<Value>::new(
                    Error::new(ErrorClass::NotSettled).with_detail(ErrorDetail::NotSettled),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                ),
                safe_partial(evidence, output(&snapshot)),
                WriteDispatch::MayHaveBeenSent,
            ));
        }
        let mut result = output(&snapshot);
        redact_output(evidence, &mut result);
        Ok(result)
    }
}
