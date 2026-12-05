use super::wire::{DecodeError, Field, WireField, go_json, response_error};
use super::write::{
    Settlement, Write, guard_operation, not_sent, rejected_response, write_operation,
};
use super::{Client, LoadBalancer, invalid_input, path_ids};
use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::Evidence,
    guard::{ConfirmationTarget, Guarded, SourceSet, decide_with_sources, guarded_poll},
    identifier,
    operation::Operation,
    output::{FieldScan, PublicOutput},
};
use crate::wire::strict_json::{self, Shape, ShapeField};
use crate::{Error, Failure, RequestContext, WriteDispatch};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use serde_json::{Value, json};
use std::time::Duration;

const COLLECTION: &str = "v1/global-load-balancers";
const RESOURCE: &str = "v1/global-load-balancers/{}";
const CREATE: &str = "globalloadbalancer.CreateLoadBalancer";
const DELETE: &str = "globalloadbalancer.DeleteLoadBalancer";
const LAYER_FOUR: &str = "Layer 4";
const CREATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const DELETE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Selects the name and package for a credit-funded Layer 4 load balancer.
#[derive(Clone)]
pub struct CreateLoadBalancerInput {
    /// Name for the new load balancer.
    pub name: String,
    /// Package identifier.
    pub package_id: String,
    /// Optional description. Omitted from the request when empty.
    pub description: String,
}

crate::error::debug_record!(CreateLoadBalancerInput {
    name,
    package_id,
    description
});

impl CreateLoadBalancerInput {
    /// Creates input for a named load balancer with the selected package.
    pub fn new(name: impl Into<String>, package_id: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            package_id: package_id.into(),
            description: String::new(),
        }
    }
}

/// The confirmed load balancer or its last safely retained identity and state.
#[derive(Clone, PartialEq)]
pub struct CreateLoadBalancerOutput {
    /// Load balancer details established by confirmation reads.
    pub load_balancer: LoadBalancer,
    redact_user_id: bool,
}

crate::wire::product::output::public_fields!(CreateLoadBalancerOutput { load_balancer; redact_user_id });

impl Serialize for CreateLoadBalancerOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut output = serializer.serialize_struct("CreateLoadBalancerOutput", 1)?;
        output.serialize_field("LoadBalancer", &ConfirmedLoadBalancer(self))?;
        output.end()
    }
}

struct ConfirmedLoadBalancer<'a>(&'a CreateLoadBalancerOutput);

impl Serialize for ConfirmedLoadBalancer<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let lb = &self.0.load_balancer;
        if !self.0.redact_user_id {
            return lb.serialize(serializer);
        }
        let mut output = serializer.serialize_struct("LoadBalancer", 12)?;
        output.serialize_field("ID", &identifier::checked(&lb.id))?;
        output.serialize_field("Name", &lb.name)?;
        output.serialize_field("Description", &lb.description)?;
        output.serialize_field("Status", &lb.status)?;
        output.serialize_field("Package", &lb.package)?;
        output.serialize_field("Type", &lb.r#type)?;
        output.serialize_field("UserID", &identifier::checked("<redacted>"))?;
        output.serialize_field("CreatedAt", &lb.created_at)?;
        output.serialize_field("UpdatedAt", &lb.updated_at)?;
        output.serialize_field("DeletedAt", &lb.deleted_at)?;
        output.serialize_field("VIPs", &lb.vips)?;
        output.serialize_field("Domains", &lb.domains)?;
        output.end()
    }
}

/// Selects the load balancer to delete.
#[derive(Clone)]
pub struct DeleteLoadBalancerInput {
    /// Target load balancer identifier.
    pub load_balancer_id: String,
}

crate::error::debug_record!(DeleteLoadBalancerInput { load_balancer_id });

impl DeleteLoadBalancerInput {
    /// Selects the target load balancer by its identifier.
    pub fn new(load_balancer_id: impl Into<String>) -> Self {
        Self {
            load_balancer_id: load_balancer_id.into(),
        }
    }
}

/// Identifies the target and whether its absence was confirmed.
#[derive(Clone, PartialEq)]
pub struct DeleteLoadBalancerOutput {
    /// Target load balancer identifier.
    pub load_balancer_id: String,
    /// Whether the service confirmed absence after deletion.
    pub deleted: bool,
    redact_deleted: bool,
}

crate::wire::product::output::public_fields!(DeleteLoadBalancerOutput { load_balancer_id, deleted; redact_deleted });

