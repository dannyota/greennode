use super::mutation::SendGuard;
use super::mutation::{
    GuardedBody, Mutation, Reply, before_write, maybe_sent, not_sent, screen_details,
};
use super::settlement::{NAME_PAGE_CAP, Names, Wait, name_failure, uncertain};
use super::wire::{check_path_id, input_error, requires_failure};
use super::{Client, CreateLogProjectInput, LogProject, ResponseField};
use crate::wire::product::guard::{AcknowledgedId, ReceiptClass, SourceSet, decide_with_sources};
use crate::wire::product::{absence::AbsenceRoute, evidence::Evidence, redirect::Retry};
use crate::wire::strict_json::{Shape, ShapeField};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::time::Duration;

const ORDER: Mutation = Mutation {
    success: &[StatusCode::OK, StatusCode::CREATED],
    private: false,
    ..Mutation::standard(
        "monitor.CreateLogProject",
        "billing-api/v2/log/quotas",
        &Method::POST,
    )
};
const PROJECT_ABSENCE: AbsenceRoute =
    AbsenceRoute::global(DELETE.id, "GET", "log-api/v1/projects/{}");
const DELETE_ABSENCE: AbsenceRoute = AbsenceRoute::global(DELETE.id, "DELETE", DELETE.route);
const PURGE_ABSENCE: AbsenceRoute = AbsenceRoute::global(PURGE.id, "DELETE", PURGE.route);
const DELETE: Mutation = Mutation {
    discard_ack: true,
    success: &[StatusCode::OK, StatusCode::NO_CONTENT],
    retry: Retry::Repeatable,
    private: false,
    ..Mutation::standard(
        "monitor.DeleteLogProject",
        "billing-api/v1/log/quotas/{}",
        &Method::DELETE,
    )
};
const PURGE: Mutation = Mutation {
    route: "billing-api/v1/trash/log/quotas/{}",
    ..DELETE
};
const ORDER_BODY: Shape<'static> = Shape::Object(&[ShapeField {
    name: "orderId",
    shape: Shape::Any,
}]);
const POLL: Duration = Duration::from_secs(2);

/// Result of ordering a log project.
#[derive(Clone, Serialize)]
pub struct CreateLogProjectOutput {
    /// Project confirmed by settlement, or an empty project otherwise.
    #[serde(rename = "LogProject")]
    pub log_project: LogProject,
    /// Order identifier when supplied by the billing API.
    #[serde(rename = "OrderID")]
    pub order_id: String,
}

/// Selects a log project to trash or permanently purge.
#[derive(Clone)]
pub struct DeleteLogProjectInput {
    /// Log project identifier.
    pub log_project_id: String,
    /// Also purges the project from trash.
    pub purge: bool,
    /// Skips the baseline lookup and post-delete settlement.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteLogProjectInput {
    log_project_id,
    purge,
    no_wait
});
impl DeleteLogProjectInput {
    /// Selects a project for soft deletion.
    pub fn new(log_project_id: impl Into<String>) -> Self {
        Self {
            log_project_id: log_project_id.into(),
            purge: false,
            no_wait: false,
        }
    }
}
/// Acknowledgement that the selected project was deleted or purged.
#[derive(Clone, Serialize)]
pub struct DeleteLogProjectOutput {}

