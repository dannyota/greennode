use std::time::Duration;

use super::super::{
    status::{DetailRead, decode_quota, read_synthetic_detail},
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
        let result = async {
            if let Some(lock) = &attempt.target_lock {
                lock.resume_monitor(&attempt.evidence)
                    .map_err(|error| *error)?;
            }
            let mut goal = attempt
                .goal_sources
                .sources(&attempt.evidence)
                .map_err(|error| *error)?;
            let order = attempt
                .order_sources
                .sources(&attempt.evidence)
                .map_err(|error| *error)?;
            goal.extend(&order);
            let mut poll = attempt
                .poll_sources
                .sources(&attempt.evidence)
                .map_err(|error| *error)?;
            if bound.is_zero() {
                return self.observe_attempt(ctx, attempt, (&goal, &mut poll)).await;
            }
            let mut wait = Wait::new(ctx, self.session.clock(), POLL, bound);
            crate::wire::product::guard::guarded_poll!(attempt.evidence, {
                let turn = match wait.next().await {
                    Ok(turn) => turn,
                    Err(error) => break Err(error),
                };
                let outcome = self
                    .observe_attempt(turn, attempt, (&goal, &mut poll))
                    .await;
                match finish_observation(wait.check(), outcome) {
                    Ok(None) => (),
                    other => break other,
                }
            })
        }
        .await;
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
            Ok(None) => Err(unsettled(op, None)),
            Err(error) => Err(unsettled(op, Some(error))),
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
        (goal_sources, poll_sources): (&SourceSet, &mut SourceSet),
    ) -> Result<Option<Quota>, Error> {
        let kind = attempt.kind;
        let strict_absence = matches!(attempt.goal, Goal::Delete { .. })
            || (kind == Kind::Synthetic && matches!(attempt.goal, Goal::SyntheticCreate { .. }));
        let detail = |snapshot: &Snapshot| match &attempt.goal {
            Goal::RenewSetting { .. } => true,
            goal => goal.synthetic_candidate(snapshot),
        };
        let eligibility = |credentials: &crate::wire::product::evidence::SentCredentials,
                           uses_id| {
            self.quota_ledger
                .check_observation(kind, credentials, uses_id)
        };
        let dispatched = |credentials: &crate::wire::product::evidence::SentCredentials| {
            self.quota_ledger.observe(kind, credentials);
        };
        let observe = CredentialObserver {
            eligibility: &eligibility,
            dispatched: &dispatched,
        };
        let mut sources = goal_sources.clone();
        if let Some(lock) = &attempt.target_lock {
            sources.extend(&lock.sources().map_err(|error| *error)?);
        }
        sources.extend(poll_sources);
        let observed = self
            .observe_quota_matching(
                ctx,
                kind,
                attempt.op,
                &mut attempt.evidence,
                detail,
                (
                    strict_absence,
                    Some(observe),
                    &sources,
                    attempt.target_lock.as_deref(),
                ),
            )
            .await;
        if let Some(retained) = self.quota_ledger.get(kind)? {
            attempt.merge_retained(&retained);
        }
        let (observed, current) = observed?;
        let mut confirmation = goal_sources.clone();
        confirmation.extend(&current);
        attempt.poll_sources = current.clone().into_cached().map_err(|error| *error)?;
        self.quota_ledger.retain_poll_sources(attempt)?;
        *poll_sources = current;
        decide_with_sources(&attempt.evidence, &confirmation, |_| {
            if !attempt.evidence.can_retain_partial() {
                return Err(without_quota_evidence(Error::new(ErrorClass::Api)));
            }
            match (observed, &attempt.goal) {
                (Observation::Absent(_), Goal::Delete { before }) => Ok(Some(before.quota.clone())),
                (Observation::Present(fresh), goal) if ready(goal, &fresh) => {
                    if let Goal::RenewSetting { before, .. } = goal {
                        Ok(Some(before.quota.clone()))
                    } else {
                        Ok(Some(fresh.quota))
                    }
                }
                _ => Ok(None),
            }
        })
        .map_err(|error| *error)?
    }

    pub(super) async fn observe_quota_sources(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        op: &'static str,
        evidence: &mut Evidence,
        (detail, strict_absence, sources): (bool, bool, &mut SourceSet),
    ) -> Result<(Observation, SourceSet), Error> {
        self.observe_quota_sources_locked(
            ctx,
            kind,
            op,
            evidence,
            (detail, strict_absence, sources, None),
        )
        .await
    }

    pub(super) async fn observe_quota_sources_locked(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        op: &'static str,
        evidence: &mut Evidence,
        (detail, strict_absence, sources, target_lock): (
            bool,
            bool,
            &mut SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<(Observation, SourceSet), Error> {
        let (observation, current) = self
            .observe_quota_matching(
                ctx,
                kind,
                op,
                evidence,
                |_| detail,
                (strict_absence, None, sources, target_lock),
            )
            .await?;
        sources.extend(&current);
        Ok((observation, current))
    }

    async fn observe_quota_matching(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        op: &'static str,
        evidence: &mut Evidence,
        detail: impl FnOnce(&Snapshot) -> bool,
        (strict_absence, observe, upstream, target_lock): (
            bool,
            Option<CredentialObserver<'_>>,
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<(Observation, SourceSet), Error> {
        let mut reader = Reader::new(self, ctx, op);
        reader.observe = observe;
        reader.target_lock = target_lock;
        reader.upstream = upstream.clone();
        reader.read.family = Family::Quota {
            no_redirect: (strict_absence && kind == Kind::Synthetic)
                || matches!(
                    op,
                    "monitor.DeleteSyntheticQuota" | "monitor.DeleteNotificationQuota"
                ),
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
                    let proof = match error.absence_sources(target, &[]) {
                        Ok(Some(proof)) => proof,
                        Ok(None) => return Err(error),
                        Err(refusal) => return Err(*refusal.into_error(error)),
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
                snapshot.details = Some(
                    read_synthetic_detail(&quota, &mut reader, DetailRead::Source)
                        .await?
                        .into(),
                );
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

fn finish_observation(
    checked: Result<(), Error>,
    outcome: Result<Option<Quota>, Error>,
) -> Result<Option<Quota>, Error> {
    match (checked, outcome) {
        (Err(error), Err(cause)) => Err(error.with_cause(cause)),
        (Err(error), _) => Err(error),
        (Ok(()), outcome) => outcome,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_read_failure_keeps_deadline_and_screened_peer_cause() {
        let read = Error::from_api(crate::ApiError::new(
            "monitor.DeleteNotificationQuota",
            Some(403),
            crate::error::SafeText::new("Forbidden", &[]),
            crate::error::SafeText::new("fixture-sensitive-peer-message", &[]),
            false,
        ));
        let error = finish_observation(Err(Error::new(ErrorClass::DeadlineExceeded)), Err(read))
            .unwrap_err();
        let error = unsettled("monitor.DeleteNotificationQuota", Some(error))
            .screen_public(&|text| text.contains("fixture-sensitive-peer-message"));
        assert!(error.has_class(ErrorClass::NotSettled));
        assert!(error.has_class(ErrorClass::DeadlineExceeded));
        assert!(error.has_class(ErrorClass::PermissionDenied));
        assert_eq!(
            error.detail::<String>().map(String::as_str),
            Some(
                "monitor.DeleteNotificationQuota: quota attempt remains unresolved; reconcile reads and inspect billing before another write"
            )
        );
        assert!(
            error
                .api_error()
                .is_some_and(|api| api.message().is_empty())
        );
        assert!(!error.to_string().contains("fixture-sensitive-peer-message"));
    }
}