impl Serialize for DeleteLoadBalancerOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut output = serializer.serialize_struct("DeleteLoadBalancerOutput", 2)?;
        output.serialize_field(
            "LoadBalancerID",
            &identifier::checked(&self.load_balancer_id),
        )?;
        if self.redact_deleted {
            output.serialize_field("Deleted", "<redacted>")?;
        } else {
            output.serialize_field("Deleted", &self.deleted)?;
        }
        output.end()
    }
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Submits one credit-funded create and waits for the exact load balancer to become active.
    pub async fn create_load_balancer(
        &self,
        ctx: &RequestContext,
        input: CreateLoadBalancerInput,
    ) -> Result<CreateLoadBalancerOutput, Failure<CreateLoadBalancerOutput>> {
        crate::wire::product::exit::finish!("globalloadbalancer.CreateLoadBalancer", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, package_id, description);
            for (field, value) in [("Name", &input.name), ("PackageID", &input.package_id)] {
                if value.is_empty() {
                    return Err(not_sent(invalid_input(format!(
                        "{CREATE} requires {field}"
                    ))));
                }
            }
            let operation = write_operation(CREATE, COLLECTION, Method::POST);
            let mut write = self.start_write(CREATE)?;
            let mut body = json!({"name": input.name, "package": input.package_id, "paymentFlow": "automated", "type": LAYER_FOUR});
            if !input.description.is_empty() {
                body["description"] = Value::String(input.description);
            }
            let no_sources = SourceSet::default();
            let reply = write
                .request(ctx, &operation, &[], Some(&body), &no_sources)
                .await
                .map_err(|failure| write.rejection(failure, None, "create request unconfirmed"))?;
            let acknowledged = if operation.success.contains(&reply.status) {
                let receipt = reply.clean_receipt().ok_or_else(|| {
                    write.finish(Settlement::Unknown("create request unconfirmed"), None)
                })?;
                let accepted: Accepted = receipt
                    .decode(|body| decode(&operation, body, &ACCEPTED_SHAPE))
                    .map_err(|_| {
                        write.finish(Settlement::Unknown("create request unconfirmed"), None)
                    })?;
                receipt
                    .bind_id(&accepted.load_balancer.0.id)
                    .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?
            } else if reply.status.is_client_error() {
                return Err(Failure::new(
                    rejected_response(&operation, &reply, Some(&body), None),
                    None,
                    crate::WriteDispatch::MayHaveBeenSent,
                ));
            } else {
                return Err(write.finish(Settlement::Unknown("create request unconfirmed"), None));
            };
            let invalid = |write: &Write<'_>| {
                write.finish(
                    Settlement::Unknown("create response lacks a valid ID"),
                    None,
                )
            };
            let id = acknowledged
                .recheck(&write.evidence)
                .map_err(|_| invalid(&write))?;
            if !crate::wire::product::options::PathIds::Strict.allows(id) {
                return Err(write.finish(
                    Settlement::Unknown("create response lacks a valid ID"),
                    None,
                ));
            }
            let ack_sources = acknowledged.sources();
            let wait = write.wait_context(ctx, CREATE_TIMEOUT);
            let mut observed = LoadBalancer {
                id: id.to_owned(),
                ..Default::default()
            };
            let mut continuation = SourceSet::default();
            let reason = guarded_poll!(write.evidence, {
                if write.interrupted(&wait) {
                    break Settlement::Unknown("create confirmation interrupted");
                }
                let mut sources = ack_sources.clone();
                sources.extend(&continuation);
                let Ok(guarded) = write
                    .load_balancer_detail(
                        &wait,
                        ConfirmationTarget::Acknowledged(&acknowledged),
                        &sources,
                    )
                    .await
                else {
                    break Settlement::Unknown("create confirmation interrupted");
                };
                if write.interrupted(&wait) || acknowledged.recheck(&write.evidence).is_err() {
                    break Settlement::Unknown("create confirmation interrupted");
                }
                let Ok(current) = guarded.sources().cloned() else {
                    break Settlement::Unknown("create confirmation interrupted");
                };
                let Ok(detail) = guarded.into_checked(&write.evidence) else {
                    break Settlement::Unknown("create confirmation interrupted");
                };
                let mut decision_sources = ack_sources.clone();
                decision_sources.extend(&current);
                if detail.id.0 != id
                    || detail.name.0 != input.name
                    || detail.package.0 != input.package_id
                    || detail.kind.0 != LAYER_FOUR
                {
                    break Settlement::Unknown("create detail does not match");
                }
                match crate::go_text::go_upper(&detail.status.0).as_str() {
                    "ACTIVE" => {
                        let output = create_output(detail.into(), &write.evidence);
                        match decide_with_sources(&write.evidence, &decision_sources, |_| {
                            write.safe_output(&output).then_some(output)
                        }) {
                            Ok(Some(output)) => return Ok(output),
                            Ok(None) => break Settlement::Unknown("output withheld"),
                            Err(_) => break Settlement::Unknown("create confirmation interrupted"),
                        }
                    }
                    "ERROR" => {
                        if decide_with_sources(&write.evidence, &decision_sources, |_| ()).is_ok() {
                            break Settlement::Failed;
                        }
                        break Settlement::Unknown("create confirmation interrupted");
                    }
                    "CREATING" | "PENDING" | "PROVISIONING" | "UPDATING" => {
                        observed = detail.into();
                        continuation = current;
                    }
                    _ => break Settlement::Unknown("create status unrecognized"),
                }
                write.pause(&wait).await;
            });
            let partial = acknowledged
                .recheck(&write.evidence)
                .ok()
                .map(|_| create_output(observed, &write.evidence));
            Err(write.finish(reason, partial))
        })
    }

    /// Deletes the exact Layer 4 load balancer after preflight and confirms its absence.
    pub async fn delete_load_balancer(
        &self,
        ctx: &RequestContext,
        input: DeleteLoadBalancerInput,
    ) -> Result<DeleteLoadBalancerOutput, Failure<DeleteLoadBalancerOutput>> {
        crate::wire::product::exit::finish!("globalloadbalancer.DeleteLoadBalancer", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; load_balancer_id);
            let operation = write_operation(DELETE, RESOURCE, Method::DELETE);
            let id = &input.load_balancer_id;
            let path = path_ids(&operation, &[("LoadBalancerID", id)])
                .map_err(|message| not_sent(invalid_input(message)))?;
            let mut write = self.start_write(DELETE)?;
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Error::new(crate::ErrorClass::InvalidConfig)));
            }
            let invalid = || {
                not_sent(crate::wire::product::operation::unsafe_guard_response(
                    DELETE,
                ))
            };
            let endpoints = self.session.endpoints();
            let base = endpoints
                .global_load_balancer
                .as_ref()
                .ok_or_else(invalid)?;
            let dashboard = endpoints.dashboard.as_ref().ok_or_else(invalid)?;
            let target = url::Url::parse(&base.route(COLLECTION, &[id]).map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
            let caller = url::Url::parse(
                &dashboard
                    .route("accounts-api/v1/auth/userinfo", &[])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let request = |op, method, route, url| {
                crate::wire::product::target_lock::TargetRequest::new(
                    op,
                    method,
                    route,
                    url,
                    bytes::Bytes::new(),
                )
            };
            let lock = crate::wire::product::target_lock::TargetLock::new(
                request(
                    "globalloadbalancer.WriteDetail",
                    Method::GET,
                    RESOURCE,
                    target.clone(),
                ),
                vec![request(
                    "iam.GetCallerIdentity",
                    Method::GET,
                    "accounts-api/v1/auth/userinfo",
                    caller,
                )],
                request(DELETE, Method::DELETE, RESOURCE, target.clone()),
                vec![request(
                    "globalloadbalancer.WriteDetail",
                    Method::GET,
                    RESOURCE,
                    target,
                )],
                (self.session.region(), "glb", None, false),
            )
            .map_err(|error| not_sent(*error))?;
            write.lock = Some(std::sync::Arc::new(lock));
            let no_sources = SourceSet::default();
            let first = write
                .load_balancer_detail(ctx, ConfirmationTarget::Explicit(id), &no_sources)
                .await;
            let detail = match first {
                Ok(detail) => detail,
                Err(_)
                    if write
                        .lock
                        .as_ref()
                        .is_some_and(|lock| lock.restart_after_unauthorized()) =>
                {
                    write
                        .load_balancer_detail(ctx, ConfirmationTarget::Explicit(id), &no_sources)
                        .await
                        .map_err(|error| not_sent(*error))?
                }
                Err(error) => return Err(not_sent(*error)),
            };
            let preflight_sources = detail.sources().map_err(|error| not_sent(*error))?.clone();
            let detail = detail
                .into_checked(&write.evidence)
                .map_err(|error| not_sent(*error))?;
            if detail.id.0 != *id
                || detail.kind.0 != LAYER_FOUR
                || !(crate::go_text::go_equal_fold(&detail.status.0, "ACTIVE")
                    || crate::go_text::go_equal_fold(&detail.status.0, "ERROR"))
            {
                return Err(not_sent(invalid_input(
                    "preflight resource is not eligible for deletion".into(),
                )));
            }
            let origin_project = self
                .session
                .project_id_context(ctx)
                .await
                .map_err(|error| not_sent(*error))?;
            write
                .lock
                .as_ref()
                .ok_or_else(invalid)?
                .activate(
                    &write.evidence,
                    &preflight_sources,
                    origin_project.as_deref(),
                )
                .map_err(|error| not_sent(*error))?;
            let output = |write: &Write<'_>, deleted| delete_output(id, deleted, &write.evidence);
            let reply = match write
                .request(ctx, &operation, &path, None, &preflight_sources)
                .await
            {
                Ok(reply) => reply,
                Err(failure) => {
                    return Err(write.rejection(
                        failure,
                        Some(output(&write, false)),
                        "delete request unconfirmed",
                    ));
                }
            };
            drop(preflight_sources);
            if reply.status.is_client_error() {
                return Err(Failure::new(
                    rejected_response(&operation, &reply, None, None),
                    None,
                    crate::WriteDispatch::MayHaveBeenSent,
                ));
            }
            if !operation.success.contains(&reply.status) {
                return Err(write.finish(
                    Settlement::Unknown("delete request unconfirmed"),
                    Some(output(&write, false)),
                ));
            }
            let wait = write.wait_context(ctx, DELETE_TIMEOUT);
            let mut continuation = SourceSet::default();
            let reason = guarded_poll!(write.evidence, {
                if write.interrupted(&wait) {
                    break Settlement::Unknown("delete confirmation interrupted");
                }
                let current = write
                    .load_balancer_detail(&wait, ConfirmationTarget::Explicit(id), &continuation)
                    .await;
                if write.interrupted(&wait) {
                    break Settlement::Unknown("delete confirmation interrupted");
                }
                match current {
                    Ok(guarded) => {
                        let current_sources = match guarded.sources().cloned() {
                            Ok(sources) => sources,
                            Err(error) => {
                                break Settlement::Unreadable(
                                    "delete confirmation interrupted",
                                    error,
                                );
                            }
                        };
                        match guarded.into_checked(&write.evidence) {
                            Ok(detail) if detail.id.0 != *id => {
                                break Settlement::Unknown("delete detail ID mismatch");
                            }
                            Ok(_) => {
                                continuation = current_sources;
                                write.pause(&wait).await;
                            }
                            Err(error) => {
                                break Settlement::Unreadable(
                                    "delete confirmation interrupted",
                                    error,
                                );
                            }
                        }
                    }
                    Err(error) => {
                        let target =
                            AbsenceRoute::global("globalloadbalancer.WriteDetail", "GET", RESOURCE);
                        let Some(absence) = error.absence_sources(target, &[id]) else {
                            break Settlement::Unreadable("delete confirmation interrupted", error);
                        };
                        let mut decision_sources = continuation.clone();
                        decision_sources.extend(&absence);
                        let out = output(&write, true);
                        match decide_with_sources(&write.evidence, &decision_sources, |_| {
                            write.safe_output(&out).then_some(out)
                        }) {
                            Ok(Some(out)) => return Ok(out),
                            Ok(None) => break Settlement::Unknown("output withheld"),
                            Err(refusal) => {
                                break Settlement::Unreadable(
                                    "delete confirmation interrupted",
                                    refusal,
                                );
                            }
                        }
                    }
                }
            });
            Err(write.finish(reason, Some(output(&write, false))))
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Detail {
    id: Field<String>,
    name: Field<String>,
    package: Field<String>,
    status: Field<String>,
    #[serde(rename = "type")]
    kind: Field<String>,
}

crate::error::debug_record!(Detail unit);

impl PublicOutput for Detail {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.field(&self.id.0, identifier, "id", "id")
            || scan.field(&self.name.0, identifier, "name", "name")
            || scan.field(&self.package.0, identifier, "package", "package")
            || scan.field(&self.status.0, identifier, "status", "status")
            || scan.field(&self.kind.0, identifier, "type", "kind")
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(default)]
struct Accepted {
    #[serde(rename = "globalLoadBalancer")]
    load_balancer: Field<LoadBalancer>,
}

const ACCEPTED_SHAPE: Shape<'static> = Shape::Object(&[ShapeField {
    name: "globalLoadBalancer",
    shape: LoadBalancer::SHAPE,
}]);
const DETAIL_SHAPE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "id",
        shape: Shape::Any,
    },
    ShapeField {
        name: "name",
        shape: Shape::Any,
    },
    ShapeField {
        name: "package",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
    ShapeField {
        name: "type",
        shape: Shape::Any,
    },
]);

