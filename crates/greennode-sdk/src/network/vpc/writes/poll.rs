use std::time::Duration;

use crate::wire::product::{
    absence::AbsenceRoute,
    guard::{SourceSet, decide_with_sources},
};
use crate::{Error, ErrorClass, RequestContext};

use super::wire::{BOUND, INTERVAL, NetworkWriteError, Write};

#[derive(Default)]
pub(super) struct WriteSources {
    stable: SourceSet,
    poll: Option<PollSources>,
}

#[derive(Default)]
struct PollSources {
    previous: Option<SourceSet>,
    current: Option<SourceSet>,
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl<'a> Write<'a> {
    pub(super) fn use_absence(
        &mut self,
        error: &Error,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<bool, crate::error::terminal::LookupFailure> {
        let Some(sources) = error.absence_sources(target, ids)? else {
            return Ok(false);
        };
        decide_with_sources(self.evidence(), &sources, |_| ())?;
        self.keep_sources(&sources);
        Ok(true)
    }

    pub(super) fn use_message_absence(
        &mut self,
        error: &Error,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<bool, crate::error::terminal::LookupFailure> {
        let Some(sources) = error.message_id_absence_sources(target, ids)? else {
            return Ok(false);
        };
        decide_with_sources(self.evidence(), &sources, |_| ())?;
        self.keep_sources(&sources);
        Ok(true)
    }

    pub(super) fn keep_sources(&mut self, sources: &SourceSet) {
        if let Some(poll) = &mut self.sources.poll {
            poll.current
                .get_or_insert_with(SourceSet::default)
                .extend(sources);
        } else {
            self.sources.stable.extend(sources);
        }
    }

    pub(super) fn request_sources(&self) -> SourceSet {
        let mut sources = self.sources.stable.clone();
        if let Some(acknowledged) = &self.acknowledged {
            sources.extend(&acknowledged.sources());
        }
        if let Some(poll) = &self.sources.poll {
            for proof in poll.previous.iter().chain(poll.current.iter()) {
                sources.extend(proof);
            }
        }
        sources
    }

    pub(super) fn begin_poll(&mut self) {
        self.sources.poll = Some(PollSources::default());
    }

    pub(super) fn advance_poll(&mut self) {
        if let Some(poll) = &mut self.sources.poll
            && poll.current.is_some()
        {
            poll.previous = poll.current.take();
        }
    }

    pub(super) fn finish_poll(&mut self) {
        if let Some(poll) = self.sources.poll.take() {
            for proof in poll.previous.iter().chain(poll.current.iter()) {
                self.sources.stable.extend(proof);
            }
        }
    }

    pub(super) fn decide<T>(&self, evaluate: impl FnOnce() -> T) -> Result<T, Error> {
        if let Some(id) = &self.acknowledged {
            id.recheck(self.evidence()).map_err(|error| *error)?;
        }
        decide_with_sources(self.evidence(), &self.request_sources(), |_| evaluate())
            .map_err(|error| *error)
    }

    pub(super) fn check_proofs(&self) -> Result<(), Error> {
        self.decide(|| ())
    }

    pub(super) async fn active<T>(
        &mut self,
        op: &'static str,
        resource: &str,
        mut read: impl for<'b> AsyncFnMut(&'b mut Write<'a>, &'b RequestContext) -> Result<T, Error>,
        status: fn(&T) -> &str,
    ) -> Result<T, Error> {
        let ctx = self.scoped(BOUND);
        self.begin_poll();
        let result = async {
            loop {
                if self.ended(&ctx) {
                    break;
                }
                let row = read(self, &ctx).await;
                self.check_proofs()?;
                if self.ended(&ctx) {
                    break;
                }
                let row = row?;
                if status(&row) == "ACTIVE" {
                    self.advance_poll();
                    return Ok(row);
                }
                self.advance_poll();
                self.tick(&ctx, INTERVAL).await;
            }
            if let Some(end) = self.ctx.check(self.client.session.clock()) {
                return Err(end.into());
            }
            Err(self.guard_error(
                NetworkWriteError::Busy,
                &format!("{op}: {resource} is not ACTIVE within 1m0s; nothing sent"),
            ))
        }
        .await;
        self.finish_poll();
        result
    }

    pub(super) async fn settle<T>(
        &mut self,
        bound: Duration,
        interval: Duration,
        timeout: &str,
        mut step: impl for<'b> AsyncFnMut(
            &'b mut Write<'a>,
            &'b RequestContext,
        ) -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        let ctx = self.scoped(bound);
        self.begin_poll();
        let result = async {
            loop {
                if self.ended(&ctx) {
                    break;
                }
                let result = step(self, &ctx).await;
                self.check_proofs()?;
                if self.ended(&ctx) {
                    break;
                }
                if let Some(result) = result? {
                    self.advance_poll();
                    return Ok(result);
                }
                self.advance_poll();
                self.tick(&ctx, interval).await;
            }
            let error = if let Some(end) = self.ctx.check(self.client.session.clock()) {
                self.settled_error(timeout.split(';').next().unwrap_or(timeout), end.into())
            } else {
                self.local(
                    ErrorClass::NotSettled,
                    &format!("vngcloud: write outcome not confirmed: {timeout}"),
                )
            };
            Err(error)
        }
        .await;
        self.finish_poll();
        result
    }

    pub(super) fn status_error(&self, op: &'static str, resource: &str) -> Error {
        self.local(
            ErrorClass::Failed,
            &format!("vngcloud: write failed: {op}: {resource} is ERROR"),
        )
    }
}
