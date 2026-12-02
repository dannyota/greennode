use std::{
    collections::BTreeMap,
    future::{Future, poll_fn},
    pin::pin,
    sync::Mutex,
    task::Poll,
    time::Duration,
};

use http::{Method, StatusCode};
use time::OffsetDateTime;

use super::synthetic_settlement::Action;
use crate::monitor::mutation::{Mutation, Reply, SendGuard, screen_details};
use crate::monitor::wire::{Family, Read, input_error};
use crate::monitor::{Client, ErrorDetail, Quota, QuotaTimestamp, ResponseField};
use crate::wire::product::{evidence::Evidence, guard::SourceSet};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};

use super::super::Screen;
use super::super::notification::NotificationKind;
use super::super::status::Detail;

pub(super) const NOTIFICATION_REDIRECT: &str =
    "https://vmonitor.console.vngcloud.vn/quota-usages/notification";
mod order;
pub(super) use order::{OrderReference, decode_order, order_display};

pub(super) const POLL: Duration = Duration::from_secs(2);
pub(super) const ORDER_BOUND: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Kind {
    Email,
    Sms,
    Synthetic,
}
impl From<NotificationKind> for Kind {
    fn from(kind: NotificationKind) -> Self {
        match kind {
            NotificationKind::Email => Self::Email,
            NotificationKind::Sms => Self::Sms,
        }
    }
}
impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Sms => "sms",
            Self::Synthetic => "synthetic",
        }
    }
    pub(super) fn current(self) -> &'static str {
        match self {
            Self::Email => "billing-api/v1/email/quota",
            Self::Sms => "billing-api/v1/sms/quota",
            Self::Synthetic => "billing-api/v1/synthetic/quota",
        }
    }
    pub(super) fn price(self) -> &'static str {
        match self {
            Self::Email => "billing-api/v2/email/prices/created-price",
            Self::Sms => "billing-api/v2/sms/prices/created-price",
            Self::Synthetic => "billing-api/v2/synthetic/prices/created-price",
        }
    }
    pub(super) fn renewal(self) -> &'static str {
        match self {
            Self::Email => "billing-api/v1/email/quota/{}/update-auto-renew",
            Self::Sms => "billing-api/v1/sms/quota/{}/update-auto-renew",
            Self::Synthetic => "billing-api/v1/synthetic/quota/{}/update-auto-renew",
        }
    }
    pub(super) fn absent(self) -> &'static str {
        match self {
            Self::Email => "Not found email quota",
            Self::Sms => "Not found sms quota",
            Self::Synthetic => "Not found synthetic quota",
        }
    }
    pub(super) fn packages(self) -> &'static str {
        match self {
            Self::Email => "billing-api/v1/email/packages",
            Self::Sms => "billing-api/v1/sms/packages",
            Self::Synthetic => "billing-api/v1/synthetic/packages",
        }
    }
}

