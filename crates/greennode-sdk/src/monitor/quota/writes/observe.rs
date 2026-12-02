use std::time::Duration;

use super::super::{
    status::{decode_quota, read_synthetic_detail},
    wire::Reader,
};
use super::state::{
    Attempt, Goal, Kind, Observation, OrderReference, POLL, Snapshot, field, unsettled,
    without_quota_evidence,
};
use crate::model::wire::WireField;
use crate::monitor::settlement::Wait;
use crate::monitor::wire::{CredentialObserver, Family};
use crate::monitor::{Client, Quota};
use crate::wire::product::{
    absence::AbsenceRoute,
    evidence::Evidence,
    guard::{SourceSet, decide_with_sources},
};
use crate::{Error, ErrorClass, RequestContext};

impl Client {
    pub(super) async fn reconcile_quota(
        &self,
        ctx: &RequestContext,
        attempt: &mut Attempt,
        op: &'static str,
        bound: Duration,
    ) -> Result<Option<Quota>, Error> {
        let result = if bound.is_zero() {
            self.observe_attempt(ctx, attempt).await
        } else {
            let mut wait = Wait::new(ctx, self.session.clock(), POLL, bound);
            crate::wire::product::guard::guarded_poll!(attempt.evidence, {
                let turn = match wait.next().await {
                    Ok(turn) => turn,
                    Err(error) => break Err(error),
                };
                let outcome = self.observe_attempt(turn, attempt).await;
                if let Err(error) = wait.check() {
                    break Err(error);
                }
                match outcome {
                    Ok(None) => (),
                    other => break other,
                }
            })
        };
        if crate::wire::product::exit::admission_exhausted() {
            if let Some(mut retained) = self.quota_ledger.get(attempt.kind)? {
                retained.order_id = OrderReference::Missing;
                self.quota_ledger.put(&retained)?;
                *attempt = retained;
            }
            return Err(unsettled(op, result.err()));
        }
        let outcome = match result {
            Ok(Some(quota)) => {
                self.quota_ledger.clear(attempt.kind)?;
                Ok(attempt.evidence.can_retain_partial().then_some(quota))
            }
            Ok(None) => {
                self.quota_ledger.put(attempt)?;
                Err(unsettled(op, None))
            }
            Err(error) => {
                self.quota_ledger.put(attempt)?;
                Err(unsettled(op, Some(error)))
            }
        };
        outcome.map_err(|error| {
            if attempt.evidence.can_retain_partial() {
                error
            } else {
                without_quota_evidence(error)
            }
        })
    }

    async fn observe_attempt(
        &self,
        ctx: &RequestContext,
        attempt: &mut Attempt,
    ) -> Result<Option<Quota>, Error> {
        let kind = attempt.kind;
        let strict_absence = kind == Kind::Synthetic
            && matches!(
                attempt.goal,
                Goal::Delete { .. } | Goal::SyntheticCreate { .. }
            );
        let detail = |snapshot: &Snapshot| match &attempt.goal {
            Goal::RenewSetting { .. } => true,
            goal => goal.synthetic_candidate(snapshot),
        };
        let observe = |credentials: &crate::wire::product::evidence::SentCredentials, uses_id| {
            self.quota_ledger.observe(kind, credentials, uses_id)
        };
        let sources = attempt.poll_sources.clone();
        let observed = self
            .observe_quota_matching(
                ctx,
                kind,
                attempt.op,
                &mut attempt.evidence,
                detail,
                (strict_absence, Some(&observe), &sources),
            )
            .await;
        if let Some(retained) = self.quota_ledger.get(kind)? {
            attempt.merge_retained(&retained);
        }
        let (observed, current) = observed?;
        attempt.poll_sources = current;
        let Observation::Present(fresh) = observed else {
            if let Goal::Delete { before } = &attempt.goal {
                return Ok(Some(before.quota.clone()));
            }
            return Ok(None);
        };
        if !attempt.evidence.can_retain_partial() {
            return Err(without_quota_evidence(Error::new(ErrorClass::Api)));
        }
        if !ready(&attempt.goal, &fresh) {
            return Ok(None);
        }
        if let Goal::RenewSetting { before, .. } = &attempt.goal {
            return Ok(Some(before.quota.clone()));
        }
        Ok(Some(fresh.quota))
    }