impl Write<'_> {
    async fn load_balancer_detail(
        &mut self,
        ctx: &RequestContext,
        target: ConfirmationTarget<'_>,
        sources: &SourceSet,
    ) -> Result<Guarded<Detail>, Box<Error>> {
        let id = target.checked(&self.evidence)?;
        let operation = guard_operation("globalloadbalancer.WriteDetail", RESOURCE);
        let reply = self
            .guard_on(
                ctx,
                &operation,
                self.client
                    .session
                    .endpoints()
                    .global_load_balancer
                    .as_ref(),
                &[id],
                sources,
            )
            .await
            .map_err(|failure| Box::new(failure.into_parts().0))?;
        target.checked(&self.evidence)?;
        match reply.status {
            StatusCode::OK => reply.decode_source(&self.evidence, |body| {
                decode_with(
                    &operation,
                    body,
                    &DETAIL_SHAPE,
                    strict_json::validate_canonical_shape,
                )
            }),
            _ => {
                let error = rejected_response(&operation, &reply, None, Some("response withheld"));
                Err(Box::new(reply.with_absence(error)))
            }
        }
    }
}

pub(super) fn decode<T: serde::de::DeserializeOwned + Default>(
    operation: &Operation,
    bytes: &[u8],
    shape: &Shape<'_>,
) -> Result<T, Box<Error>> {
    decode_with(operation, bytes, shape, strict_json::validate_shape)
}

