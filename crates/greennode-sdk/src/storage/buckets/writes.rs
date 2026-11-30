use std::time::Duration;

use http::{Method, StatusCode};
use serde::Serialize;

use super::super::write_wire::{Change, not_sent, sent, unsettled};
use super::*;
use crate::wire::product::{absence::is_not_found_diagnostic, redirect::Retry};
use crate::{ErrorClass, RecoveryAdvice, WriteDispatch};

const CREATE: Change = Change {
    op: "storage.CreateBucket",
    route: BUCKET_ROUTE,
    method: &Method::POST,
    retry: Retry::NonIdempotent,
    success: &[StatusCode::OK, StatusCode::CREATED],
    sensitive: false,
};
const DELETE: Change = Change {
    op: "storage.DeleteBucket",
    route: BUCKET_ROUTE,
    method: &Method::DELETE,
    retry: Retry::Once,
    success: &[StatusCode::OK, StatusCode::NO_CONTENT],
    sensitive: false,
};
const DELETE_RECOVERY: &str = "read the bucket before any further action; do not send DELETE again";

#[derive(Serialize)]
struct CreateBody {
    status: &'static str,
}

crate::model::wire::model! {
    struct BucketUsage {
        name: String => "name", "name";
        count: Option<i64> => "count", "count";
        size: Option<f64> => "size", "size";
        used_capacity: Option<f64> => "usedCapacity", "usedCapacity";
    }
}

#[expect(
    clippy::result_large_err,
    reason = "Bucket writes retain their dispatch state"
)]
impl Client {
    /// Creates a bucket, optionally sets default encryption, and reads the bucket back.
    pub async fn create_bucket(
        &self,
        ctx: &RequestContext,
        input: CreateBucketInput,
    ) -> Result<CreateBucketOutput, Failure<CreateBucketOutput>> {
        crate::wire::product::exit::finish!(async {
            let mut evidence = self.write_evidence();
            let region = self
                .bucket_region(
                    ctx,
                    CREATE.op,
                    &input.region,
                    &input.project_id,
                    &input.bucket,
                    &mut evidence,
                )
                .await
                .map_err(|error| not_sent(*error))?;
            let target = BucketTarget {
                region: &region,
                project: &input.project_id,
                bucket: &input.bucket,
            };
            let body = CreateBody { status: "Disabled" };
            let ack = CREATE
                .send_bucket(
                    self,
                    ctx,
                    target.wire(&target.path()),
                    Some(&body),
                    &mut evidence,
                )
                .await
                .map_err(create_error)?;
            ack.accepted(CREATE.op, &evidence, None)
                .map_err(create_error)?;
            if input.encryption
                && let Err(failure) = self
                    .set_bucket_encryption(ctx, &target, true, &mut evidence)
                    .await
            {
                let (cause, _, _) = failure.into_parts();
                let state = if super::settings::encryption_unknown(&cause)
                    || cause.has_identity(ErrorClass::Cancelled)
                    || cause.has_identity(ErrorClass::DeadlineExceeded)
                {
                    "the bucket exists but encryption is unconfirmed"
                } else {
                    "the bucket exists without encryption enabled by this call"
                };
                let guidance = format!(
                    "{state}; run get-bucket-encryption, then put-bucket-encryption --enabled=true if needed after fixing the cause; do not upload backups until a read confirms true"
                );
                let bucket = crate::go_text::go_quote(target.bucket);
                let cause = cause.with_service_display();
                let message = format!(
                    "storage: bucket encryption setup incomplete: bucket {bucket}: {guidance}: {cause}"
                );
                let without_bucket =
                    format!("storage: bucket encryption setup incomplete: {guidance}: {cause}");
                let error = Error::new(ErrorClass::Api)
                    .with_outer_detail(BucketEncryptionIncomplete)
                    .with_cause(cause);
                return Err(sent(
                    match RecoveryAdvice::screened(
                        &[&message, &without_bucket, &guidance],
                        |text| evidence.text_reflects(text),
                    ) {
                        Some(advice) => error.with_outer_detail(advice),
                        None => error,
                    },
                ));
            }
            let bucket = self
                .read_bucket(ctx, &target, true, &mut evidence)
                .await
                .and_then(|bucket| {
                    Guarded::latest_direct(bucket, &evidence, GET.id)?.into_checked(&evidence)
                })
                .map_err(|cause| {
                    let note = if input.encryption {
                        "encryption was confirmed but reading the bucket failed"
                    } else {
                        "the bucket was created, but reading it back failed"
                    };
                    sent((*cause).with_outer_detail(RecoveryAdvice::new(note)))
                })?;
            Ok(CreateBucketOutput { bucket })
        })
    }

