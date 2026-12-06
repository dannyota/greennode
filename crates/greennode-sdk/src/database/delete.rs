use super::wire::{Data, valid_id};
use super::write::{
    Settlement, api_error, local_error, not_sent, preflight, rejection, unsettled, write_operation,
};
use super::{Client, ListDatabaseInstancesInput, read_operation};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet, decide_with_sources},
    operation::{self, Operation, Output},
    options::{Options, PathIds},
    output::{FieldScan, PublicOutput},
    sender::Response,
};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::task::Poll;

const DELETE: &str = "database.DeleteDatabaseInstance";
const MAX_LIST_PAGES: i32 = 50;
const INTERRUPTED: Settlement = Settlement::NotSettled(
    "vngcloud: write outcome not confirmed: delete confirmation interrupted",
);

/// Selects an exact database instance ID for deletion.
#[derive(Clone)]
pub struct DeleteDatabaseInstanceInput {
    /// Exact instance ID.
    pub id: String,
}

crate::error::debug_record!(DeleteDatabaseInstanceInput { id });

impl DeleteDatabaseInstanceInput {
    /// Selects the instance to check and delete.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

/// The selected instance and whether deletion was confirmed.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DeleteDatabaseInstanceOutput {
    /// Instance ID.
    #[serde(rename = "ID")]
    pub id: String,
    /// True only after the instance reports deletion or is absent.
    #[serde(rename = "Deleted")]
    pub deleted: bool,
}

crate::wire::product::output::public_fields!(DeleteDatabaseInstanceOutput { id, deleted });

/// Delete preflight found an ineligible instance and sent no mutation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeleteRefused;

