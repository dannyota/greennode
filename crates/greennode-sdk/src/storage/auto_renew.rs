use serde_json::value::RawValue;
use time::OffsetDateTime;

use super::catalog::{QUOTE, monthly, resolve, validate_quote_input};
use super::project_write_models::ProjectRecord;
use super::project_writes::project_rows;
use super::reads::ResolvedRegion;
use super::reads::read_failure;
use super::wire::{ListGuard, Read, error, invalid_input};
use super::write_wire::{Target, field_id};
use super::{
    Client, CreateProjectInput, GetProjectAutoRenewInput, GetProjectAutoRenewOutput,
    ProjectAutoRenew,
};
use crate::billing_resources::{self, RenewPeriod, Resource};
use crate::go_text::go_equal_fold;
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
    operation::RefusedGuard,
};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

const GET: &str = "storage.GetProjectAutoRenew";
const PROJECTS: &str = "storage.ListProjects";
pub(super) const PRODUCT: &str = "vstorage";
pub(super) const ARTIFACT: &str = "object-storage";

pub(super) struct Observation {
    pub(super) state: ProjectAutoRenew,
    pub(super) project: ProjectRecord,
    pub(super) resource: Resource,
    pub(super) region_id: String,
    pub(super) sources: SourceSet,
}

#[derive(Debug)]
pub(super) struct RenewalDisagreement;

impl crate::error::DetailValue for RenewalDisagreement {}

pub(super) struct RenewalContinuation(pub(super) SourceSet);

impl crate::error::ReceiptDetail for RenewalContinuation {}