#[derive(Default)]
pub(in crate::monitor) struct QuotaLedger {
    gate: tokio::sync::Mutex<()>,
    pending: Mutex<BTreeMap<Kind, Attempt>>,
}
impl QuotaLedger {
    pub(super) async fn acquire<'a>(
        &'a self,
        ctx: &RequestContext,
        clock: &dyn crate::Clock,
    ) -> Result<tokio::sync::MutexGuard<'a, ()>, Error> {
        if let Some(end) = ctx.check(clock) {
            return Err(end.into());
        }
        let mut stopped = pin!(ctx.wait(clock));
        let mut acquired = pin!(self.gate.lock());
        let guard = poll_fn(|cx| {
            if let Poll::Ready(end) = stopped.as_mut().poll(cx) {
                return Poll::Ready(Err(Error::from(end)));
            }
            acquired.as_mut().poll(cx).map(Ok)
        })
        .await?;
        if let Some(end) = ctx.check(clock) {
            return Err(end.into());
        }
        Ok(guard)
    }
    pub(super) fn get(&self, kind: Kind) -> Result<Option<Attempt>, Error> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?;
        Ok(pending.get(&kind).map(Attempt::copy))
    }
    pub(super) fn put(&self, attempt: &Attempt) -> Result<(), Error> {
        self.pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?
            .insert(attempt.kind, attempt.copy());
        Ok(())
    }
    pub(super) fn observe(
        &self,
        kind: Kind,
        credentials: &crate::wire::product::evidence::SentCredentials,
        uses_id: bool,
    ) -> Result<(), Error> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?;
        if let Some(attempt) = pending.get_mut(&kind) {
            attempt.retain_credentials(&credentials.detached());
            if uses_id && !attempt.evidence.can_retain_partial() {
                return Err(without_quota_evidence(Error::new(ErrorClass::Api)));
            }
        }
        Ok(())
    }

    pub(super) fn clear(&self, kind: Kind) -> Result<(), Error> {
        self.pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?
            .remove(&kind);
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) quota: Quota,
    pub(super) details: Option<Details>,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Details {
    pub(super) class_id: String,
    pub(super) api: i64,
    pub(super) location: i64,
    pub(super) price: Option<f64>,
}
impl From<Detail> for Details {
    fn from(detail: Detail) -> Self {
        Self {
            class_id: detail.class_id,
            api: detail.api,
            location: detail.location,
            price: detail.price,
        }
    }
}
impl Snapshot {
    pub(super) fn id(&self) -> &str {
        &self.quota.id
    }
    pub(super) fn package(&self) -> &str {
        &self.quota.package_id
    }
    pub(super) fn quota_status(&self) -> &str {
        &self.quota.status
    }
    pub(super) fn end(&self) -> Option<OffsetDateTime> {
        field(self.quota.end_time).map(|value| value.0)
    }
    pub(super) fn start(&self) -> Option<OffsetDateTime> {
        field(self.quota.start_time).map(|value| value.0)
    }
    pub(super) fn same_order_terms(&self, other: &Self) -> bool {
        self.same_quota_terms(other) && self.details == other.details
    }

    pub(super) fn same_lifecycle_terms(&self, other: &Self) -> bool {
        let quantity = |snapshot: &Self| snapshot.details.as_ref().map(|detail| detail.api);
        self.same_quota_terms(other) && quantity(self) == quantity(other)
    }

    fn same_quota_terms(&self, other: &Self) -> bool {
        let x = &self.quota;
        let y = &other.quota;
        x.id == y.id
            && x.package_id == y.package_id
            && x.status == y.status
            && x.end_time == y.end_time
            && x.auto_renew == y.auto_renew
            && x.auto_renew_period == y.auto_renew_period
            && x.poc == y.poc
    }
}
pub(super) fn field<T: Copy>(value: ResponseField<T>) -> Option<T> {
    match value {
        ResponseField::Value(value) => Some(value),
        ResponseField::Redacted => None,
    }
}