crate::error::debug_record!(DeleteRefused unit);

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Sends one delete for an eligible backup-free MySQL instance and confirms its absence.
    pub async fn delete_database_instance(
        &self,
        ctx: &RequestContext,
        input: DeleteDatabaseInstanceInput,
    ) -> Result<DeleteDatabaseInstanceOutput, Failure<DeleteDatabaseInstanceOutput>> {
        crate::wire::product::exit::finish!("database.DeleteDatabaseInstance", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; id);
            let id = input.id;
            if !valid_id(&id) {
                let message = if id.is_empty() {
                    "vngcloud: invalid input: database.DeleteDatabaseInstance requires ID"
                } else {
                    "vngcloud: invalid input: database.DeleteDatabaseInstance: ID must contain only letters, digits, hyphens, and underscores"
                };
                return Err(not_sent(local_error(
                    ErrorClass::InvalidInput,
                    "InvalidUsage",
                    message,
                )));
            }
            self.write_provenance()?;
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
            }
            let mut evidence = Evidence::for_write();
            let body = json!({
                "databaseInstances": [{"instancesId": id, "config": {"createFinalBackup": false, "deleteAllBackup": false}}],
                "action": "delete", "resType": "dbaas",
            });
            let encoded = bytes::Bytes::from(
                crate::model::sorted_value::to_vec(&body)
                    .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?,
            );
            let base = self
                .session
                .endpoints()
                .database
                .as_ref()
                .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
            let dashboard = self
                .session
                .endpoints()
                .dashboard
                .as_ref()
                .ok_or_else(|| not_sent(Error::new(ErrorClass::InvalidConfig)))?;
            let invalid = || not_sent(operation::unsafe_guard_response(DELETE));
            let target_url = url::Url::parse(
                &base
                    .route("vdb-relational/v1/database-instances/id", &[&id])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let write_url = url::Url::parse(
                &base
                    .route("vdb-relational/v1/database-instances", &[&id, "delete"])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let caller_url = url::Url::parse(
                &dashboard
                    .route("accounts-api/v1/auth/userinfo", &[])
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let request = |operation, method, route, url, body| {
                crate::wire::product::target_lock::TargetRequest::new(
                    operation, method, route, url, body,
                )
            };
            let lock = crate::wire::product::target_lock::TargetLock::new(
                request(
                    "GetDatabaseInstance",
                    http::Method::GET,
                    "vdb-relational/v1/database-instances/id/{}",
                    target_url.clone(),
                    bytes::Bytes::new(),
                ),
                vec![request(
                    "iam.GetCallerIdentity",
                    http::Method::GET,
                    "accounts-api/v1/auth/userinfo",
                    caller_url,
                    bytes::Bytes::new(),
                )],
                request(
                    DELETE,
                    http::Method::POST,
                    "vdb-relational/v1/database-instances/{}/delete",
                    write_url,
                    encoded.clone(),
                ),
                vec![request(
                    "GetDatabaseInstance",
                    http::Method::GET,
                    "vdb-relational/v1/database-instances/id/{}",
                    target_url,
                    bytes::Bytes::new(),
                )],
                (self.session.region(), "database", None, false),
            )
            .map_err(|error| not_sent(*error))?;
            let (preflight_sources, project) = loop {
                let pass = async {
                    let sources = crate::wire::product::target_lock::verify_route(
                        &self.session,
                        ctx,
                        &lock,
                        &mut evidence,
                        (
                            "GetDatabaseInstance",
                            http::Method::GET,
                            "vdb-relational/v1/database-instances/id/{}",
                        ),
                    )
                    .await
                    .map_err(|error| not_sent(*error))?;
                    self.delete_preflight(ctx, &id, &mut evidence, &lock, &sources)
                        .await
                }
                .await;
                match pass {
                    Ok(result) => break result,
                    Err(_) if lock.restart_after_unauthorized() => continue,
                    Err(error) => return Err(error),
                }
            };
            lock.activate(&evidence, &preflight_sources, Some(&project))
                .map_err(|error| not_sent(*error))?;
            let preflight_sources = crate::wire::product::target_lock::verify_route(
                &self.session,
                ctx,
                &lock,
                &mut evidence,
                (
                    DELETE,
                    http::Method::POST,
                    "vdb-relational/v1/database-instances/{}/delete",
                ),
            )
            .await
            .map_err(|error| not_sent(*error))?;
            decide_with_sources(&evidence, &preflight_sources, |_| ())
                .map_err(|error| not_sent(*error))?;
            let operation = write_operation(
                DELETE,
                "vdb-relational/v1/database-instances/{}/delete",
                &SUCCESS_2XX,
                true,
            );
            let options = Options {
                path_ids: PathIds::WithUnderscore,
                target_lock: Some(&lock),
                ..Options::with_sources(&preflight_sources)
            };
            let reply = match self
                .send_write::<DeleteReply>(
                    ctx,
                    &operation,
                    &options,
                    &[&id],
                    encoded,
                    &mut evidence,
                )
                .await
            {
                Ok(reply) => reply,
                Err(failure) if failure.write_dispatch() == WriteDispatch::NotSent => {
                    return Err(not_sent(failure.into_parts().0));
                }
                Err(failure)
                    if failure.error().has_class(ErrorClass::Auth)
                        && failure
                            .error()
                            .api_error()
                            .and_then(crate::ApiError::observed_status)
                            == Some(401) =>
                {
                    let (error, _, dispatch) = failure.into_parts();
                    return Err(Failure::new(error, None, dispatch));
                }
                Err(failure)
                    if failure.write_dispatch() != WriteDispatch::NotSent
                        && crate::wire::product::absence::is_not_found_diagnostic(
                            failure.error(),
                        ) =>
                {
                    return Err(unsettled(
                        DELETE,
                        Settlement::NotSettled(
                            "vngcloud: write outcome not confirmed: delete request unconfirmed",
                        ),
                        Some(id),
                        &evidence,
                        unconfirmed,
                    ));
                }
                Err(failure) => {
                    let reason = if failure.error().detail::<UnsafeReply>().is_some() {
                        "vngcloud: write outcome not confirmed: delete response withheld"
                    } else {
                        "vngcloud: write outcome not confirmed: delete request unconfirmed"
                    };
                    return Err(rejection(failure, DELETE).unwrap_or_else(|| {
                        unsettled(
                            DELETE,
                            Settlement::NotSettled(reason),
                            Some(id),
                            &evidence,
                            unconfirmed,
                        )
                    }));
                }
            };
            if reply.rejected() {
                return Err(Failure::new(
                    api_error(
                        DELETE,
                        Some(200),
                        "DeleteRejected",
                        "delete not accepted",
                        false,
                    ),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                ));
            }
            let mut poll_sources = preflight_sources;
            if let Some(reply_sources) = reply.guarded.as_ref().and_then(|g| g.sources().ok()) {
                poll_sources.extend(reply_sources);
            }
            let result = self
                .poll_instance_locked(
                    ctx,
                    crate::wire::product::guard::ConfirmationTarget::Explicit(&id),
                    poll_sources,
                    &mut evidence,
                    (INTERRUPTED, Some(&lock)),
                    delete_progress,
                )
                .await;
            match result {
                Ok(()) => {
                    let id = if evidence.credentials().reflects(id.as_bytes()) {
                        "<redacted>".to_owned()
                    } else {
                        id
                    };
                    Ok(DeleteDatabaseInstanceOutput { id, deleted: true })
                }
                Err(settlement) => Err(unsettled(
                    DELETE,
                    settlement,
                    Some(id),
                    &evidence,
                    unconfirmed,
                )),
            }
        })
    }

    async fn delete_preflight(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        target_lock: &crate::wire::product::target_lock::TargetLock,
        caller_sources: &SourceSet,
    ) -> Result<(SourceSet, String), Failure<DeleteDatabaseInstanceOutput>> {
        let instance = self
            .get_instance_source_locked::<()>(ctx, id, caller_sources, evidence, Some(target_lock))
            .await
            .map_err(|failure| {
                let error = failure.error();
                let target = crate::wire::product::absence::AbsenceRoute::global(
                    "GetDatabaseInstance",
                    "GET",
                    "vdb-relational/v1/database-instances/id/{}",
                );
                if crate::wire::product::absence::is_not_found_diagnostic(error) {
                    let absence = match error.database_absence_sources(target, &[id]) {
                        Ok(absence) => absence,
                        Err(refusal) => {
                            return not_sent(*refusal.into_error(failure.into_parts().0));
                        }
                    };
                    if absence.is_some_and(|sources| {
                        crate::wire::product::guard::decide_with_sources(evidence, &sources, |_| ())
                            .is_ok()
                    }) {
                        return not_sent(crate::wire::product::absence::proven_not_found(
                            DELETE, evidence,
                        ));
                    }
                    return not_sent(crate::wire::product::operation::unsafe_guard_response(
                        "GetDatabaseInstance",
                    ));
                }
                preflight(failure, "GetDatabaseInstance")
            })?;
        let mut carried = instance
            .sources()
            .map_err(|error| not_sent(*error))?
            .clone();
        carried.extend(caller_sources);
        let instance = instance
            .into_checked(evidence)
            .map_err(|error| not_sent(*error))?;
        if !crate::go_text::go_equal_fold(&instance.datastore_type, "mysql") {
            return Err(refuse("the instance is not MySQL"));
        }
        if !crate::go_text::go_equal_fold(&instance.status, "ACTIVE") {
            return Err(refuse("the instance is not in the stable ACTIVE state"));
        }
        if instance.owner == Some(false) {
            return Err(refuse("the instance is shared, not owned by this account"));
        }
        if instance.deleted == Some(true) {
            return Err(refuse("the instance is already marked deleted"));
        }
        if !instance.replicas.is_empty() || !instance.replica_source_id.is_empty() {
            return Err(refuse("the instance has replication"));
        }
        #[cfg(any(test, feature = "test-support"))]
        if self
            .session
            .is_write_fixture(crate::testing::Product::Database)
            && !(cfg!(test)
                && self
                    .session
                    .is_write_fixture(crate::testing::Product::Vserver))
            && self
                .session
                .project_id_context(ctx)
                .await
                .map_err(|error| not_sent(*error))?
                .is_none()
        {
            return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
        }
        let (project, project_sources) = self
            .session
            .require_project_id_with_sources(ctx, evidence)
            .await
            .map_err(|error| not_sent(*error))?;
        carried.extend(&project_sources);
        decide_with_sources(evidence, &carried, |_| ()).map_err(|error| not_sent(*error))?;
        if !instance.project_id.is_empty() && instance.project_id != project {
            return Err(refuse("the instance is not in the selected project"));
        }
        self.prove_in_project(ctx, id, &project, &mut carried, evidence)
            .await?;
        let zones = self
            .zones_source(ctx, &carried, evidence)
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseZones"))?;
        carried.extend(zones.sources().map_err(|error| not_sent(*error))?);
        let zones = zones
            .into_checked(evidence)
            .map_err(|error| not_sent(*error))?;
        decide_with_sources(evidence, &carried, |_| ()).map_err(|error| not_sent(*error))?;
        if instance.zone_id.is_empty()
            || !zones
                .items
                .iter()
                .any(|zone| zone.uuid == instance.zone_id || zone.name == instance.zone_id)
        {
            return Err(refuse(
                "the instance zone is not a database zone of this region",
            ));
        }
        let backups = self
            .read_source::<Vec<Backup>, ()>(
                ctx,
                &read_operation(DELETE, "vdb-relational/v1/backups/insId/{}"),
                &[id],
                &[],
                ReceiptClass::Ordinary,
                evidence,
                &carried,
            )
            .await
            .map_err(|failure| preflight(failure, DELETE))?;
        carried.extend(backups.sources().map_err(|error| not_sent(*error))?);
        let backups = backups
            .into_checked(evidence)
            .map_err(|error| not_sent(*error))?;
        decide_with_sources(evidence, &carried, |_| ()).map_err(|error| not_sent(*error))?;
        if !backups.is_empty() {
            return Err(refuse("the instance has backups"));
        }
        Ok((carried, project))
    }

    async fn prove_in_project(
        &self,
        ctx: &RequestContext,
        id: &str,
        project: &str,
        carried: &mut SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<DeleteDatabaseInstanceOutput>> {
        let mut totals = (0, 0);
        let mut rows = 0u64;
        let mut matches = 0u64;
        for page_number in 1..=MAX_LIST_PAGES {
            let got = self
                .instances_source(
                    ctx,
                    ListDatabaseInstancesInput {
                        page_number,
                        page_size: 0,
                    },
                    carried,
                    evidence,
                )
                .await
                .map_err(|failure| preflight(failure, "ListDatabaseInstances"))?;
            carried.extend(got.sources().map_err(|error| not_sent(*error))?);
            let got = got
                .into_checked(evidence)
                .map_err(|error| not_sent(*error))?;
            decide_with_sources(evidence, carried, |_| ()).map_err(|error| not_sent(*error))?;
            if got.project_id != project {
                return Err(refuse("the instance list is not for the selected project"));
            }
            let page = got.page;
            let reported = (page.total_pages, page.total_elements);
            if page.size < 1
                || (!got.items.is_empty() && (page.total_pages < 1 || page.total_elements < 1))
            {
                return Err(refuse("the instance list paging metadata is incomplete"));
            }
            if page.number != page_number
                || page.total_pages < 0
                || page.total_elements < 0
                || (page_number > 1 && reported != totals)
            {
                return Err(refuse("the instance list pages are inconsistent"));
            }
            totals = reported;
            rows += got.items.len() as u64;
            for item in got.items.iter().filter(|item| item.id == id) {
                if !item.project_id.is_empty() && item.project_id != project {
                    return Err(refuse("the listed instance belongs to another project"));
                }
                matches += 1;
            }
            if page_number >= page.total_pages {
                if u64::try_from(page.total_elements).ok() != Some(rows) {
                    return Err(refuse("the instance list is incomplete"));
                }
                if matches != 1 {
                    return Err(refuse(
                        "the instance is not listed exactly once in the selected project",
                    ));
                }
                return Ok(());
            }
        }
        Err(refuse(
            "the instance list has too many pages to verify the project",
        ))
    }
}

