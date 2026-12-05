use std::{collections::HashSet, time::Duration};

use http::{Method, StatusCode};
use serde_json::{json, value::RawValue};

use super::catalog::{Spec, resolve, validate_quote_input};
use super::project_write_models::ProjectRecord;
use super::wire::{Read, error, invalid_input};
use super::write_wire::{
    Ack, Change, ProjectPoll, ProjectWriteRefused, Target, field_id, not_sent, unsettled,
};
use super::{
    Client, CreateProjectInput, CreateProjectOutput, DeleteProjectInput, DeleteProjectOutput,
    PaymentRequired, ProjectNotEmpty,
};
use crate::model::wire::WireField;
use crate::wire::product::redirect::Retry;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet, decide_with_sources, guarded_poll},
    options::PathIds,
};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

const CREATE: &str = "storage.CreateProject";
const DELETE: &str = "storage.DeleteProject";
const ORDER_RECOVERY: &str = "Order may exist; run storage list-projects in the same region before retrying. Check pending orders and payment history if no project appears. Do not submit another order while payment or provisioning is unresolved.";
const PAY_RECOVERY: &str = "The server asked for a browser checkout; no project was created by this call as far as the project list shows. Check pending orders in the console, and do not retry until resolved.";
const DELETE_RECOVERY: &str =
    "List projects in the same region and inspect billing before another delete attempt.";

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
        crate::wire::product::exit::finish!("storage.CreateProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, name, type_name, quota_gb, max_price, no_wait);
            validate_quote_input(CREATE, &input).map_err(|error| not_sent(*error))?;
            let mut evidence = self.write_evidence();
            if input.name.is_empty()
                || !crate::quote::valid_max_price(input.max_price)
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
            let mut sources = region.sources;
            let region = region.region_id;
            let catalog = self
                .read_catalog(ctx, CREATE, (&region, &sources), &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            sources.extend(catalog.sources().map_err(|error| not_sent(*error))?);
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
                .guard_projects(ctx, CREATE, (&region, &sources), &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            sources.extend(before.sources().map_err(|error| not_sent(*error))?);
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
                .submit_quote(
                    ctx,
                    CREATE,
                    (&region, &sources),
                    (spec, Some((None, input.max_price))),
                    &mut evidence,
                )
                .await
                .map_err(|error| not_sent(*error))?;
            sources.extend(quote.sources().map_err(|error| not_sent(*error))?);
            let quote = quote
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?;
            let (total, cap) = decide_with_sources(&evidence, &sources, |_| {
                (quote.total_price, input.max_price)
            })
            .map_err(|error| not_sent(*error))?;
            if total > cap {
                let detail = format!(
                    "greennode: quoted price is above MaxPrice: {CREATE}: total {:.0} VND exceeds MaxPrice {:.0} VND",
                    total, cap
                );
                let detail = if evidence.text_reflects(&detail) {
                    "greennode: quoted price is above MaxPrice"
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
                sources: &sources,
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
                        safe_order(&mut output, &evidence, &sources).then_some(output),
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
                    safe_order(&mut output, &evidence, &sources).then_some(output),
                    ORDER_RECOVERY,
                    &evidence,
                ));
            }
            let mut settlement_sources = sources;
            let mut project_sources = SourceSet::default();
            let settlement = self
                .confirm_project(
                    ctx,
                    (&region, &input, spec, &mut settlement_sources),
                    &before,
                    &answer,
                    (&mut output, &mut project_sources),
                    &mut evidence,
                )
                .await;
            settlement_sources.extend(&project_sources);
            if let Err(cause) = settlement {
                let partial =
                    safe_order(&mut output, &evidence, &settlement_sources).then_some(output);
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
            if !safe_order(&mut output, &evidence, &settlement_sources) {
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
        crate::wire::product::exit::finish!("storage.DeleteProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id, no_wait);
            let mut evidence = self.write_evidence();
            field_id(DELETE, "ProjectID", &input.project_id, &evidence)
                .map_err(|error| not_sent(*error))?;
            let region = self
                .resolve_region(ctx, DELETE, &input.region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let mut sources = region.sources;
            let region = &region.region_id;
            let rows = self
                .guard_projects(ctx, DELETE, (region, &sources), &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            sources.extend(rows.sources().map_err(|error| not_sent(*error))?);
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
                .source(
                    self,
                    ctx,
                    Some(Target {
                        region,
                        sources: &sources,
                        path: &[&input.project_id],
                        query: &[("limit", "1000")],
                    }),
                    true,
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
                .map_err(|error| not_sent(*error))?;
            sources.extend(empty.sources().map_err(|error| not_sent(*error))?);
            if !empty
                .into_checked(&evidence)
                .map_err(|error| not_sent(*error))?
            {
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
                sources: &sources,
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
                let poll = ProjectPoll::new(
                    ctx,
                    self.session.clock(),
                    Duration::from_secs(60),
                    DELETE,
                    "project still present after 60s",
                );
                let result: Result<(), Box<Error>> = async {
                    sources.extend(&answer.confirmation_sources(DELETE)?);
                    let mut next = sources.clone();
                    guarded_poll!(&mut evidence, {
                        poll.result(&evidence, Ok(()))?;
                        let step = self
                            .guard_projects(&poll.context, DELETE, (region, &next), &mut evidence)
                            .await;
                        let rows = poll.result(&evidence, step)?;
                        next = sources.clone();
                        next.extend(rows.sources()?);
                        if decide_with_sources(&evidence, &next, |_| {
                            rows.recheck(&evidence).map(|rows| {
                                !rows.iter().any(|row| row.project.id == input.project_id)
                            })
                        })?? {
                            return Ok(());
                        }
                        poll.pause(&evidence).await?;
                    })
                }
                .await;
                if let Err(error) = result {
                    return Err(unsettled(
                        DELETE,
                        *error,
                        Some(DeleteProjectOutput {}),
                        DELETE_RECOVERY,
                        &evidence,
                    ));
                }
            }
            Ok(DeleteProjectOutput {})
        })
    }

    async fn guard_projects(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        (region, sources): (&str, &SourceSet),
        evidence: &mut Evidence,
    ) -> Result<Guarded<Vec<ProjectRecord>>, Box<Error>> {
        let read = Read {
            list_guard: Some(super::wire::ListGuard::Catalog(op)),
            ..Read::get(op, "internal/v1/projects")
        };
        read.source(
            self,
            ctx,
            Some(Target::region(region, sources)),
            op == DELETE,
            evidence,
            |answer, evidence| project_rows(answer, op, region, evidence),
        )
        .await
    }

    async fn confirm_project(
        &self,
        ctx: &RequestContext,
        target: (&str, &CreateProjectInput, Spec, &mut SourceSet),
        before: &[ProjectRecord],
        answer: &Ack,
        (output, project_sources): (&mut CreateProjectOutput, &mut SourceSet),
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        let (region, input, spec, next) = target;
        next.extend(&answer.confirmation_sources(CREATE)?);
        let sources = next.clone();
        let unknown = |evidence: &Evidence| {
            error(
                CREATE,
                "",
                "order response has no recognized data",
                evidence,
            )
        };
        let decoded = answer.project.as_ref().ok_or_else(|| unknown(evidence))?;
        let echo = &decoded.record.project;
        let accepted = decoded.record.matches(region, &input.name, spec);
        let checkout = decoded.checkout;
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
            let poll = ProjectPoll::new(
                ctx,
                self.session.clock(),
                Duration::from_secs(120),
                CREATE,
                "project confirmation timed out after 120s",
            );
            poll.result(evidence, Ok(()))?;
            let step = self
                .guard_projects(&poll.context, CREATE, (region, &sources), evidence)
                .await;
            poll.result(evidence, step)?;
            return Err(unknown(evidence));
        }
        let poll = ProjectPoll::new(
            ctx,
            self.session.clock(),
            Duration::from_secs(120),
            CREATE,
            "project readiness timed out after 120s",
        );
        guarded_poll!(evidence, {
            poll.result(evidence, Ok(()))?;
            let step = async {
                let rows = self
                    .guard_projects(&poll.context, CREATE, (region, next), evidence)
                    .await?;
                *next = sources.clone();
                let inventory = rows.sources()?;
                next.extend(inventory);
                let rows = rows.recheck(evidence)?;
                decide_with_sources(evidence, next, |_| {
                    let mut found = rows.iter().filter(|row| row.project.name == input.name);
                    if let Some(row) = found.next() {
                        let project = &row.project;
                        if found.next().is_some()
                            || before.iter().any(|row| row.project.id == project.id)
                        {
                            return Err(error(
                                CREATE,
                                "",
                                "project confirmation is ambiguous",
                                evidence,
                            ));
                        }
                        if !row.matches(region, &input.name, spec)
                            || (accepted && project.id != echo.id)
                        {
                            return Err(error(
                                CREATE,
                                "",
                                "project identity, type, or quota did not match",
                                evidence,
                            ));
                        }
                        output.project = Some(project.clone());
                        *project_sources = inventory.clone();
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
                            return Ok(true);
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
                        return Ok(true);
                    }
                    Ok(false)
                })?
            }
            .await;
            if poll.result(evidence, step)? {
                return Ok(());
            }
            poll.pause(evidence).await?;
        })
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

fn safe_order(out: &mut CreateProjectOutput, evidence: &Evidence, sources: &SourceSet) -> bool {
    decide_with_sources(evidence, sources, |_| {
        !evidence.text_reflects(&out.monthly_price.to_string())
            && !evidence.text_reflects(&out.total_price.to_string())
            && out.project.as_mut().is_none_or(|project| {
                !evidence.id_reflects(&project.id)
                    && !evidence.id_reflects(&project.region_id)
                    && project.redact(evidence)
            })
    })
    .unwrap_or(false)
}