impl Client {
    /// Prices a new log project and orders it once when the quote fits the price limit.
    pub async fn create_log_project(
        &self,
        ctx: &RequestContext,
        input: CreateLogProjectInput,
    ) -> Result<CreateLogProjectOutput, Failure<CreateLogProjectOutput>> {
        crate::wire::product::exit::finish!("monitor.CreateLogProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, description, class, retention_days, gb_per_day, max_price, no_wait);
            if input.name.is_empty() {
                return Err(before_write(requires_failure(ORDER.id, "Name")));
            }
            crate::quote::check_max_price(ORDER.id, input.max_price).map_err(not_sent)?;
            let mut evidence = self
                .write_evidence(ctx, &[&input.name, &input.description, &input.class])
                .map_err(not_sent)?;
            let (existing, sources) = self.find_log_project(ctx, &ORDER, &input.name, &mut evidence, &SourceSet::default())
                .await.map_err(not_sent)?;
            if existing.is_some() {
                return Err(not_sent(input_error(format!(
                    "vngcloud: invalid input: {} requires Name a name not already used by a log project",
                    ORDER.id
                ))));
            }
            let mut terms = self
                .prepare_log_order(ctx, ORDER.id, &input, &mut evidence, sources)
                .await
                .map_err(not_sent)?;
            let (quote, quote_source) = self
                .price_log_order(ctx, ORDER.id, &terms, &mut evidence)
                .await
                .map_err(not_sent)?;
            let ResponseField::Value(quoted) = quote.optimum_price else {
                return Err(not_sent(ORDER.invalid(200, &evidence)));
            };
            let formatted_quote = format!("{quoted:.0}");
            let formatted_cap = format!("{:.0}", input.max_price);
            if evidence.text_reflects(&formatted_quote) || evidence.text_reflects(&formatted_cap) {
                return Err(not_sent(ORDER.invalid(200, &evidence)));
            }
            terms.sources.extend(&quote_source);
            if quoted > input.max_price {
                return Err(not_sent(Error::new(ErrorClass::PriceAboveMax).with_outer_detail(format!("vngcloud: quoted price is above MaxPrice: {}: quote {formatted_quote} VND exceeds MaxPrice {formatted_cap} VND",ORDER.id))));
            }
            let sorted = crate::model::sorted_value::sorted(&terms.body);
            let body = GuardedBody {
                value: &sorted,
                ids: &[&terms.class_id, &terms.package_id],
            };
            let reply = self
                .mutate_guarded(ctx, &ORDER, &[], Some(&body), &mut evidence, SendGuard { sources: Some(&terms.sources), ..SendGuard::default() })
                .await
                .map_err(order_advice)?;
            drop(terms);
            let (order_id, receipt, stable) = decode_order_ack(&reply, &evidence)?;
            let mut output = CreateLogProjectOutput {
                log_project: LogProject::default(),
                order_id,
            };
            if input.no_wait {
                return Ok(output);
            }
            let result = self
                .wait_project_active(ctx, &input.name, &mut output.log_project, &mut evidence, stable)
                .await;
            if let Some(receipt) = &receipt {
                receipt.recheck(&evidence).map_err(|error| maybe_sent(*error))?;
            }
            if let Err(cause) = result {
                let safe = evidence.can_retain_partial()
                    && safe_project_guard(&output.log_project, &evidence);
                return Err(Failure::new(
                    screen_details(
                        uncertain(&ORDER, "log project order was accepted", cause),
                        &evidence,
                    ),
                    safe.then_some(output),
                    WriteDispatch::MayHaveBeenSent,
                ));
            }
            Ok(output)
        }; monitor)
    }
    /// Trashes the selected log project and optionally purges it from trash.
    pub async fn delete_log_project(
        &self,
        ctx: &RequestContext,
        input: DeleteLogProjectInput,
    ) -> Result<DeleteLogProjectOutput, Failure<DeleteLogProjectOutput>> {
        crate::wire::product::exit::finish!("monitor.DeleteLogProject", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; log_project_id, purge, no_wait);
            check_path_id(DELETE.id, "LogProjectID", &input.log_project_id).map_err(before_write)?;
            let id = &input.log_project_id;
            let mut evidence = self.write_evidence(ctx, &[id]).map_err(not_sent)?;
            let mut delete_sources = SourceSet::default();
            let before = if input.no_wait {
                None
            } else {
                match self
                    .read_guarded_log_project(ctx, &DELETE, id, &mut evidence, &SourceSet::default())
                    .await
                {
                    Ok((project, proof)) => {
                        delete_sources.extend(&proof);
                        Some((project, proof))
                    }
                    Err(error) if input.purge => {
                        let absence = match error.absence_sources(PROJECT_ABSENCE, &[id]) {
                            Ok(Some(absence)) => absence,
                            Ok(None) => return Err(not_sent(error)),
                            Err(refusal) => return Err(not_sent(*refusal.into_error(error))),
                        };
                        decide_with_sources(&evidence, &absence, |_| ())
                            .map_err(|error| not_sent(*error))?;
                        delete_sources.extend(&absence);
                        None
                    }
                    Err(error) => return Err(not_sent(error)),
                }
            };
            let delete = self
                .mutate_guarded::<DeleteLogProjectOutput>(
                    ctx,
                    &DELETE,
                    &[id],
                    None,
                    &mut evidence,
                    SendGuard {
                        sources: Some(&delete_sources),
                        ..SendGuard::default()
                    },
                )
                .await;
            let mut purge_sources = delete_sources;
            let mut settle_sources = SourceSet::default();
            let mut missing = false;
            if let Err(failure) = delete {
                if !input.purge {
                    return Err(failure);
                }
                let absence = match failure.error().absence_sources(DELETE_ABSENCE, &[id]) {
                    Ok(Some(absence)) => absence,
                    Ok(None) => return Err(failure),
                    Err(refusal) => {
                        let (error, _, dispatch) = failure.into_parts();
                        return Err(Failure::new(*refusal.into_error(error), None, dispatch));
                    }
                };
                decide_with_sources(&evidence, &absence, |_| ())
                    .map_err(|error| Failure::new(*error, None, failure.write_dispatch()))?;
                purge_sources.extend(&absence);
                if before.is_some() {
                    settle_sources.extend(&absence);
                }
                missing = true;
            }
            if input.purge
                && let Err(failure) = self
                    .mutate_guarded::<DeleteLogProjectOutput>(
                        ctx,
                        &PURGE,
                        &[id],
                        None,
                        &mut evidence,
                        SendGuard {
                            sources: Some(&purge_sources),
                            ..SendGuard::default()
                        },
                    )
                    .await
            {
                if missing {
                    return Err(maybe_sent(failure.into_parts().0));
                }
                let absence = match failure.error().absence_sources(PURGE_ABSENCE, &[id]) {
                    Ok(Some(absence)) => absence,
                    Ok(None) => return Err(maybe_sent(failure.into_parts().0)),
                    Err(refusal) => return Err(maybe_sent(*refusal.into_error(failure.into_parts().0))),
                };
                decide_with_sources(&evidence, &absence, |_| ())
                    .map_err(|error| maybe_sent(*error))?;
                settle_sources.extend(&absence);
            }
            drop(purge_sources);
            if let Some((before, before_sources)) = before {
                settle_sources.extend(&before_sources);
                let result = self
                    .wait_project_trashed(ctx, id, &before, &settle_sources, &mut evidence)
                    .await;
                if let Err(error) = result {
                    return Err(Failure::new(
                        screen_details(
                            uncertain(&DELETE, "log project deletion was accepted", error),
                            &evidence,
                        ),
                        Some(DeleteLogProjectOutput {}),
                        WriteDispatch::MayHaveBeenSent,
                    ));
                }
            }
            Ok(DeleteLogProjectOutput {})
        }; monitor)
    }

    async fn find_log_project(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        name: &str,
        evidence: &mut Evidence,
        upstream: &SourceSet,
    ) -> Result<(Option<LogProject>, SourceSet), Error> {
        let mut sources = upstream.clone();
        let mut pages = SourceSet::default();
        let mut names = Names::new(0);
        for page in 0..NAME_PAGE_CAP {
            let (values, proof) = self
                .log_project_page_guard(ctx, mutation, name, page, evidence, &sources)
                .await?;
            sources.extend(&proof);
            pages.extend(&proof);
            if let Some(end) = ctx.check(self.session.clock()) {
                return Err(end.into());
            }
            if names.page(
                page,
                values,
                name,
                |project| (&project.id, &project.project_name),
                mutation,
                evidence,
            )? {
                let found = names.result();
                if found
                    .as_ref()
                    .is_some_and(|project| !safe_project_guard(project, evidence))
                {
                    return Err(mutation.invalid(200, evidence));
                }
                return decide_with_sources(evidence, &sources, |_| (found, pages))
                    .map_err(|error| *error);
            }
        }
        Err(name_failure(mutation, evidence))
    }
    async fn wait_project_active(
        &self,
        parent: &RequestContext,
        name: &str,
        output: &mut LogProject,
        evidence: &mut Evidence,
        mut sources: SourceSet,
    ) -> Result<(), Error> {
        let stable = sources.clone();
        let mut wait = Wait::new(parent, self.session.clock(), POLL, Duration::from_secs(120));
        crate::wire::product::guard::guarded_poll!(evidence, {
            let ctx = wait.next().await?;
            let (found, proof) = self
                .find_log_project(ctx, &ORDER, name, evidence, &sources)
                .await?;
            sources.clone_from(&stable);
            sources.extend(&proof);
            wait.check()?;
            if let Some(project) = found {
                *output = project;
                if output.status == "ACTIVE" {
                    return decide_with_sources(evidence, &sources, |_| ()).map_err(|error| *error);
                }
            }
        });
    }
    async fn wait_project_trashed(
        &self,
        parent: &RequestContext,
        id: &str,
        before: &LogProject,
        stable: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(), Error> {
        let mut sources = stable.clone();
        let mut wait = Wait::new(parent, self.session.clock(), POLL, Duration::from_secs(60));
        crate::wire::product::guard::guarded_poll!(evidence, {
            let ctx = wait.next().await?;
            let found = self
                .read_guarded_log_project(ctx, &DELETE, id, evidence, &sources)
                .await;
            wait.check()?;
            match found {
                Ok((found, proof))
                    if found.status != before.status
                        || found.billing_status != before.billing_status =>
                {
                    let mut decision = stable.clone();
                    decision.extend(&proof);
                    return decide_with_sources(evidence, &decision, |_| ())
                        .map_err(|error| *error);
                }
                Ok((_, proof)) => {
                    sources.clone_from(stable);
                    sources.extend(&proof);
                }
                Err(error) => {
                    let absence = match error.absence_sources(PROJECT_ABSENCE, &[id]) {
                        Ok(Some(absence)) => absence,
                        Ok(None) => return Err(error),
                        Err(refusal) => return Err(*refusal.into_error(error)),
                    };
                    let mut decision = stable.clone();
                    decision.extend(&absence);
                    return decide_with_sources(evidence, &decision, |_| ())
                        .map_err(|error| *error);
                }
            }
        });
    }
}