#[expect(
    clippy::result_large_err,
    reason = "SDK failures retain typed errors and partial output"
)]
impl Client {
    /// Reads a project's joined renewal state and previews a current quote when available.
    pub async fn get_project_auto_renew(
        &self,
        ctx: &RequestContext,
        input: GetProjectAutoRenewInput,
    ) -> Result<GetProjectAutoRenewOutput, Failure<GetProjectAutoRenewOutput>> {
        crate::wire::product::exit::finish!("storage.GetProjectAutoRenew", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; project_id, region, period_months);
            let mut evidence = Evidence::new();
            evidence.absorb(self.session.configured_credentials());
            validate_period(GET, &input.project_id, input.period_months, &evidence)
                .map_err(|error| read_failure(*error))?;
            let region = self
                .resolve_region(ctx, GET, &input.region, &mut evidence)
                .await
                .map_err(|error| read_failure(*error))?;
            let mut observed = self
                .observe_renewal(
                    ctx,
                    GET,
                    (&region, &input.project_id),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await
                .map_err(|error| read_failure(*error))?;
            let months = observed.state.preview(input.period_months);
            let priced = self
                .price_renewal(ctx, &mut observed, (months, None), &mut evidence)
                .await;
            let output = decide_with_sources(&evidence, &observed.sources, |_| {
                GetProjectAutoRenewOutput {
                    state: Some(observed.state),
                }
            })
            .map_err(|error| read_failure(*error))?;
            match price_interruption(ctx, self.session.clock(), priced) {
                Ok(()) => Ok(output),
                Err(error) => Err(Failure::new(*error, Some(output), WriteDispatch::NotAWrite)),
            }
        })
    }

    pub(super) async fn observe_renewal(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        (region, project_id): (&ResolvedRegion, &str),
        authorizing: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Observation, Box<Error>> {
        let region_id = &region.region_id;
        let mut sources = region.sources.clone();
        let mut prior = authorizing.clone();
        prior.extend(&sources);
        let read = Read {
            list_guard: Some(ListGuard::Renewal(op)),
            ..Read::get(PROJECTS, "internal/v1/projects")
        };
        let rows = read
            .source(
                self,
                ctx,
                Some(Target::region(region_id, &prior)),
                false,
                evidence,
                |answer, evidence| {
                    answer.require_success(PROJECTS, evidence)?;
                    let fields = answer.fields();
                    if let (Some(data), Some(datas)) = (fields.get("data"), fields.get("datas")) {
                        compare_project_lists(op, data, datas, evidence)?;
                    }
                    project_rows(answer, op, region_id, evidence)
                },
            )
            .await?;
        sources.extend(rows.sources()?);
        prior.extend(rows.sources()?);
        let project = rows
            .into_checked(evidence)?
            .into_iter()
            .find(|row| row.project.id == project_id)
            .ok_or_else(|| {
                let message = format!(
                    "vngcloud: resource not found: {op}: project absent from complete regional list"
                );
                Box::new(
                    Error::new(ErrorClass::NotFound).with_detail(RecoveryAdvice::new(&message)),
                )
            })?;
        let resources =
            billing_resources::list_with_sources(&self.session, ctx, &prior, evidence).await?;
        sources.extend(resources.sources()?);
        prior.extend(resources.sources()?);
        let invalid = |message| error(op, "", message, evidence);
        let mut matches = resources.rows(evidence)?.filter(|(row, _)| {
            row.product == PRODUCT && row.artifact_type == ARTIFACT && row.artifact_id == project_id
        });
        let (resource, period) = matches
            .next()
            .ok_or_else(|| invalid("project has no matching billing resource"))?;
        if matches.next().is_some() {
            return Err(invalid("duplicate billing resource identity"));
        }
        let state = decide_with_sources(evidence, &prior, |_| {
            join_renewal(
                op,
                &project,
                &region.region_name,
                resource,
                period,
                evidence,
            )
        })?
        .map_err(|error| {
            if error.detail::<RenewalDisagreement>().is_some() {
                Box::new((*error).with_receipt_detail(RenewalContinuation(sources.clone())))
            } else {
                error
            }
        })?;
        Ok(Observation {
            state,
            project,
            resource: resource.clone(),
            region_id: region_id.clone(),
            sources,
        })
    }

    pub(super) async fn price_renewal(
        &self,
        ctx: &RequestContext,
        observed: &mut Observation,
        (months, cap): (i64, Option<f64>),
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        observed.state.quote_period_months = months;
        let result = self
            .renewal_monthly_price(ctx, observed, cap.map(|cap| (Some(months), cap)), evidence)
            .await
            .and_then(|(monthly, sources)| {
                observed
                    .state
                    .set_prices(monthly)
                    .then_some(sources)
                    .ok_or_else(|| {
                        error(
                            QUOTE,
                            "",
                            "renewal estimate is not finite and positive",
                            evidence,
                        )
                    })
            });
        match result {
            Ok(sources) => {
                observed.sources.extend(&sources);
                Ok(())
            }
            Err(error) => {
                observed.state.price_error_code = price_failure_code(&error).into();
                Err(error)
            }
        }
    }

    async fn renewal_monthly_price(
        &self,
        ctx: &RequestContext,
        observed: &Observation,
        cap: Option<(Option<i64>, f64)>,
        evidence: &mut Evidence,
    ) -> Result<(f64, SourceSet), Box<Error>> {
        let record = &observed.project;
        let project = &record.project;
        if project.period != 0 {
            return Err(invalid_input(
                "storage.QuoteCreateProject: fixed-period projects are unsupported",
            ));
        }
        if [
            "projectType",
            "projectTypeName",
            "purchaseTypeId",
            "purchaseTypeName",
            "totalQuota",
        ]
        .into_iter()
        .any(|key| !present(record, key))
        {
            return Err(error(
                QUOTE,
                "",
                "project price identity is incomplete",
                evidence,
            ));
        }
        let quota = record
            .exact_quota
            .filter(|quota| *quota > 0)
            .ok_or_else(|| error(QUOTE, "", "quota is not positive integral GB", evidence))?;
        validate_quote_input(
            QUOTE,
            &CreateProjectInput::new(&project.project_type_name, quota),
        )?;
        let region = &observed.region_id;
        let mut sources = observed.sources.clone();
        let catalog = self
            .read_catalog(ctx, QUOTE, (region, &sources), evidence)
            .await?;
        sources.extend(catalog.sources()?);
        let catalog = &catalog.recheck(evidence)?.selection;
        if !catalog
            .types
            .iter()
            .any(|row| row.id == project.project_type && row.name == project.project_type_name)
            || !catalog.purchases.iter().any(|row| {
                row.id == project.purchase_type_id && row.title == project.purchase_type_name
            })
        {
            return Err(error(
                QUOTE,
                "",
                "project catalog identity is unknown or conflicting",
                evidence,
            ));
        }
        let spec = resolve(QUOTE, catalog, &project.project_type_name, quota, evidence)?;
        if spec.project != project.project_type
            || spec.purchase != project.purchase_type_id
            || monthly(QUOTE, catalog)?.is_none_or(|row| row.title != project.purchase_type_name)
        {
            return Err(invalid_input(
                "storage.QuoteCreateProject: unsupported project purchase identity",
            ));
        }
        let quote = self
            .submit_quote(ctx, QUOTE, (region, &sources), (spec, cap), evidence)
            .await
            .map_err(|error| {
                if error.has_class(ErrorClass::Unpriced) {
                    Box::new((*error).with_detail(RecoveryAdvice::new(
                        "vngcloud: quote priced the order at 0; refusing to order an unpriced paid resource: storage.QuoteCreateProject",
                    )))
                } else {
                    error
                }
            })?;
        sources.extend(quote.sources()?);
        Ok((quote.into_checked(evidence)?.monthly_price, sources))
    }
}