fn refuse(reason: &str) -> Failure<DeleteDatabaseInstanceOutput> {
    not_sent(
        api_error(
            "",
            None,
            "RequestFailed",
            &format!("database: delete refused: {reason}"),
            false,
        )
        .with_detail(DeleteRefused),
    )
}

fn unconfirmed(id: String) -> DeleteDatabaseInstanceOutput {
    DeleteDatabaseInstanceOutput { id, deleted: false }
}

#[derive(Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Backup {
    #[serde(default, rename = "id")]
    id: Option<String>,
}

crate::error::debug_record!(Backup { id });

impl PublicOutput for Backup {
    fn public_reflects(&self, scan: &FieldScan<'_>, _identifier: bool) -> bool {
        scan.field(&self.id, true, "id", "id")
    }
}

impl Data for Vec<Backup> {
    const SHAPE: Shape<'static> = Shape::Array(&Shape::Object(&[ShapeField {
        name: "id",
        shape: Shape::Any,
    }]));
    fn valid(&self) -> bool {
        true
    }
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct DeleteBody(Value);

impl Output for DeleteBody {
    const SCHEMA: Shape<'static> = Shape::Any;
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct DeleteReply {
    #[serde(skip)]
    body: Value,
    #[serde(skip)]
    guarded: Option<Guarded<()>>,
}

impl DeleteReply {
    fn rejected(&self) -> bool {
        self.body
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.get("success").and_then(Value::as_bool) == Some(false))
            })
    }
}