#[derive(Clone)]
pub(super) enum Goal {
    Notification {
        package: String,
    },
    RenewSetting {
        before: Snapshot,
        enabled: bool,
    },
    Delete {
        before: Snapshot,
    },
    SyntheticCreate {
        class_id: String,
        package: String,
        quantity: i64,
        location: i64,
        sent_at: QuotaTimestamp,
    },
    SyntheticChange {
        before: Snapshot,
        action: Action,
    },
}
impl Goal {
    pub(super) fn id(&self) -> &str {
        self.before().map_or("", Snapshot::id)
    }
    pub(super) fn before(&self) -> Option<&Snapshot> {
        match self {
            Self::RenewSetting { before, .. }
            | Self::Delete { before }
            | Self::SyntheticChange { before, .. } => Some(before),
            _ => None,
        }
    }
    pub(super) fn bound(&self) -> Duration {
        match self {
            Self::Notification { .. } => Duration::ZERO,
            Self::RenewSetting { .. } => Duration::from_secs(30),
            Self::Delete { .. } => Duration::from_secs(60),
            Self::SyntheticCreate { .. } | Self::SyntheticChange { .. } => ORDER_BOUND,
        }
    }
}
pub(super) struct Attempt {
    pub(super) op: &'static str,
    pub(super) kind: Kind,
    pub(super) goal: Goal,
    pub(super) order_id: OrderReference,
    pub(super) payment_pending: bool,
    pub(super) observed_status: u16,
    pub(super) sources: SourceSet,
    pub(super) poll_sources: SourceSet,
    pub(super) evidence: Evidence,
}
impl Attempt {
    pub(super) fn new(op: &'static str, kind: Kind, goal: Goal, evidence: Evidence) -> Self {
        Self {
            op,
            kind,
            goal,
            order_id: OrderReference::Missing,
            payment_pending: false,
            observed_status: 0,
            sources: SourceSet::default(),
            poll_sources: SourceSet::default(),
            evidence,
        }
    }
    pub(super) fn sent(&self) -> &'static str {
        if self.observed_status == 0 {
            "unknown"
        } else {
            "yes"
        }
    }
    pub(super) fn order_id(&self) -> &str {
        match &self.order_id {
            OrderReference::Missing => "",
            OrderReference::Acknowledged(receipt) => {
                receipt.recheck(&self.evidence).unwrap_or("<redacted>")
            }
        }
    }

    fn retain_credentials(
        &mut self,
        credentials: &crate::wire::product::evidence::SentCredentials,
    ) {
        if self.evidence.import_retained(credentials).is_none() {
            self.evidence.mark_incomplete();
        }
        if !self.evidence.can_retain_partial() {
            self.order_id = OrderReference::Missing;
        }
    }

    pub(super) fn merge_retained(&mut self, retained: &Self) {
        self.retain_credentials(retained.evidence.credentials());
    }

    fn copy(&self) -> Self {
        Self {
            op: self.op,
            kind: self.kind,
            goal: self.goal.clone(),
            order_id: self.order_id.clone(),
            payment_pending: self.payment_pending,
            observed_status: self.observed_status,
            sources: SourceSet::default(),
            poll_sources: SourceSet::default(),
            evidence: Evidence::from_credentials(&self.evidence.credentials().detached()),
        }
    }
}