fn decode_order_ack(
    reply: &Reply,
    evidence: &Evidence,
) -> Result<(String, Option<AcknowledgedId>, SourceSet), Failure<CreateLogProjectOutput>> {
    #[derive(Default, Deserialize)]
    #[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
    struct Acknowledgement {
        #[serde(rename = "orderId")]
        #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
        order_id: Option<Box<RawValue>>,
    }
    let ack: Acknowledgement = reply
        .decode(&ORDER, &ORDER_BODY, evidence)
        .map_err(|error| order_advice(maybe_sent(error)))?;
    let order_id = ack
        .order_id
        .as_deref()
        .and_then(order_id)
        .unwrap_or_default();
    if !order_id.is_empty() && evidence.id_reflects(&order_id) {
        return Err(maybe_sent(ORDER.invalid(reply.status, evidence)));
    }
    let (receipt, stable) = if !order_id.is_empty() {
        let receipt = reply
            .acknowledged_id(&order_id)
            .map_err(maybe_sent)?
            .ok_or_else(|| maybe_sent(ORDER.invalid(reply.status, evidence)))?;
        receipt
            .recheck(evidence)
            .map_err(|error| maybe_sent(*error))?;
        let sources = receipt.sources();
        (Some(receipt), sources)
    } else {
        let sources = reply
            .clean_receipt()
            .ok_or_else(|| maybe_sent(ORDER.invalid(reply.status, evidence)))?
            .guard_source((), ReceiptClass::Ordinary, evidence)
            .map_err(|error| maybe_sent(*error))?
            .sources()
            .map_err(|error| maybe_sent(*error))?
            .clone();
        (None, sources)
    };
    Ok((order_id, receipt, stable))
}