fn compare_project_lists(
    op: &'static str,
    data: &RawValue,
    datas: &RawValue,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    use crate::model::wire::dynamic;

    match (dynamic(data), dynamic(datas)) {
        (Ok(left), Ok(right)) if left == right => Ok(()),
        (Ok(_), Ok(_)) => Err(error(op, "", "project list fields conflict", evidence)),
        _ => Err(error(op, "", "project list is malformed", evidence)),
    }
}

fn join_renewal(
    op: &'static str,
    project: &ProjectRecord,
    region: &str,
    resource: &Resource,
    period: RenewPeriod,
    evidence: &Evidence,
) -> Result<ProjectAutoRenew, Box<Error>> {
    let invalid = |message| error(op, "", message, evidence);
    let end_billing_time = resource
        .end_billing_time
        .ok_or_else(|| invalid("billing resource has no end timestamp"))?;
    let end_time =
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(end_billing_time) * 1_000_000)
            .ok()
            .filter(|time| (1..=9999).contains(&time.year()))
            .ok_or_else(|| invalid("billing end timestamp is outside RFC3339 range"))?;
    let project = &project.project;
    let enabled = project
        .enable_auto_renew
        .filter(|_| !project.region_name.is_empty())
        .ok_or_else(|| invalid("project has no region name or explicit renewal state"))?;
    if !go_equal_fold(&project.region_name, region) {
        return Err(invalid("project region identity conflicts"));
    }
    let conflict = |message| Box::new((*invalid(message)).with_detail(RenewalDisagreement));
    let (enabled, period_months) = match resource.renew_type.as_str() {
        "MANUAL"
            if !enabled
                && !matches!(period, RenewPeriod::Value(_))
                && project.auto_renew_period.unwrap_or(0) == 0 =>
        {
            (Some(false), None)
        }
        "MANUAL" => return Err(conflict("manual renewal reads conflict")),
        "AUTO-RENEW" => match period {
            RenewPeriod::Value(months)
                if enabled && months > 0 && project.auto_renew_period == Some(months) =>
            {
                (Some(true), Some(months))
            }
            _ => return Err(conflict("enabled renewal reads conflict")),
        },
        _ => (None, None),
    };
    Ok(ProjectAutoRenew {
        project_id: project.id.clone(),
        region: project.region_name.clone(),
        project_name: project.name.clone(),
        end_billing_time,
        end_time,
        renew_type: resource.renew_type.clone(),
        enabled,
        period_months,
        quote_period_months: period_months.unwrap_or(1),
        monthly_price: None,
        quoted_renewal_charge: None,
        next_charge: None,
        currency: String::new(),
        price_status: "Unavailable".into(),
        price_error_code: "NotRequested".into(),
    })
}

impl ProjectAutoRenew {
    pub(super) fn preview(&self, explicit: Option<i64>) -> i64 {
        explicit.or(self.period_months).unwrap_or(1)
    }

    pub(super) fn is_target(&self, enabled: bool, months: i64) -> bool {
        self.enabled == Some(enabled) && (!enabled || self.period_months == Some(months))
    }

    pub(super) fn copy_prices(&mut self, from: &Self) {
        self.quote_period_months = from.quote_period_months;
        self.price_error_code.clone_from(&from.price_error_code);
        if let Some(monthly) = from.monthly_price
            && !self.set_prices(monthly)
        {
            self.price_error_code = "QuoteFailed".into();
        }
    }

    fn set_prices(&mut self, monthly: f64) -> bool {
        let quoted = monthly * self.quote_period_months as f64;
        let next = self.period_months.map(|months| monthly * months as f64);
        if !finite_positive(quoted) || next.is_some_and(|amount| !finite_positive(amount)) {
            return false;
        }
        self.monthly_price = Some(monthly);
        self.quoted_renewal_charge = Some(quoted);
        self.next_charge = next;
        self.currency = "VND".into();
        self.price_status = "Quoted".into();
        self.price_error_code.clear();
        true
    }
}

fn finite_positive(amount: f64) -> bool {
    amount.is_finite() && amount > 0.0
}

pub(super) fn present(record: &ProjectRecord, key: &str) -> bool {
    record
        .fields
        .get(key)
        .is_some_and(|value| value.get() != "null")
}

pub(super) fn supported_period(months: i64) -> bool {
    matches!(months, 1 | 3 | 6 | 12)
}

pub(super) fn validate_period(
    op: &'static str,
    id: &str,
    period: Option<i64>,
    evidence: &Evidence,
) -> Result<(), Box<Error>> {
    field_id(op, "ProjectID", id, evidence)?;
    if period.is_some_and(|months| !supported_period(months)) {
        return Err(invalid_input(&format!(
            "{op}: PeriodMonths must be 1, 3, 6, or 12"
        )));
    }
    Ok(())
}