#[derive(Debug)]
struct UnsafeReply;

impl crate::error::DetailValue for UnsafeReply {}

impl Output for DeleteReply {
    const SCHEMA: Shape<'static> = Shape::Any;

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        let empty = response.status.is_success() && response.empty_body();
        let body = if empty {
            response.decode_projection(|_| Ok(Value::Null))?
        } else {
            let body = operation::decode_response::<DeleteBody>(operation, response)
                .map(|reply| reply.0)
                .map_err(|error| {
                    if response.status.is_success() && !response.malformed_json() {
                        Box::new(error.with_detail(UnsafeReply))
                    } else {
                        error
                    }
                })?;
            response.decode_projection(|raw| {
                serde_json::from_slice::<Value>(raw)
                    .map(|_| ())
                    .map_err(|_| Box::new(super::wire::invalid_response(operation)))
            })?;
            body
        };
        if !empty && !valid_delete_reply(&body) {
            return Err(Box::new(super::wire::invalid_response(operation)));
        }
        let guarded = response
            .clean_receipt()
            .map(|receipt| {
                let evidence = Evidence::from_credentials(&response.credentials);
                receipt.guard_source((), ReceiptClass::Ordinary, &evidence)
            })
            .transpose()?;
        Ok(Self { body, guarded })
    }
}