    pub(super) async fn observe_quota_sources(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        op: &'static str,
        evidence: &mut Evidence,
        (detail, strict_absence, sources): (bool, bool, &mut SourceSet),
    ) -> Result<Observation, Error> {
        let (observation, current) = self
            .observe_quota_matching(
                ctx,
                kind,
                op,
                evidence,
                |_| detail,
                (strict_absence, None, sources),
            )
            .await?;
        sources.extend(&current);
        Ok(observation)
    }

    async fn observe_quota_matching(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        op: &'static str,
        evidence: &mut Evidence,
        detail: impl FnOnce(&Snapshot) -> bool,
        (strict_absence, observe, upstream): (bool, Option<CredentialObserver<'_>>, &SourceSet),
    ) -> Result<(Observation, SourceSet), Error> {
        let mut reader = Reader::new(self, ctx, op);
        reader.observe = observe;
        reader.sources = Some(upstream.clone());
        reader.read.family = Family::Quota {
            no_redirect: strict_absence && kind == Kind::Synthetic,
        };
        reader.evidence = std::mem::replace(evidence, Evidence::for_write());
        let result = async {
            let expected = strict_absence.then(|| kind.absent());
            let response = reader
                .source_or_absence(kind.current(), &[], expected, decode_quota)
                .await;
            let (quota, current) = match response {
                Ok(bound) => bound,
                Err(error) => {
                    let target = AbsenceRoute::global(op, "GET", kind.current());
                    let Some(proof) = error.absence_sources(target, &[]) else {
                        return Err(error);
                    };
                    return decide_with_sources(&reader.evidence, &proof, |_| {
                        Observation::Absent(error)
                    })
                    .map(|absence| (absence, proof))
                    .map_err(|error| *error);
                }
            };
            reader.sources = Some(current);
            let mut snapshot = Snapshot {
                quota: quota.to_model(),
                details: None,
            };
            snapshot.screen_decisions(&reader)?;
            if kind == Kind::Synthetic && detail(&snapshot) {
                snapshot.details = Some(read_synthetic_detail(&quota, &mut reader).await?.into());
                snapshot.screen_decisions(&reader)?;
            }
            let current = reader.sources.take().unwrap_or_default();
            decide_with_sources(&reader.evidence, &current, |_| {
                Observation::Present(snapshot)
            })
            .map(|present| (present, current))
            .map_err(|error| *error)
        }
        .await;
        *evidence = reader.evidence;
        result
    }
}

fn ready(goal: &Goal, fresh: &Snapshot) -> bool {
    match goal {
        Goal::Notification { package } => {
            fresh.package() == package && fresh.quota_status() == "ACTIVE"
        }
        Goal::RenewSetting { before, enabled } => {
            fresh.id() == before.id()
                && fresh.package() == before.package()
                && field(fresh.quota.auto_renew) == Some(*enabled)
                && field(fresh.quota.auto_renew_period) == Some(i64::from(*enabled))
        }
        Goal::Delete { .. } => false,
        goal => goal.synthetic_candidate(fresh) && goal.synthetic_terms_match(fresh),
    }
}

impl Snapshot {
    fn screen_decisions(&mut self, reader: &Reader<'_>) -> Result<(), Error> {
        let evidence = &reader.evidence;
        if evidence.id_reflects(self.id()) || evidence.id_reflects(self.package()) {
            return Err(reader.invalid());
        }
        let quota = &mut self.quota;
        for time in [
            &mut quota.start_time,
            &mut quota.end_time,
            &mut quota.created_at,
            &mut quota.updated_at,
        ] {
            if let crate::monitor::ResponseField::Value(time) = time
                && !time.redact(evidence)
            {
                return Err(reader.invalid());
            }
        }
        if !quota.status.redact(evidence)
            || !quota.auto_renew.redact(evidence)
            || !quota.poc.redact(evidence)
            || !quota.auto_renew_period.redact(evidence)
        {
            return Err(reader.invalid());
        }
        Ok(())
    }
}
