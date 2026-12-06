use std::time::Duration;

use super::CreateS3KeyOutput;
use super::key_writes::{ATTACH_KEY, DELETE_KEY};
use super::reads::key_reflects;
use super::write_wire::{KeyAlreadyGone, api, sent};
use crate::wire::product::{
    evidence::{Evidence, HeldRoles, Redactor},
    guard::{SourceSet, decide_with_sources},
};
use crate::{Error, ErrorClass, Failure, RecoveryAdvice, RequestContext, WriteDispatch};

/// A key was created but could not be attached for private delivery.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AttachAfterCreateFailed;

#[expect(
    clippy::result_large_err,
    reason = "Write failures retain dispatch and categorized details"
)]
impl CreateS3KeyOutput {
    /// Attaches this key for delivery while carrying its creation evidence.
    pub async fn attach_for_delivery(
        &mut self,
        ctx: &RequestContext,
        account: &str,
    ) -> Result<(), Failure<()>> {
        crate::wire::product::exit::finish!("storage.AttachForDelivery", async {
            let (mut evidence, sources) = self
                .delivery_evidence()
                .ok_or_else(|| sent(Error::new(ErrorClass::NotSettled)))?;
            let result = self
                .client
                .change_key(
                    ctx,
                    ATTACH_KEY,
                    (&self.region_id, &self.key.project_id, &self.key.user_key_id),
                    Some(account),
                    Some(&sources),
                    &mut evidence,
                )
                .await;
            let failure = match result {
                Ok(())
                    if decide_with_sources(&evidence, &sources, |_| ()).is_ok()
                        && !key_reflects(&self.key, &evidence)
                        && !evidence
                            .transport_only()
                            .text_reflects(self.secret_key().expose_secret()) =>
                {
                    self.evidence = evidence.held(HeldRoles::All);
                    return Ok(());
                }
                Ok(()) => sent(api(
                    ATTACH_KEY.op,
                    None,
                    "InvalidResponse",
                    "issued key response withheld",
                    &evidence,
                )),
                Err(failure) => failure,
            };
            self.evidence = evidence.held(HeldRoles::All);
            let (error, _, _) = failure.into_parts();
            let deleted = self.discard_after_delivery_failure().await;
            let key = self.redact_reflections(&self.key.user_key_id);
            let cause = error.api_error().map_or_else(
                || error.to_string(),
                |api| {
                    let message = if api.message().is_empty() {
                        "request failed"
                    } else {
                        api.message()
                    };
                    let status = api
                        .status()
                        .map_or_else(String::new, |status| format!(" (status {status})"));
                    format!("{}: {message}{status}", api.operation())
                },
            );
            let cause = self.redact_reflections(&cause);
            let message = if deleted {
                format!(
                    "s3 key {key} was created but could not be attached: {cause}; the key was deleted and no file was written"
                )
            } else {
                format!(
                    "s3 key {key} exists, unrestricted, and could not be deleted; delete it manually; the attach failed: {cause}"
                )
            };
            let message = self.redact_reflections(&message);
            let error = error
                .screen_api(&|text| self.evidence.text_reflects(text))
                .with_outer_detail(AttachAfterCreateFailed)
                .with_outer_detail(RecoveryAdvice::new(message));
            Err(Failure::new(error, None, WriteDispatch::MayHaveBeenSent))
        })
    }

    fn delivery_evidence(&self) -> Option<(Evidence, SourceSet)> {
        let mut evidence = self.client.write_evidence();
        evidence.import_retained(self.evidence.credentials())?;
        let acknowledged = self.acknowledged.attach(&evidence).ok()?;
        if acknowledged.recheck(&evidence).ok()? != self.key.user_key_id {
            return None;
        }
        let mut sources = self.region_sources.sources(&evidence).ok()?;
        sources.extend(&acknowledged.sources());
        Some((evidence, sources))
    }

    /// Removes this undelivered key under a short deadline independent of the command.
    pub async fn discard_after_delivery_failure(&mut self) -> bool {
        crate::wire::product::exit::scope(async {
            let Some((mut evidence, mut sources)) = self.delivery_evidence() else {
                return false;
            };
            let (ctx, _) = RequestContext::new();
            let deadline = self.client.session.clock().monotonic_now() + Duration::from_secs(10);
            let bounded = ctx.child_with_deadline(deadline);
            let result = self
                .client
                .change_key(
                    &bounded,
                    DELETE_KEY,
                    (&self.region_id, &self.key.project_id, &self.key.user_key_id),
                    None,
                    Some(&sources),
                    &mut evidence,
                )
                .await;
            let discarded = match result {
                Ok(()) => true,
                Err(failure) => {
                    let error = failure.error();
                    let absence = match error.receipt_detail::<KeyAlreadyGone>() {
                        Ok(Some(gone))
                            if gone.key == self.key.user_key_id
                                && error.api_error().and_then(crate::ApiError::observed_status)
                                    == Some(200) =>
                        {
                            Some(gone.sources.clone())
                        }
                        Ok(_) => None,
                        Err(_) => {
                            self.evidence = evidence.held(HeldRoles::All);
                            return false;
                        }
                    };
                    failure.write_dispatch() == WriteDispatch::MayHaveBeenSent
                        && absence.is_some_and(|absence| {
                            sources.extend(&absence);
                            decide_with_sources(&evidence, &sources, |_| ()).is_ok()
                        })
                }
            };
            self.evidence = evidence.held(HeldRoles::All);
            discarded
        })
        .await
    }
}

crate::error::debug_record!(AttachAfterCreateFailed unit);
