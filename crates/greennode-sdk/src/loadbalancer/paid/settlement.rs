use super::*;
use crate::wire::product::guard::{AcknowledgedId, guarded_poll};

pub(super) fn decode_quote_price(
    body: &[u8],
    status: u16,
    clean_reflection: bool,
    read: &Read,
    evidence: &Evidence,
) -> Result<f64, Box<Error>> {
    let text = go_json(body);
    let _raw = serde_json::from_str::<&serde_json::value::RawValue>(&text).map_err(|_| {
        Box::new(api(
            read.id,
            None,
            "",
            "response failed to decode; body withheld",
            evidence,
        ))
    })?;
    if body.len() > (1 << 20)
        || crate::wire::strict_json::validate(text.as_bytes(), &[], text.len()).is_err()
        || !clean_reflection
    {
        return Err(crate::quote::request::invalid(read.id, status));
    }
    let result = Envelope::parse(&text, read, evidence)?;
    let raw = result.canonical_raw(read, evidence, "optimumPrice")?;
    if raw == "null" {
        return Err(Box::new(api(
            read.id,
            None,
            "",
            "quote response had no price",
            evidence,
        )));
    }
    raw.parse::<f64>()
        .ok()
        .filter(|price| price.is_finite() && !price_reflects(*price, evidence))
        .ok_or_else(|| read.decode_error(evidence, DecodeError::InvalidShape))
}

impl Client {
    pub(super) async fn read_state(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
        package_requirement: PackageRequirement,
    ) -> Result<Guarded<LoadBalancer>, Box<Error>> {
        self.read_guard(
            ctx,
            super::super::wire::GuardRead(&GET),
            &[("LoadBalancerID", id)],
            &[],
            sources,
            evidence,
            |text, evidence| {
                let envelope = Envelope::parse(text, &GET, evidence)?;
                let body = envelope.canonical_raw(&GET, evidence, "data")?;
                let ZonedLoadBalancer(row) = super::super::guard::parse(
                    &GET,
                    body,
                    &super::super::guard::LOAD_BALANCER,
                    evidence,
                )?;
                let require_package = match package_requirement {
                    PackageRequirement::Required => true,
                    PackageRequirement::UnlessFailed => row.progress_status != "ERROR",
                    PackageRequirement::Optional => false,
                };
                if row.uuid != id
                    || row.progress_status.is_empty()
                    || (require_package && row.package_id.is_empty())
                {
                    return Err(GET.decode_error(evidence, DecodeError::InvalidShape));
                }
                if evidence.text_reflects(&row.uuid)
                    || evidence.text_reflects(&row.progress_status)
                    || (require_package && evidence.text_reflects(&row.package_id))
                {
                    return Err(GET.decode_error(evidence, DecodeError::ReflectedCredential));
                }
                Ok(row)
            },
        )
        .await
    }

    pub(super) async fn settle(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
        target: Target<'_>,
        id: &str,
        mut last: LoadBalancer,
        acknowledgement: Option<&AcknowledgedId>,
    ) -> (LoadBalancer, Option<Error>) {
        let clock = self.session.clock();
        let (minutes, wanted, warning) = target.settlement();
        let wait =
            ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(minutes * 60));
        let op = target.operation();
        let package_requirement = match target {
            Target::Create => PackageRequirement::Optional,
            Target::Resize(_) => PackageRequirement::UnlessFailed,
        };
        let why = format!("vngcloud: write outcome not confirmed: {op}: load balancer {id}");
        let ack_sources = acknowledgement.map_or_else(SourceSet::default, AcknowledgedId::sources);
        let mut continuation = SourceSet::default();
        let error = guarded_poll!(evidence, {
            if let Some(end) = wait.check(clock) {
                let msg = format!("{why} did not reach {wanted} within {minutes}m0s; {warning}");
                break outcome(ErrorClass::NotSettled, &msg, evidence).with_cause(Error::from(end));
            }
            let recheck = |evidence: &Evidence| {
                acknowledgement.map_or(Ok(()), |receipt| receipt.recheck(evidence).map(drop))
            };
            if let Err(error) = recheck(evidence) {
                break outcome(
                    ErrorClass::NotSettled,
                    &format!("{why}; {warning}"),
                    evidence,
                )
                .with_cause(*error);
            }
            let mut sources = ack_sources.clone();
            sources.extend(&continuation);
            let read = self
                .read_state(&wait, id, &sources, evidence, package_requirement)
                .await;
            match recheck(evidence).and(read).and_then(|row| {
                let row_sources = row.sources()?.clone();
                Ok((row.into_checked(evidence)?, row_sources))
            }) {
                Ok((row, row_sources)) => {
                    last = row;
                    if wait.check(clock).is_none() {
                        let mut decision = ack_sources.clone();
                        decision.extend(&row_sources);
                        if last.progress_status == "ERROR" {
                            if let Err(refusal) = decide_with_sources(evidence, &decision, |_| ()) {
                                break outcome(
                                    ErrorClass::NotSettled,
                                    &format!("{why}; {warning}"),
                                    evidence,
                                )
                                .with_cause(*refusal);
                            }
                            break outcome(
                                ErrorClass::Failed,
                                &format!(
                                    "vngcloud: write failed: {op}: load balancer {id} is ERROR"
                                ),
                                evidence,
                            );
                        }
                        if last.progress_status == "CREATED" && target.matches(&last) {
                            if let Err(refusal) = decide_with_sources(evidence, &decision, |_| ()) {
                                break outcome(
                                    ErrorClass::NotSettled,
                                    &format!("{why}; {warning}"),
                                    evidence,
                                )
                                .with_cause(*refusal);
                            }
                            return (last, None);
                        }
                    }
                    continuation = row_sources;
                }
                Err(error) => {
                    let absence = if matches!(target, Target::Create) {
                        match error.absence_sources(GET.absence(), &[id]) {
                            Ok(absence) => absence,
                            Err(refusal) => {
                                break outcome(
                                    ErrorClass::NotSettled,
                                    &format!("{why}; {warning}"),
                                    evidence,
                                )
                                .with_cause(*refusal.into_error(*error));
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(absence) = absence {
                        let mut decision = ack_sources.clone();
                        decision.extend(&absence);
                        match decide_with_sources(evidence, &decision, |_| ()) {
                            Ok(()) => continuation = absence,
                            Err(refusal) => {
                                break outcome(
                                    ErrorClass::NotSettled,
                                    &format!("{why}; {warning}"),
                                    evidence,
                                )
                                .with_cause(*refusal);
                            }
                        }
                    } else {
                        break outcome(
                            ErrorClass::NotSettled,
                            &format!("{why}; {warning}"),
                            evidence,
                        )
                        .with_cause(*error);
                    }
                }
            }
            wait.child_with_deadline(clock.monotonic_now() + POLL)
                .wait(clock)
                .await;
        });
        (last, Some(error))
    }
}
