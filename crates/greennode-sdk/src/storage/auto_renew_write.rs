use std::time::Duration;

use super::auto_renew::{
    ARTIFACT, Observation, PRODUCT, RenewalContinuation, present, price_interruption,
    supported_period, validate_period,
};
use super::reads::ResolvedRegion;
use super::wire::{error, invalid_input};
use super::write_wire::{ProjectPoll, join_causes, not_sent, unsettled};
use super::{Client, ProjectAutoRenew, PutProjectAutoRenewInput, PutProjectAutoRenewOutput};
use crate::billing_resources::{self, AutoRenewInfo, RenewalRejection, Setting};
use crate::wire::product::{
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources, guarded_poll},
};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

const PUT: &str = "storage.PutProjectAutoRenew";
const WAIT: Duration = Duration::from_secs(30);
const CONFIRM_TIMEOUT: &str = "auto-renew confirmation timed out after 30s";
const RECONCILE_TIMEOUT: &str = "auto-renew reconciliation timed out";
const RECOVERY: &str =
    "Read GetProjectAutoRenew and reconcile both lists before a new deliberate setting.";

struct LastObservation {
    state: ProjectAutoRenew,
    sources: SourceSet,
}

impl LastObservation {
    fn output(self, evidence: &Evidence, changed: bool) -> Option<PutProjectAutoRenewOutput> {
        if !evidence.can_retain_partial() {
            return None;
        }
        decide_with_sources(evidence, &self.sources, |_| PutProjectAutoRenewOutput {
            state: Some(self.state),
            changed,
        })
        .ok()
    }
}