pub(super) enum SendState {
    Refused {
        error: Error,
        dispatch: WriteDispatch,
        status: u16,
    },
    Pending {
        failure: Option<Error>,
        reply: Option<Reply>,
    },
}
impl Client {
    pub(super) async fn send_quota(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        path: &[&str],
        body: Option<&serde_json::Value>,
        ids: &[&str],
        attempt: &mut Attempt,
    ) -> Result<SendState, Error> {
        let mut cancellation = PendingSend {
            ledger: &self.quota_ledger,
            attempt: attempt.copy(),
            keep_status: mutation.keep_status,
            dispatch: Default::default(),
            completed: false,
        };
        let observe = |credentials: &crate::wire::product::evidence::SentCredentials, status| {
            let mut guard = cancellation
                .dispatch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some((credentials.detached(), status));
        };
        let sorted = body.map(crate::model::sorted_value::sorted);
        let data = sorted
            .as_ref()
            .map(|value| value as &dyn crate::monitor::mutation::SerializeBody);
        let sources = std::mem::take(&mut attempt.sources);
        let sent = self
            .mutate_guarded::<()>(
                ctx,
                mutation,
                path,
                data,
                &mut attempt.evidence,
                SendGuard {
                    ids,
                    sources: Some(&sources),
                    dispatch: Some(&observe),
                    privacy: None,
                },
            )
            .await;
        cancellation.completed = true;
        match sent {
            Ok(reply) => {
                attempt.observed_status = reply.status;
                self.quota_ledger.put(attempt)?;
                Ok(SendState::Pending {
                    failure: None,
                    reply: Some(reply),
                })
            }
            Err(failure) => {
                let (error, _, dispatch) = failure.into_parts();
                let observed = error.http_status().map(|status| status.as_u16());
                let api_status = error.api_error().and_then(crate::ApiError::observed_status);
                let status = observed.or(api_status).unwrap_or_default();
                let overflow = error.is_body_too_large();
                let incomplete = !mutation.keep_status
                    && !overflow
                    && observed.is_some()
                    && api_status.is_none();
                let retained_status = (!incomplete).then_some(status);
                let error = if overflow {
                    mutation
                        .error(
                            (status != 0).then_some(status),
                            "ResponseTooLarge",
                            "quota response exceeded size limit",
                            &attempt.evidence,
                        )
                        .with_cause(error)
                } else if let Some(api) = error.api_error().filter(|_| status > 0) {
                    let read = Read {
                        id: mutation.id,
                        route: mutation.route,
                        limit: mutation.limit,
                        family: Family::Quota {
                            no_redirect: mutation.no_redirect,
                        },
                    };
                    let withheld = read.error(
                        retained_status,
                        if status < 400 || incomplete {
                            "InvalidResponse"
                        } else {
                            ""
                        },
                        "quota response withheld",
                        api.retryable(),
                        &attempt.evidence,
                    );
                    if api.message() == "quota response withheld" {
                        error
                    } else {
                        withheld.with_cause(error)
                    }
                } else {
                    error
                };
                if dispatch == WriteDispatch::NotSent || definitive_quota_refusal(retained_status) {
                    self.quota_ledger.clear(attempt.kind)?;
                    return Ok(SendState::Refused {
                        error,
                        dispatch,
                        status,
                    });
                }
                attempt.observed_status = retained_status.unwrap_or_default();
                self.quota_ledger.put(attempt)?;
                Ok(SendState::Pending {
                    failure: Some(error),
                    reply: None,
                })
            }
        }
    }
}

fn definitive_quota_refusal(status: Option<u16>) -> bool {
    status.is_some_and(|status| (400..500).contains(&status))
}

struct PendingSend<'a> {
    ledger: &'a QuotaLedger,
    attempt: Attempt,
    keep_status: bool,
    dispatch: std::sync::Mutex<
        Option<(
            crate::wire::product::evidence::SentCredentials,
            Option<StatusCode>,
        )>,
    >,
    completed: bool,
}

impl Drop for PendingSend<'_> {
    fn drop(&mut self) {
        if !self.completed
            && let Some((credentials, status)) = self.dispatch.get_mut().ok().and_then(Option::take)
        {
            let status = status
                .filter(|_| self.keep_status)
                .map(|status| status.as_u16());
            if definitive_quota_refusal(status) {
                return;
            }
            self.attempt.evidence.absorb(&credentials);
            self.attempt.observed_status = status.unwrap_or_default();
            let _ = self.ledger.put(&self.attempt);
        }
    }
}

pub(super) enum Observation {
    Absent(Error),
    Present(Snapshot),
}
impl Observation {
    pub(super) fn present(self) -> Result<Snapshot, Error> {
        match self {
            Self::Present(snapshot) => Ok(snapshot),
            Self::Absent(error) => Err(error),
        }
    }
}