pub(super) fn price_interruption(
    ctx: &RequestContext,
    clock: &dyn crate::Clock,
    result: Result<(), Box<Error>>,
) -> Result<(), Box<Error>> {
    if let Some(end) = ctx.check(clock) {
        return Err(Box::new(end.into()));
    }
    result.or_else(|error| {
        if matches!(
            error.class(),
            ErrorClass::Cancelled | ErrorClass::DeadlineExceeded
        ) {
            Err(error)
        } else {
            Ok(())
        }
    })
}

fn price_failure_code(error: &Error) -> &'static str {
    if error.detail::<RefusedGuard>().is_some() {
        return "QuoteFailed";
    }
    [
        (ErrorClass::Unpriced, "Unpriced"),
        (ErrorClass::InvalidInput, "InvalidInput"),
        (ErrorClass::Auth, "Unauthorized"),
        (ErrorClass::PermissionDenied, "Forbidden"),
        (ErrorClass::RateLimited, "Throttled"),
        (ErrorClass::Cancelled, "Canceled"),
        (ErrorClass::DeadlineExceeded, "Timeout"),
    ]
    .into_iter()
    .find_map(|(class, code)| error.has_class(class).then_some(code))
    .unwrap_or("QuoteFailed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::test_server::{Response, Server};
    use crate::{Config, ConfigOptions, CredentialsProvider, EndpointOverrides, Secret, Token};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const EARLY: &str = "toy-renewal-early-bearer";
    const LATE: &str = "toy-renewal-late-bearer";

    struct Rotating {
        calls: AtomicUsize,
        rotates_at: usize,
    }

    impl CredentialsProvider for Rotating {
        fn token<'a>(
            &'a self,
            _: &'a RequestContext,
        ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
            let value = if self.calls.fetch_add(1, Ordering::SeqCst) < self.rotates_at {
                EARLY
            } else {
                LATE
            };
            Box::pin(async move { Ok(Token::new(Secret::new(value), None)) })
        }

        fn invalidate<'a>(
            &'a self,
            _: &'a RequestContext,
            _: &'a Secret,
        ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn ok(body: &str) -> Response {
        Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        }
    }

    #[tokio::test]
    async fn observe_renewal_rechecks_region_and_projects_before_billing_resources() {
        for (dirty, expected_requests) in [("region", 2), ("projects", 2), ("none", 3)] {
            let region_note = if dirty == "region" { LATE } else { "ordinary" };
            let project_note = if dirty == "projects" {
                LATE
            } else {
                "ordinary"
            };
            let regions = format!(
                r#"{{"success":true,"datas":[{{"regionId":"region-id-2","regionName":"HCM04","ignored":"{region_note}"}}]}}"#
            );
            let projects = format!(
                r#"{{"success":true,"datas":[{{"projectId":"project-1","projectName":"backups","regionId":"region-id-2","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"projectTypeName":"Gold","purchaseTypeId":4,"purchaseTypeName":"Pay monthly","enableAutoRenew":false,"autoRenewPeriod":0,"ignored":"{project_note}"}}]}}"#
            );
            let resources = r#"{"code":200,"data":{"data":[{"artifactId":"project-1","artifactType":"object-storage","product":"vstorage","renewType":"MANUAL","billingType":"PREPAID","channel":0,"isRenewing":null,"endBillingTime":1890000000123,"renewPeriod":null}]}}"#;
            let server = Server::start(vec![ok(&regions), ok(&projects), ok(resources)]);
            let config = Config::new(
                ConfigOptions::default()
                    .with_region("hcm-3".into())
                    .with_clock(crate::testing::retry_clock())
                    .with_credentials_provider(Arc::new(Rotating {
                        calls: AtomicUsize::new(0),
                        rotates_at: 2,
                    }))
                    .with_endpoint_overrides(EndpointOverrides {
                        storage: Some(server.origin.clone()),
                        billing: Some(server.origin.clone()),
                        ..Default::default()
                    }),
            )
            .unwrap();
            config
                .session()
                .set_test_product_root(server.root_der.clone());
            let client = Client::new(&config);
            let (ctx, _) = RequestContext::new();
            let mut evidence = Evidence::new();
            let region = client
                .resolve_region(&ctx, GET, "", &mut evidence)
                .await
                .unwrap();
            let result = client
                .observe_renewal(
                    &ctx,
                    GET,
                    (&region, "project-1"),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await;
            assert_eq!(server.requests(), expected_requests, "dirty source {dirty}");
            if dirty == "none" {
                assert!(result.is_ok());
            } else {
                assert!(result.is_err());
            }
        }
    }
}