fn order_id(raw: &RawValue) -> Option<String> {
    let value = raw.get();
    match value.as_bytes().first() {
        Some(b'"') => serde_json::from_str(value).ok(),
        Some(b'-' | b'0'..=b'9') => Some(value.into()),
        _ => None,
    }
}
fn order_advice<T>(failure: Failure<T>) -> Failure<T> {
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
    Failure::new(error.with_outer_detail("monitor.CreateLogProject: order may have already reached the server; list log projects by name before ordering again".to_owned()),partial,dispatch)
}

crate::wire::product::output::public_fields!(CreateLogProjectOutput {
    log_project,
    order_id
});
crate::wire::product::output::public_fields!(DeleteLogProjectOutput {});

pub(super) fn safe_project_guard(project: &LogProject, evidence: &Evidence) -> bool {
    !(evidence.id_reflects(&project.id)
        || [
            &project.project_name,
            &project.project_description,
            &project.status,
            &project.billing_status,
            &project.project_type,
            &project.created_at,
        ]
        .into_iter()
        .any(|value| evidence.text_reflects(value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Product, Response, Server, with_write_loopback};
    use crate::wire::product::{exit, operation::RefusedGuard};
    use crate::{Config, ConfigOptions, Secret};

    #[tokio::test]
    async fn full_receipt_pool_refuses_empty_and_null_log_project_acks() {
        for body in [b"" as &[u8], b"null"] {
            let server = Server::start(vec![Response::Http {
                status: "201 Created".into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body: body.to_vec(),
            }]);
            let options = ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("fixture-log-pool-bearer"));
            let config =
                Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap();
            let client = Client::new(&config);
            let (ctx, _) = RequestContext::new();
            exit::scope(async {
                let mut evidence = Evidence::for_write();
                let wire = serde_json::json!({"packageId": "pkg-1"});
                let body = GuardedBody {
                    value: &wire,
                    ids: &["pkg-1"],
                };
                let op = Mutation {
                    retry: Retry::NonIdempotent,
                    ..ORDER
                };
                let reply = client
                    .mutate::<()>(&ctx, &op, &[], Some(&body), &mut evidence)
                    .await
                    .unwrap();
                let _held: Vec<_> = (0..512)
                    .map(|_| evidence.retain_test_receipt("test.guard", b"{}").unwrap())
                    .collect();
                let failure = decode_order_ack(&reply, &evidence)
                    .expect_err("full receipt pool must refuse empty and null log project acks");
                assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
                assert!(failure.error().has_class(ErrorClass::InvalidInput));
                assert!(failure.error().detail::<RefusedGuard>().is_some());
            })
            .await;
            assert_eq!(server.requests(), 1);
        }
    }
}