    /// Deletes a proven empty bucket and waits for absence unless `no_wait` is set.
    /// After `NotSettled`, read the bucket before taking further action. Do not repeat the delete.
    pub async fn delete_bucket(
        &self,
        ctx: &RequestContext,
        input: DeleteBucketInput,
    ) -> Result<DeleteBucketOutput, Failure<DeleteBucketOutput>> {
        crate::wire::product::exit::finish!(async {
            let mut evidence = self.write_evidence();
            let region = self
                .bucket_region(
                    ctx,
                    DELETE.op,
                    &input.region,
                    &input.project_id,
                    &input.bucket,
                    &mut evidence,
                )
                .await
                .map_err(|error| not_sent(*error))?;
            let target = BucketTarget {
                region: &region,
                project: &input.project_id,
                bucket: &input.bucket,
            };
            self.check_bucket_empty(ctx, &target, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let result = DELETE
                .send_bucket(
                    self,
                    ctx,
                    target.wire(&target.path()),
                    None::<&()>,
                    &mut evidence,
                )
                .await;
            result
                .and_then(|ack| ack.accepted(DELETE.op, &evidence, None))
                .map_err(|failure| delete_error(failure, &evidence))?;
            if !input.no_wait {
                self.wait_bucket_gone(ctx, &target, &mut evidence).await?;
            }
            Ok(DeleteBucketOutput {})
        })
    }

    async fn check_bucket_empty(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Box<Error>> {
        GET.bucket(self, ctx, target.wire(&target.path()), evidence, BucketRead::Guard, |reply, evidence| {
            reply.require_success(GET.id, evidence)?;
            let fields = reply.fields();
            if fields.get("code").is_some_and(|raw| raw.get() != "200") {
                return Err(error(DELETE.op, "", "response has inconsistent success code", evidence));
            }
            if fields.get("isNext").is_some_and(|raw| raw.get() != "false") {
                return Err(error(DELETE.op, "", "list has incomplete or invalid pagination", evidence));
            }
            if fields.keys().any(|key| !matches!(key.as_str(), "code" | "success" | "data" | "isNext")) {
                return Err(error(DELETE.op, "", "list has unsupported envelope field", evidence));
            }
            let raw = reply.data().ok_or_else(|| error(DELETE.op, "", "response had no bucket", evidence))?;
            let usage = decode_field::<BucketUsage>(raw, FieldNames::Canonical)
                .ok_or_else(|| invalid_response(DELETE.op, "invalid bucket usage; body withheld", evidence))?;
            if usage.name != target.bucket {
                return Err(invalid_response(DELETE.op, "bucket identity did not match; nothing was deleted", evidence));
            }
            evidence.keep_decoded_operands(GET.id, &usage)?;
            let reason = match (usage.count, usage.size.unwrap_or_default(), usage.used_capacity.unwrap_or_default()) {
                (Some(count), _, _) if count < 0 => "bucket usage is invalid; nothing was deleted".to_owned(),
                (_, size, used) if size < 0.0 || used < 0.0 => "bucket usage is invalid; nothing was deleted".to_owned(),
                (None, _, _) => "the bucket read did not report an object count; nothing was deleted".to_owned(),
                (Some(count), _, _) if count > 0 => format!("bucket holds {count} objects; empty it with an S3 client first"),
                (_, size, used) if size > 0.0 || used > 0.0 => "bucket reports stored data though the object count is 0; empty it with an S3 client first".to_owned(),
                _ => return Ok(()),
            };
            Err(Box::new(Error::new(ErrorClass::Api).with_outer_detail(BucketNotEmpty).with_outer_detail(RecoveryAdvice::new(&reason))))
        }).await?;
        Guarded::latest_direct((), evidence, GET.id)?.into_checked(evidence)
    }

    async fn wait_bucket_gone(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<DeleteBucketOutput>> {
        let clock = self.session.clock();
        let bounded = ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(30));
        let failure = |cause: Error| {
            sent(cause.with_outer_detail(RecoveryAdvice::new(
                "the delete was accepted, but reading the bucket afterward failed",
            )))
        };
        let check_wait = |evidence: &Evidence| {
            if let Some(end) = ctx.check(clock) {
                return Err(sent(Error::from(end).with_outer_detail(
                    RecoveryAdvice::new("the delete was accepted, but the wait ended"),
                )));
            }
            if bounded.check(clock).is_some() {
                let cause = error(
                    DELETE.op,
                    "",
                    "the bucket was still readable after 30s",
                    evidence,
                );
                return Err(unsettled(
                    DELETE.op,
                    *cause,
                    None,
                    DELETE_RECOVERY,
                    evidence,
                ));
            }
            Ok(())
        };
        let checkpoint = evidence.guard_checkpoint();
        loop {
            check_wait(evidence)?;
            let prior = evidence.guard_checkpoint();
            let result = self.read_bucket(&bounded, target, true, evidence).await;
            check_wait(evidence)?;
            let gone = match result {
                Ok(_) => false,
                Err(error) if confirms_bucket_absence(&error) => true,
                Err(error) if is_not_found_diagnostic(&error) => {
                    return Err(unsettled(
                        DELETE.op,
                        *error,
                        None,
                        DELETE_RECOVERY,
                        evidence,
                    ));
                }
                Err(error)
                    if error
                        .api_error()
                        .is_some_and(|api| matches!(api.code(), "-1" | "EmptyResponse")) =>
                {
                    false
                }
                Err(error) => return Err(failure(*error)),
            };
            let latest =
                Guarded::from_checkpoint((), evidence, prior).map_err(|cause| failure(*cause))?;
            latest.recheck(evidence).map_err(|cause| failure(*cause))?;
            if gone {
                return Ok(());
            }
            evidence.discard_guards_after(checkpoint);
            latest.retain(evidence).map_err(|cause| failure(*cause))?;
            let pause = bounded.child_with_deadline(clock.monotonic_now() + Duration::from_secs(1));
            let _ = pause.wait(clock).await;
        }
    }
}

fn create_error(failure: Failure<()>) -> Failure<CreateBucketOutput> {
    let (error, _, dispatch) = failure.into_parts();
    let error = if dispatch == WriteDispatch::MayHaveBeenSent
        && error.api_error().is_none_or(|api| {
            !api.retryable()
                && (api.code() == "EmptyResponse"
                    || api.observed_status().is_none_or(|status| status >= 500))
        }) {
        error.with_outer_detail(RecoveryAdvice::new(
            "the bucket may exist, check with GetBucket",
        ))
    } else {
        error
    };
    Failure::new(error, None, dispatch)
}

fn delete_error(failure: Failure<()>, evidence: &Evidence) -> Failure<DeleteBucketOutput> {
    let (error, _, dispatch) = failure.into_parts();
    if dispatch == WriteDispatch::MayHaveBeenSent
        && !error.api_error().is_some_and(|api| {
            api.retryable()
                || api.is_client_rejection()
                || (api.observed_status() == Some(200)
                    && api
                        .code()
                        .parse::<u16>()
                        .is_ok_and(|code| matches!(code, 112 | 114 | 400..=499)))
        })
    {
        return unsettled(DELETE.op, error, None, DELETE_RECOVERY, evidence);
    }
    Failure::new(error, None, dispatch)
}