pub(super) fn mutation(
    op: &'static str,
    route: &'static str,
    method: &'static Method,
    success: &'static [StatusCode],
    keep_status: bool,
) -> Mutation {
    Mutation {
        success,
        keep_status,
        limit: 1 << 20,
        ..Mutation::standard(op, route, method)
    }
}
pub(super) fn unsettled(op: &'static str, cause: Option<Error>) -> Error {
    let error=Error::new(ErrorClass::NotSettled).with_outer_detail(format!("{op}: quota attempt remains unresolved; reconcile reads and inspect billing before another write"));
    match cause {
        Some(cause) => error.with_cause(cause.with_api_operation(op)),
        None => error,
    }
}
pub(super) fn invalid(op: &str, description: &str) -> Error {
    input_error(format!("{op}: {description}: vngcloud: invalid input"))
}
pub(super) fn price_guard(
    op: &'static str,
    evidence: &Evidence,
    list: f64,
    quote: f64,
    cap: f64,
) -> Result<(), Error> {
    if !list.is_finite() || !quote.is_finite() || list < 0.0 || quote < 0.0 {
        return Err(
            mutation(op, "", &Method::POST, &[StatusCode::OK], false).invalid(200, evidence)
        );
    }
    if list > 0.0 && quote == 0.0 {
        return Err(Error::new(ErrorClass::Unpriced).with_outer_detail(format!("{op}: vngcloud: quote priced the order at 0; refusing to order an unpriced paid resource")));
    }
    let guard = list.max(quote);
    if guard > cap {
        return Err(Error::new(ErrorClass::PriceAboveMax)
            .with_outer_detail(format!("{op}: vngcloud: quoted price is above MaxPrice")));
    }
    Ok(())
}
pub(super) fn validate_cap(op: &str, cap: f64) -> Result<(), Error> {
    if !cap.is_finite() || cap < 0.0 {
        return Err(invalid(op, "MaxPrice must be finite and nonnegative"));
    }
    Ok(())
}
#[expect(
    clippy::disallowed_methods,
    reason = "Go monitor/quotas_lifecycle.go:111 compares ASCII true and false"
)]
pub(super) fn validate_profile(client: &Client, op: &'static str) -> Result<(), Error> {
    match client
        .quota_read_only
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "0" | "false" => Ok(()),
        "1" | "true" => Err(Error::new(ErrorClass::InvalidInput).with_cause(
            mutation(op, "", &Method::POST, &[StatusCode::OK], false).error(
                None,
                "ReadOnly",
                "read-only profile refuses quota writes",
                &Evidence::new(),
            ),
        )),
        _ => Err(
            Error::new(ErrorClass::InvalidConfig).with_outer_detail(format!(
                "{op}: vngcloud: invalid config: read_only must be 1, true, 0, false, or empty"
            )),
        ),
    }
}
pub(super) fn result<T: Screen>(
    mut value: T,
    result: Result<(), Error>,
    dispatch: WriteDispatch,
    evidence: &Evidence,
) -> Result<T, Failure<T>> {
    if !evidence.can_retain_partial() {
        let error = result.err().unwrap_or_else(|| Error::new(ErrorClass::Api));
        return Err(Failure::new(without_quota_evidence(error), None, dispatch));
    }
    let retain = value.screen(evidence);
    match result {
        Ok(()) if retain => Ok(value),
        Ok(()) => Err(Failure::new(
            Error::new(ErrorClass::Api).with_outer_detail(
                "quota response withheld because credential safety could not be confirmed"
                    .to_owned(),
            ),
            None,
            dispatch,
        )),
        Err(error) => Err(Failure::new(
            screen_details(error, evidence),
            retain.then_some(value),
            dispatch,
        )),
    }
}
pub(super) fn quota_error(error: Error, evidence: &Evidence) -> Error {
    if evidence.can_retain_partial() {
        screen_details(error, evidence)
    } else {
        without_quota_evidence(error)
    }
}

pub(super) fn without_quota_evidence(error: Error) -> Error {
    error
        .without_metadata()
        .with_outer_detail(ErrorDetail::QuotaEvidenceIncomplete)
}

pub(super) fn screen_quota(quota: &mut Option<Quota>, evidence: &Evidence) {
    if let Some(quota) = quota {
        for id in [&mut quota.id, &mut quota.package_id] {
            if evidence.id_reflects(id) {
                *id = "<redacted>".into();
            }
        }
    }
}

#[cfg(test)]
mod tests;