pub(super) fn decode_with<T: serde::de::DeserializeOwned + Default>(
    operation: &Operation,
    bytes: &[u8],
    shape: &Shape<'_>,
    validate: impl FnOnce(&[u8], &Shape<'_>, usize) -> Result<(), strict_json::Error>,
) -> Result<T, Box<Error>> {
    let body = go_json(bytes);
    let raw = serde_json::from_str::<Option<&serde_json::value::RawValue>>(&body)
        .map_err(|_| Box::new(response_error(operation, DecodeError::MalformedJson)))?;
    if operation.reflection == crate::wire::product::operation::Reflection::Guard
        && strict_json::FieldNames::Canonical.has_case_variant(body.as_bytes(), shape)
    {
        return Err(Box::new(
            crate::wire::product::operation::unsafe_guard_response(operation.id)
                .with_outer_detail(DecodeError::InvalidShape),
        ));
    }
    if bytes.len() > operation.cap {
        return Err(Box::new(response_error(
            operation,
            DecodeError::InvalidShape,
        )));
    }
    validate(body.as_bytes(), shape, body.len())
        .map_err(|_| Box::new(response_error(operation, DecodeError::InvalidShape)))?;
    raw.map(|raw| {
        serde_json::from_str(raw.get())
            .map_err(|_| Box::new(response_error(operation, DecodeError::InvalidShape)))
    })
    .transpose()
    .map(Option::unwrap_or_default)
}

impl From<Detail> for LoadBalancer {
    fn from(value: Detail) -> Self {
        Self {
            id: value.id.0,
            name: value.name.0,
            package: value.package.0,
            status: value.status.0,
            r#type: value.kind.0,
            ..Self::default()
        }
    }
}

fn create_output(mut load_balancer: LoadBalancer, evidence: &Evidence) -> CreateLoadBalancerOutput {
    for text in [
        &mut load_balancer.id,
        &mut load_balancer.name,
        &mut load_balancer.description,
        &mut load_balancer.status,
        &mut load_balancer.package,
        &mut load_balancer.r#type,
        &mut load_balancer.created_at,
        &mut load_balancer.updated_at,
        &mut load_balancer.deleted_at,
    ] {
        text.redact(evidence);
    }
    CreateLoadBalancerOutput {
        load_balancer,
        redact_user_id: evidence.output_reflects(&json!(0)),
    }
}

fn delete_output(id: &str, deleted: bool, evidence: &Evidence) -> DeleteLoadBalancerOutput {
    let mut load_balancer_id = id.to_owned();
    load_balancer_id.redact(evidence);
    DeleteLoadBalancerOutput {
        load_balancer_id,
        deleted,
        redact_deleted: evidence.output_reflects(&json!(deleted)),
    }
}

#[cfg(test)]
mod typed_output_tests {
    use super::*;

    #[tokio::test]
    async fn exit_withholds_the_typed_deleted_flag_hidden_by_serde() {
        let failure = crate::wire::product::exit::finish!("", async {
            let mut evidence = Evidence::new();
            evidence.add_secret(&crate::Secret::new("true"));
            let result = delete_output("glb-1", true, &evidence);
            Err::<DeleteLoadBalancerOutput, _>(Failure::new(
                Error::new(crate::ErrorClass::NotSettled),
                Some(result),
                crate::WriteDispatch::MayHaveBeenSent,
            ))
        })
        .unwrap_err();
        assert!(failure.partial().is_none());
    }
}
