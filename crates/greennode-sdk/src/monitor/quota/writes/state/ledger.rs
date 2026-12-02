use std::{
    collections::BTreeMap,
    future::{Future, poll_fn},
    pin::pin,
    sync::Mutex,
    task::Poll,
};

use crate::wire::product::evidence::{Evidence, SentCredentials};
use crate::{Error, ErrorClass, RequestContext};

use super::{Attempt, Kind, without_quota_evidence};

#[derive(Default)]
pub(in crate::monitor) struct QuotaLedger {
    gate: tokio::sync::Mutex<()>,
    pub(in crate::monitor::quota::writes) pending: Mutex<BTreeMap<Kind, Attempt>>,
}
impl QuotaLedger {
    pub(in crate::monitor::quota::writes) async fn acquire<'a>(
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
    pub(in crate::monitor::quota::writes) fn get(
        &self,
        kind: Kind,
    ) -> Result<Option<Attempt>, Error> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?;
        Ok(pending.get(&kind).map(Attempt::copy))
    }
    pub(in crate::monitor::quota::writes) fn put(&self, attempt: &Attempt) -> Result<(), Error> {
        self.pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?
            .insert(attempt.kind, attempt.copy());
        Ok(())
    }
    pub(in crate::monitor::quota::writes) fn check_observation(
        &self,
        kind: Kind,
        credentials: &SentCredentials,
        uses_id: bool,
    ) -> Result<(), Error> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?;
        if let Some(attempt) = pending.get(&kind).filter(|_| uses_id) {
            let mut evidence =
                Evidence::from_credentials(&attempt.evidence.credentials().detached());
            if evidence.import_retained(&credentials.detached()).is_none()
                || !evidence.can_retain_partial()
            {
                return Err(without_quota_evidence(Error::new(ErrorClass::Api)));
            }
        }
        Ok(())
    }

    pub(in crate::monitor::quota::writes) fn observe(
        &self,
        kind: Kind,
        credentials: &SentCredentials,
    ) {
        if let Ok(mut pending) = self.pending.lock() {
            if let Some(attempt) = pending.get_mut(&kind) {
                attempt.retain_credentials(&credentials.detached());
            }
        } else {
            crate::wire::product::exit::invalidate_received();
        }
    }

    pub(in crate::monitor::quota::writes) fn retain_poll_sources(
        &self,
        attempt: &Attempt,
    ) -> Result<(), Error> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?;
        if let Some(retained) = pending.get_mut(&attempt.kind) {
            retained.poll_sources = attempt.poll_sources.clone();
        }
        Ok(())
    }

    pub(in crate::monitor::quota::writes) fn clear(&self, kind: Kind) -> Result<(), Error> {
        self.pending
            .lock()
            .map_err(|_| Error::new(ErrorClass::Api))?
            .remove(&kind);
        Ok(())
    }
}