fn valid_delete_reply(body: &Value) -> bool {
    let Value::Object(object) = body else {
        return false;
    };
    object.iter().all(|(key, data)| {
        if key != "data" {
            return !crate::wire::strict_json::field_matches("data", key);
        }
        if data.is_null() {
            return true;
        }
        let Some(rows) = data.as_array() else {
            return false;
        };
        rows.iter().all(|row| match row {
            Value::Null => true,
            Value::Object(fields) => fields.iter().all(|(key, value)| {
                if crate::wire::strict_json::field_matches("success", key) {
                    key == "success" && (value.is_null() || value.is_boolean())
                } else {
                    true
                }
            }),
            _ => false,
        })
    })
}

const SUCCESS_2XX: [StatusCode; 100] = {
    let mut statuses = [StatusCode::OK; 100];
    let mut code = 200;
    while code < 300 {
        if let Ok(status) = StatusCode::from_u16(code) {
            statuses[(code - 200) as usize] = status;
        }
        code += 1;
    }
    statuses
};

fn delete_progress(instance: Option<super::Instance>) -> Poll<Result<(), Settlement>> {
    match instance {
        None => Poll::Ready(Ok(())),
        Some(instance) => match crate::go_text::go_upper(&instance.status).as_str() {
            "DELETED" => Poll::Ready(Ok(())),
            "ACTIVE" | "DELETING" => Poll::Pending,
            _ => Poll::Ready(Err(Settlement::NotSettled(
                "vngcloud: write outcome not confirmed: delete status unrecognized",
            ))),
        },
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn delete_progress_uses_go_uppercase() {
        let mut instance = super::super::Instance::default();
        for status in ["ACTıVE", "DELETıNG"] {
            instance.status = status.into();
            assert!(matches!(
                delete_progress(Some(instance.clone())),
                Poll::Pending
            ));
        }
        instance.status = "ACTßVE".into();
        assert!(matches!(
            delete_progress(Some(instance)),
            Poll::Ready(Err(_))
        ));
    }
}
