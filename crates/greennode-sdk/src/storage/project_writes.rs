use std::{collections::HashSet, time::Duration};

use http::{Method, StatusCode};
use serde_json::{json, value::RawValue};

use super::catalog::{Spec, resolve, validate_quote_input};
use super::project_write_models::ProjectRecord;
use super::wire::{Read, error, invalid_input};
use super::write_wire::{Ack, Change, ProjectWriteRefused, Target, field_id, not_sent, unsettled};
use super::{
    Client, CreateProjectInput, CreateProjectOutput, DeleteProjectInput, DeleteProjectOutput,
    PaymentRequired, ProjectNotEmpty,
};
use crate::model::wire::WireField;
use crate::wire::product::redirect::Retry;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, guarded_poll},
    operation::unsafe_guard_response,
    options::PathIds,
};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

const CREATE: &str = "storage.CreateProject";
const DELETE: &str = "storage.DeleteProject";
const ORDER_RECOVERY: &str = "Order may exist; run storage list-projects in the same region before retrying. Check pending orders and payment history if no project appears. Do not submit another order while payment or provisioning is unresolved.";
const PAY_RECOVERY: &str = "The server asked for a browser checkout; no project was created by this call as far as the project list shows. Check pending orders in the console, and do not retry until resolved.";
const DELETE_RECOVERY: &str =
    "List projects in the same region and inspect billing before another delete attempt.";
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[expect(
    clippy::result_large_err,
    reason = "Write failures retain partial output and dispatch state"
)]
impl Client {
    /// Purchases a one-month project after a complete inventory and price check.
    pub async fn create_project(
        &self,
        ctx: &RequestContext,
        input: CreateProjectInput,
    ) -> Result<CreateProjectOutput, Failure<CreateProjectOutput>> {
        crate::wire::product::exit::finish!(async {
            validate_quote_input(CREATE, &input).map_err(|error| not_sent(*error))?;
            let mut evidence = self.write_evidence();
            if input.name.is_empty()
                || !input.max_price.is_finite()
                || input.max_price < 0.0
                || [&input.name, &input.type_name]
                    .into_iter()
                    .any(|name| evidence.text_reflects(name))
            {
                return Err(not_sent(*invalid_input(
                    "storage.CreateProject requires Name, positive QuotaGB, and finite nonnegative MaxPrice",
                )));
            }
            let region = self
                .resolve_region(ctx, CREATE, &input.region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let region = region.region_id;
            let catalog = self
                .read_catalog(ctx, CREATE, &region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let catalog = catalog
                .recheck(&evidence)
                .map_err(|error| not_sent(*error))?;
            let spec = resolve(
                CREATE,
                &catalog.selection,
                &input.type_name,
                input.quota_gb,
                &evidence,
            )
            .map_err(|error| not_sent(*error))?;
            let group = catalog
                .types
                .iter()
                .find(|row| row.name == input.type_name && row.id == spec.project)
                .map(|row| row.group.as_str())
                .filter(|group| !group.is_empty() && !evidence.text_reflects(group))
                .ok_or_else(|| {
                    not_sent(*error(
                        CREATE,
                        "",
                        "selected project type has no group",
                        &evidence,
                    ))
                })?;
            let before = self
                .guard_projects(ctx, CREATE, &region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let before = before
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            if before.iter().any(|row| row.project.name == input.name) {
                return Err(not_sent(*invalid_input(
                    "storage.CreateProject: project name already exists",
                )));
            }
            if i64::try_from(before.len())
                .map_or(true, |count| count >= catalog.selection.max_projects)
            {
                return Err(not_sent(*invalid_input(
                    "storage.CreateProject: regional project limit reached",
                )));
            }
            let quote = self
                .submit_quote(ctx, CREATE, &region, spec, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let quote = quote
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            let (total, cap) = Guarded::price(&mut evidence, quote.total_price, input.max_price)
                .and_then(|price| price.into_checked(&evidence))
                .map_err(|error| not_sent(*error))?;
            if total > cap {
                let detail = format!(
                    "price above max: {CREATE}: total {:.0} VND exceeds MaxPrice {:.0} VND",
                    total, cap
                );
                let detail = if evidence.text_reflects(&detail) {
                    "price above max"
                } else {
                    &detail
                };
                return Err(not_sent(
                    Error::new(ErrorClass::PriceAboveMax).with_detail(RecoveryAdvice::new(detail)),
                ));
            }
            let body = json!({"resourceType":"object_storage", "action":"create", "paymentType":"auto", "resourceInfo": {
                "projectName": input.name, "purchaseTypeId": spec.purchase, "projectType": spec.project, "projectTypeGroup": group,
                "quota": spec.quota, "archivePeriod":0, "billingTimeType":"block", "isTrial":false, "isPoc":false,
                "enableAutoRenew":false, "autoRenewPeriod":0,
            }});
            let mut output = CreateProjectOutput {
                project: None,
                order_id: String::new(),
                monthly_price: quote.monthly_price,
                total_price: quote.total_price,
            };
            let change = Change {
                op: CREATE,
                route: "internal/v2/orders",
                method: &Method::POST,
                retry: Retry::Once,
                success: &[StatusCode::OK],
                sensitive: true,
            };
            let target = Target {
                region: &region,
                path: &[],
                query: &[("region_id", &region)],
            };
            let reply = change
                .send(self, ctx, target, Some(&body), &mut evidence)
                .await;
            let answer = match reply {
                Ok(answer) => answer,
                Err(failure) => {
                    return Err(project_write_error(
                        CREATE,
                        failure,
                        safe_order(&mut output, &evidence).then_some(output),
                        ORDER_RECOVERY,
                        &evidence,
                    ));
                }
            };
            if let Err(failure) = answer.accepted(
                CREATE,
                &evidence,
                Some("server refused project write; response withheld"),
            ) {
                return Err(project_write_error(
                    CREATE,
                    failure,
                    safe_order(&mut output, &evidence).then_some(output),
                    ORDER_RECOVERY,
                    &evidence,
                ));
            }
            let settlement = self
                .confirm_project(
                    ctx,
                    (&region, &input, spec),
                    &before,
                    &answer,
                    &mut output,
                    &mut evidence,
                )
                .await;
            if let Err(cause) = settlement {
                let partial = safe_order(&mut output, &evidence).then_some(output);
                if cause.detail::<PaymentRequired>().is_some() {
                    return Err(Failure::new(
                        *cause,
                        partial,
                        WriteDispatch::MayHaveBeenSent,
                    ));
                }
                return Err(unsettled(
                    CREATE,
                    *cause,
                    partial,
                    ORDER_RECOVERY,
                    &evidence,
                ));
            }
            if !safe_order(&mut output, &evidence) {
                return Err(unsettled(
                    CREATE,
                    *error(
                        CREATE,
                        "InvalidResponse",
                        "project output withheld",
                        &evidence,
                    ),
                    None,
                    ORDER_RECOVERY,
                    &evidence,
                ));
            }
            Ok(output)
        })
    }

    /// Deletes a project after proving its bucket list is complete and empty.
    pub async fn delete_project(
        &self,
        ctx: &RequestContext,
        input: DeleteProjectInput,
    ) -> Result<DeleteProjectOutput, Failure<DeleteProjectOutput>> {
        crate::wire::product::exit::finish!(async {
            let mut evidence = self.write_evidence();
            field_id(DELETE, "ProjectID", &input.project_id, &evidence)
                .map_err(|error| not_sent(*error))?;
            let region = self
                .resolve_region(ctx, DELETE, &input.region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let region = &region.region_id;
            let rows = self
                .guard_projects(ctx, DELETE, region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let rows = rows
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            if !rows.iter().any(|row| row.project.id == input.project_id) {
                return Err(not_sent(Error::new(ErrorClass::NotFound).with_detail(
                    RecoveryAdvice::new(
                        "storage.DeleteProject: project absent from complete regional list",
                    ),
                )));
            }
            let read = Read::get(DELETE, "internal/v1/ceph/projects/{}");
            let empty = read
                .scoped_guard(
                    self,
                    ctx,
                    Target {
                        region,
                        path: &[&input.project_id],
                        query: &[("limit", "1000")],
                    },
                    &mut evidence,
                    |buckets, evidence| {
                        buckets.require_success(DELETE, evidence)?;
                        deletion_guard(&buckets, false, DELETE, evidence)?;
                        buckets.complete(DELETE, evidence)?;
                        let raw = buckets
                            .list()
                            .ok_or_else(|| error(DELETE, "", "bucket list is missing", evidence))?;
                        let rows: Vec<&RawValue> =
                            serde_json::from_str(raw.get()).map_err(|_| {
                                error(DELETE, "", "list is null or malformed", evidence)
                            })?;
                        Ok(rows.is_empty())
                    },
                )
                .await
                .and_then(|empty| {
                    evidence.keep_decoded_operands(DELETE, &empty)?;
                    evidence.recheck_read_proofs()?;
                    Guarded::latest_direct(empty, &evidence, DELETE)?.into_checked(&evidence)
                })
                .map_err(|error| not_sent(*error))?;
            if !empty {
                return Err(not_sent(
                    Error::new(ErrorClass::InvalidInput)
                        .with_outer_detail(ProjectNotEmpty)
                        .with_outer_detail(RecoveryAdvice::new(
                            "storage.DeleteProject: remove all buckets first",
                        )),
                ));
            }
            let change = Change {
                op: DELETE,
                route: "internal/v1/projects/{}",
                method: &Method::DELETE,
                retry: Retry::Once,
                success: &[StatusCode::OK],
                sensitive: true,
            };
            let target = Target {
                region,
                path: &[&input.project_id],
                query: &[("region_id", region)],
            };
            let reply = change
                .send(self, ctx, target, Some(&json!({})), &mut evidence)
                .await;
            let answer = match reply {
                Ok(answer) => answer,
                Err(failure) => {
                    return Err(project_write_error(
                        DELETE,
                        failure,
                        Some(DeleteProjectOutput {}),
                        DELETE_RECOVERY,
                        &evidence,
                    ));
                }
            };
            if let Err(failure) = answer.accepted(
                DELETE,
                &evidence,
                Some("server refused project write; response withheld"),
            ) {
                return Err(project_write_error(
                    DELETE,
                    failure,
                    Some(DeleteProjectOutput {}),
                    DELETE_RECOVERY,
                    &evidence,
                ));
            }
            if !input.no_wait {
                let clock = self.session.clock();
                let bounded =
                    ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(60));
                guarded_poll!(&mut evidence, {
                    let rows = self
                        .guard_projects(&bounded, DELETE, region, &mut evidence)
                        .await
                        .and_then(|rows| rows.into_checked(&evidence))
                        .map_err(|error| {
                            unsettled(
                                DELETE,
                                *error,
                                Some(DeleteProjectOutput {}),
                                DELETE_RECOVERY,
                                &evidence,
                            )
                        })?;
                    if !rows.iter().any(|row| row.project.id == input.project_id) {
                        break;
                    }
                    if let Err(cause) = self
                        .poll_again(
                            ctx,
                            &bounded,
                            DELETE,
                            "project still present after 60s",
                            &evidence,
                        )
                        .await
                    {
                        return Err(unsettled(
                            DELETE,
                            *cause,
                            Some(DeleteProjectOutput {}),
                            DELETE_RECOVERY,
                            &evidence,
                        ));
                    }
                });
            }
            Ok(DeleteProjectOutput {})
        })
    }

    async fn guard_projects(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        region: &str,
        evidence: &mut Evidence,
    ) -> Result<Guarded<Vec<ProjectRecord>>, Box<Error>> {
        let read = Read {
            catalog_guard: Some(op),
            ..Read::get(op, "internal/v1/projects")
        };
        let decode = |answer, evidence: &mut Evidence| project_rows(answer, op, region, evidence);
        let rows = if op == DELETE {
            read.scoped_guard(self, ctx, Target::region(region), evidence, decode)
                .await?
        } else {
            read.send(self, ctx, Some(region), &[], evidence, decode)
                .await?
        };
        evidence.keep_decoded_operands(op, &rows)?;
        evidence.recheck_read_proofs()?;
        Guarded::latest_direct(rows, evidence, op)
    }

    async fn confirm_project(
        &self,
        ctx: &RequestContext,
        target: (&str, &CreateProjectInput, Spec),
        before: &[ProjectRecord],
        answer: &Ack,
        output: &mut CreateProjectOutput,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let (region, input, spec) = target;
        let unknown = |evidence: &Evidence| {
            error(
                CREATE,
                "",
                "order response has no recognized data",
                evidence,
            )
        };
        let Some(raw) = answer.data.as_deref() else {
            return Err(unknown(evidence));
        };
        if let Some(id) = &answer.acknowledged {
            evidence.keep_acknowledgement(id)?;
        } else if let Some(proof) = &answer.proof {
            proof.retain(evidence)?;
        } else {
            return Err(Box::new(unsafe_guard_response(CREATE)));
        }
        let decoded = ProjectRecord::decode(raw).ok_or_else(|| unknown(evidence))?;
        let echo = &decoded.project;
        let accepted = decoded.matches(region, &input.name, spec);
        let checkout = decoded
            .fields
            .get("redirectUrl")
            .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
            .is_some_and(|url| !url.trim().is_empty());
        let clock = self.session.clock();
        let bounded = ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(120));
        if (!echo.id.is_empty() && evidence.id_reflects(&echo.id))
            || (accepted && before.iter().any(|row| row.project.id == echo.id))
        {
            return Err(error(
                CREATE,
                "",
                "order response names an ambiguous project",
                evidence,
            ));
        }
        if echo.enable_auto_renew == Some(true) {
            return Err(error(
                CREATE,
                "",
                "order response reports auto-renew enabled",
                evidence,
            ));
        }
        if !accepted && !checkout {
            self.guard_projects(&bounded, CREATE, region, evidence)
                .await?;
            return Err(unknown(evidence));
        }
        guarded_poll!(evidence, {
            let rows = self
                .guard_projects(&bounded, CREATE, region, evidence)
                .await?
                .into_checked(evidence)?;
            if let Some(id) = &answer.acknowledged {
                id.recheck(evidence)?;
            }
            let mut found = rows.iter().filter(|row| row.project.name == input.name);
            if let Some(row) = found.next() {
                let project = &row.project;
                if found.next().is_some() || before.iter().any(|row| row.project.id == project.id) {
                    return Err(error(
                        CREATE,
                        "",
                        "project confirmation is ambiguous",
                        evidence,
                    ));
                }
                if !row.matches(region, &input.name, spec) || (accepted && project.id != echo.id) {
                    return Err(error(
                        CREATE,
                        "",
                        "project identity, type, or quota did not match",
                        evidence,
                    ));
                }
                output.project = Some(project.clone());
                if project.enable_auto_renew == Some(true) {
                    return Err(error(
                        CREATE,
                        "",
                        "project has auto-renew enabled",
                        evidence,
                    ));
                }
                if (project.status == 1 || input.no_wait)
                    && project.enable_auto_renew == Some(false)
                {
                    return Ok(());
                }
                if !accepted || input.no_wait {
                    return Err(error(
                        CREATE,
                        "",
                        "project readiness or disabled renewal is unconfirmed",
                        evidence,
                    ));
                }
            } else if !accepted && checkout {
                return Err(Box::new(
                    Error::new(ErrorClass::Api)
                        .with_detail(PaymentRequired)
                        .with_outer_detail(RecoveryAdvice::new(PAY_RECOVERY)),
                ));
            } else if input.no_wait {
                return Ok(());
            }
            self.poll_again(
                ctx,
                &bounded,
                CREATE,
                "project readiness timed out after 120s",
                evidence,
            )
            .await?;
        })
    }

    pub(super) async fn poll_again(
        &self,
        caller: &RequestContext,
        settlement: &RequestContext,
        op: &'static str,
        timeout: &str,
        evidence: &Evidence,
    ) -> Result<(), Box<Error>> {
        let clock = self.session.clock();
        let pause = settlement.child_with_deadline(clock.monotonic_now() + POLL_INTERVAL);
        let _ = pause.wait(clock).await;
        if let Some(end) = caller.check(clock) {
            return Err(Box::new(end.into()));
        }
        if settlement.check(clock).is_some() {
            return Err(error(op, "", timeout, evidence));
        }
        Ok(())
    }
}

pub(super) fn project_rows(
    answer: super::wire::Envelope,
    op: &'static str,
    region: &str,
    evidence: &Evidence,
) -> Result<Vec<ProjectRecord>, Box<Error>> {
    answer.require_success(op, evidence)?;
    if op == DELETE {
        deletion_guard(&answer, true, op, evidence)?;
    }
    answer.complete(op, evidence)?;
    let Some(raw) = answer.list() else {
        return Ok(Vec::new());
    };
    let mut seen = HashSet::new();
    let invalid = || {
        error(
            op,
            "",
            "project list has invalid or duplicate identity",
            evidence,
        )
    };
    let raw: Vec<&RawValue> = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    let mut output = Vec::new();
    for raw in raw {
        let row = ProjectRecord::decode(raw).ok_or_else(invalid)?;
        let p = &row.project;
        if !PathIds::Strict.allows(&p.id)
            || p.name.is_empty()
            || p.region_id != region
            || !seen.insert(p.id.clone())
            || [&p.id, &p.region_id]
                .into_iter()
                .any(|id| evidence.id_reflects(id))
            || evidence.text_reflects(&p.name)
        {
            return Err(invalid());
        }
        output.push(row);
    }
    Ok(output)
}

fn deletion_guard(
    answer: &super::wire::Envelope,
    projects: bool,
    op: &'static str,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    let fields = answer.fields();
    if fields.get("code").is_some_and(|raw| raw.get() != "200") {
        return Err(error(
            op,
            "",
            "response has inconsistent success code",
            evidence,
        ));
    }
    if fields.get("isNext").is_some_and(|raw| raw.get() != "false") {
        return Err(error(
            op,
            "",
            "list has incomplete or invalid pagination",
            evidence,
        ));
    }
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "code" | "success" | "data" | "datas" | "isNext"
        ) && !(projects && key == "action")
    }) {
        return Err(error(
            op,
            "",
            "list has unsupported envelope field",
            evidence,
        ));
    }
    Ok(())
}

fn project_write_error<T>(
    op: &'static str,
    failure: Failure<()>,
    output: Option<T>,
    advice: &str,
    evidence: &Evidence,
) -> Failure<T> {
    let (error, _, dispatch) = failure.into_parts();
    if dispatch != WriteDispatch::MayHaveBeenSent {
        return Failure::new(error, None, dispatch);
    }
    if error.detail::<ProjectWriteRefused>().is_some() {
        return Failure::new(error, output, dispatch);
    }
    unsettled(op, error, output, advice, evidence)
}

fn safe_order(out: &mut CreateProjectOutput, evidence: &Evidence) -> bool {
    evidence.recheck_read_proofs().is_ok()
        && !evidence.text_reflects(&out.monthly_price.to_string())
        && !evidence.text_reflects(&out.total_price.to_string())
        && out.project.as_mut().is_none_or(|project| {
            !evidence.id_reflects(&project.id)
                && !evidence.id_reflects(&project.region_id)
                && project.redact(evidence)
        })
}