#[expect(
    clippy::result_large_err,
    reason = "SDK failures retain typed errors and partial output"
)]
impl Client {
    /// Sets automatic renewal and confirms it against both inventories.
    /// The local cap checks today's estimate. An enable can authorize repeated future charges.
    pub async fn put_project_auto_renew(
        &self,
        ctx: &RequestContext,
        input: PutProjectAutoRenewInput,
    ) -> Result<PutProjectAutoRenewOutput, Failure<PutProjectAutoRenewOutput>> {
        crate::wire::product::exit::finish!("storage.PutProjectAutoRenew", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; project_id, region, enabled, period_months, max_price);
            self.set_renewal(ctx, input).await
        })
    }

    async fn set_renewal(
        &self,
        ctx: &RequestContext,
        input: PutProjectAutoRenewInput,
    ) -> Result<PutProjectAutoRenewOutput, Failure<PutProjectAutoRenewOutput>> {
        let mut evidence = self.write_evidence();
        validate_period(PUT, &input.project_id, input.period_months, &evidence)
            .map_err(|error| not_sent(*error))?;
        let invalid = || {
            not_sent(*invalid_input(
                "storage.PutProjectAutoRenew: requires Enabled, no period on disable, and finite nonnegative MaxPrice",
            ))
        };
        let enabled = input.enabled.ok_or_else(invalid)?;
        if (!enabled && input.period_months.is_some())
            || !crate::quote::valid_max_price(input.max_price)
        {
            return Err(invalid());
        }
        let preflight_failure = |error: Box<Error>| {
            Failure::new(
                *error,
                Some(PutProjectAutoRenewOutput::default()),
                WriteDispatch::NotSent,
            )
        };
        let region = self
            .resolve_region(ctx, PUT, &input.region, &mut evidence)
            .await
            .map_err(preflight_failure)?;
        let mut observed = self
            .observe_renewal(
                ctx,
                PUT,
                (&region, &input.project_id),
                &SourceSet::default(),
                &mut evidence,
            )
            .await
            .map_err(preflight_failure)?;
        let months = if enabled {
            observed.state.preview(input.period_months)
        } else {
            1
        };
        if observed.state.is_target(enabled, months) {
            let priced = if enabled {
                self.price_renewal(ctx, &mut observed, (months, None), &mut evidence)
                    .await
            } else {
                Ok(())
            };
            let partial = LastObservation {
                state: observed.state,
                sources: observed.sources,
            }
            .output(&evidence, false);
            if let Err(error) = price_interruption(ctx, self.session.clock(), priced) {
                return Err(Failure::new(*error, partial, WriteDispatch::NotSent));
            }
            return partial.ok_or_else(|| {
                not_sent(*error(PUT, "", "renewal state became untrusted", &evidence))
            });
        }
        let terms = self
            .renewal_terms(ctx, &input, enabled, months, &mut observed, &mut evidence)
            .await;
        let last = LastObservation {
            state: observed.state,
            sources: observed.sources,
        };
        let channel = match terms {
            Ok(channel) => channel,
            Err(error) => {
                return Err(Failure::new(
                    *error,
                    last.output(&evidence, false),
                    WriteDispatch::NotSent,
                ));
            }
        };
        let account = match billing_resources::account_with_sources(
            &self.session,
            ctx,
            &last.sources,
            &mut evidence,
        )
        .await
        {
            Ok(account) => account,
            Err(error) => {
                return Err(Failure::new(
                    *error,
                    last.output(&evidence, false),
                    WriteDispatch::NotSent,
                ));
            }
        };
        let sent = billing_resources::put_with_sources(
            &self.session,
            ctx,
            PUT,
            &account,
            Setting {
                product: PRODUCT,
                artifact_type: ARTIFACT,
                artifact_id: &input.project_id,
                channel,
                auto_renew_info: AutoRenewInfo {
                    is_enable: enabled,
                    period: 43200 * months,
                },
            },
            &last.sources,
            &mut evidence,
        )
        .await;
        self.settle_renewal(
            ctx,
            (&region, &input.project_id),
            (enabled, months),
            sent,
            last,
            &mut evidence,
        )
        .await
    }

    async fn renewal_terms(
        &self,
        ctx: &RequestContext,
        input: &PutProjectAutoRenewInput,
        enabled: bool,
        months: i64,
        observed: &mut Observation,
        evidence: &mut Evidence,
    ) -> Result<i64, Box<Error>> {
        let refused = |message| invalid_input(&format!("{PUT}: {message}"));
        let invalid = |message| error(PUT, "", message, evidence);
        if observed.state.renew_type == "NON-RENEWABLE" {
            return Err(refused("resource is non-renewable"));
        }
        if observed.state.enabled.is_none() {
            return Err(invalid("unknown resource renewal state"));
        }
        let channel = observed
            .resource
            .channel
            .filter(|_| !observed.resource.billing_type.is_empty())
            .ok_or_else(|| invalid("billing eligibility fields are missing"))?;
        match observed.resource.billing_type.as_str() {
            "PREPAID" => {}
            "POSTPAID" => return Err(refused("resource is not prepaid")),
            _ => return Err(invalid("unknown resource billing type")),
        }
        if observed.resource.is_renewing == Some(true) {
            return Err(refused("renewal is in progress"));
        }
        if !enabled {
            return Ok(channel);
        }
        if !supported_period(months) {
            return Err(refused("unsupported renewal period"));
        }
        if !present(&observed.project, "status") {
            return Err(invalid("project status is missing"));
        }
        if observed.project.project.status != 1 {
            return Err(invalid("project active status is unknown"));
        }
        if observed.state.end_time <= self.session.clock().utc_now() {
            return Err(refused("project has no active future term"));
        }
        self.price_renewal(ctx, observed, (months, Some(input.max_price)), evidence)
            .await?;
        let quote = observed
            .state
            .quoted_renewal_charge
            .ok_or_else(|| error(PUT, "", "renewal estimate is missing", evidence))?;
        let (quote, max_price) =
            decide_with_sources(evidence, &observed.sources, |_| (quote, input.max_price))?;
        if quote > max_price {
            return Err(Box::new(Error::new(ErrorClass::PriceAboveMax).with_detail(RecoveryAdvice::new(
                "greennode: quoted price is above MaxPrice: storage.PutProjectAutoRenew: renewal estimate exceeds MaxPrice",
            ))));
        }
        Ok(channel)
    }

    async fn settle_renewal(
        &self,
        ctx: &RequestContext,
        identity: (&ResolvedRegion, &str),
        target: (bool, i64),
        sent: Result<SourceSet, Failure<()>>,
        mut last: LastObservation,
        evidence: &mut Evidence,
    ) -> Result<PutProjectAutoRenewOutput, Failure<PutProjectAutoRenewOutput>> {
        let mut sources = last.sources.clone();
        let send_error = match sent {
            Ok(acknowledgement) => {
                sources.extend(&acknowledgement);
                None
            }
            Err(failure) => {
                let (error, _, dispatch) = failure.into_parts();
                if dispatch == WriteDispatch::NotSent
                    || error
                        .api_error()
                        .and_then(|api| api.observed_response_status())
                        .is_some_and(|status| (400..500).contains(&status))
                {
                    return Err(Failure::new(error, last.output(evidence, false), dispatch));
                }
                match billing_resources::renewal_rejection(&error) {
                    Ok(Some(RenewalRejection::WithSource(acknowledgement))) => {
                        sources.extend(acknowledgement)
                    }
                    Ok(Some(RenewalRejection::WithoutSource)) => {
                        return Err(unsettled(
                            PUT,
                            error,
                            last.output(evidence, false),
                            RECOVERY,
                            evidence,
                        ));
                    }
                    Ok(None) => {}
                    Err(crate::error::terminal::Refused)
                        if error
                            .internal_detail::<crate::wire::product::operation::RefusedGuard>()
                            .is_some()
                            || error.is_credential_exhaustion() =>
                    {
                        return Err(unsettled(
                            PUT,
                            error.into_terminal(),
                            last.output(evidence, false),
                            RECOVERY,
                            evidence,
                        ));
                    }
                    Err(crate::error::terminal::Refused) => {}
                }
                Some(if error.receipt_refused() {
                    error.into_terminal()
                } else {
                    error
                })
            }
        };
        let timeout = if send_error.is_some() {
            RECONCILE_TIMEOUT
        } else {
            CONFIRM_TIMEOUT
        };
        let confirm = ProjectPoll::new(ctx, self.session.clock(), WAIT, PUT, timeout);
        let (enabled, months) = target;
        let prices = last.state.clone();
        let price_proof = last.sources.clone();
        let settled: Result<bool, Box<Error>> = async {
            let mut next = sources.clone();
            guarded_poll!(evidence, {
                confirm.result(evidence, Ok(()))?;
                let step = self
                    .observe_renewal(&confirm.context, PUT, identity, &next, evidence)
                    .await;
                next = sources.clone();
                match confirm.result(evidence, step) {
                    Ok(mut observed) => {
                        next.extend(&observed.sources);
                        observed.state.copy_prices(&prices);
                        if prices.monthly_price.is_some() {
                            observed.sources.extend(&price_proof);
                        }
                        let reached = decide_with_sources(evidence, &next, |_| {
                            observed.state.is_target(enabled, months)
                        })?;
                        last = LastObservation {
                            state: observed.state,
                            sources: observed.sources,
                        };
                        if send_error.is_some() || reached {
                            return Ok(reached);
                        }
                    }
                    Err(error) => match error.receipt_detail::<RenewalContinuation>() {
                        Ok(Some(continuation)) if send_error.is_none() => {
                            next.extend(&continuation.0)
                        }
                        Ok(_) => return Err(error),
                        Err(crate::error::terminal::Refused) => {
                            return Err(Box::new((*error).into_terminal()));
                        }
                    },
                }
                confirm.pause(evidence).await?;
            })
        }
        .await;
        match (send_error, settled) {
            (None, Ok(true)) => last.output(evidence, true).ok_or_else(|| {
                unsettled(
                    PUT,
                    *error(PUT, "", "renewal state became untrusted", evidence),
                    None,
                    RECOVERY,
                    evidence,
                )
            }),
            (Some(error), Ok(false)) => match billing_resources::renewal_rejection(&error) {
                Ok(Some(_)) => Err(Failure::new(
                    error,
                    last.output(evidence, false),
                    WriteDispatch::MayHaveBeenSent,
                )),
                Ok(None) => Err(unsettled(
                    PUT,
                    error,
                    last.output(evidence, false),
                    RECOVERY,
                    evidence,
                )),
                Err(crate::error::terminal::Refused) => Err(unsettled(
                    PUT,
                    error.into_terminal(),
                    last.output(evidence, false),
                    RECOVERY,
                    evidence,
                )),
            },
            (send_error, settled) => {
                let cause = match (send_error, settled) {
                    (Some(error), Err(confirm)) => join_causes(error, *confirm),
                    (Some(error), Ok(_)) => error,
                    (None, Err(error)) => *error,
                    (None, Ok(_)) => *error(PUT, "", CONFIRM_TIMEOUT, evidence),
                };
                Err(unsettled(
                    PUT,
                    cause,
                    last.output(evidence, false),
                    RECOVERY,
                    evidence,
                ))
            }
        }
    }
}
