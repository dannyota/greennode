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
const DELETE_RECOVERY: &str = "The delete may have happened; read the bucket before any further action, do not send DELETE again.";
const CREATE_RECOVERY: &str = "the bucket may exist, check with GetBucket";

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
        crate::wire::product::exit::finish!("storage.CreateBucket", async {
            crate::wire::product::exit::record_origins!(self.session, input, CreateBucketInput; region, project_id, bucket, encryption);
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
                region: &region.region_id,
                sources: &region.sources,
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
                .map_err(|failure| create_error(failure, &evidence))?;
            ack.accepted(CREATE.op, &evidence, None)
                .map_err(|failure| create_error(failure, &evidence))?;
            let mut sources = target.sources.clone();
            sources.extend(
                &ack.confirmation_sources(CREATE.op)
                    .map_err(|error| sent(*error))?,
            );
            if input.encryption {
                let target = BucketTarget {
                    sources: &sources,
                    ..target
                };
                let encryption = self
                    .set_bucket_encryption(ctx, &target, true, &mut evidence)
                    .await
                    .map_err(|failure| incomplete_bucket_encryption(failure, &target, &evidence))?;
                sources.extend(&encryption);
            }
            let target = BucketTarget {
                sources: &sources,
                ..target
            };
            let bucket = self
                .read_bucket_source(ctx, &target, &mut evidence)
                .await
                .and_then(|bucket| {
                    let mut sources = sources.clone();
                    sources.extend(bucket.sources()?);
                    decide_with_sources(&evidence, &sources, |_| bucket.into_checked(&evidence))?
                })
                .map_err(|cause| {
                    let note = if input.encryption {
                        let bucket = crate::go_text::go_quote(target.bucket);
                        format!("storage.CreateBucket: bucket {bucket}: encryption was confirmed but reading the bucket failed")
                    } else {
                        "storage.CreateBucket: the bucket was created, but reading it back failed".into()
                    };
                    sent(bucket_read_error(*cause, &note, &evidence))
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
        crate::wire::product::exit::finish!("storage.DeleteBucket", async {
            crate::wire::product::exit::record_origins!(self.session, input, DeleteBucketInput; region, project_id, bucket, no_wait);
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
                region: &region.region_id,
                sources: &region.sources,
                project: &input.project_id,
                bucket: &input.bucket,
            };
            let mut sources = target.sources.clone();
            sources.extend(
                &self
                    .check_bucket_empty(ctx, &target, &mut evidence)
                    .await
                    .map_err(|error| not_sent(*error))?,
            );
            let deletion = BucketTarget {
                sources: &sources,
                ..target
            };
            let result = DELETE
                .send_bucket(
                    self,
                    ctx,
                    deletion.wire(&deletion.path()),
                    None::<&()>,
                    &mut evidence,
                )
                .await;
            let ack = result
                .and_then(|ack| {
                    ack.accepted(DELETE.op, &evidence, None)?;
                    Ok(ack)
                })
                .map_err(|failure| delete_error(failure, &evidence))?;
            if !input.no_wait {
                sources.extend(
                    &ack.confirmation_sources(DELETE.op)
                        .map_err(|error| sent(*error))?,
                );
                let target = BucketTarget {
                    sources: &sources,
                    ..target
                };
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
    ) -> Result<SourceSet, Box<Error>> {
        let usage = GET
            .bucket_source(
                self,
                ctx,
                target.wire(&target.path()),
                evidence,
                BucketRead::Output,
                |reply, evidence| {
                    reply.require_success(GET.id, evidence)?;
                    let fields = reply.fields();
                    if fields.get("code").is_some_and(|raw| raw.get() != "200") {
                        return Err(error(
                            DELETE.op,
                            "",
                            "response has inconsistent success code",
                            evidence,
                        ));
                    }
                    if fields.get("isNext").is_some_and(|raw| raw.get() != "false") {
                        return Err(error(
                            DELETE.op,
                            "",
                            "list has incomplete or invalid pagination",
                            evidence,
                        ));
                    }
                    if fields
                        .keys()
                        .any(|key| !matches!(key.as_str(), "code" | "success" | "data" | "isNext"))
                    {
                        return Err(error(
                            DELETE.op,
                            "",
                            "list has unsupported envelope field",
                            evidence,
                        ));
                    }
                    let raw = reply
                        .data()
                        .ok_or_else(|| error(DELETE.op, "", "response had no bucket", evidence))?;
                    let usage = decode_field::<BucketUsage>(raw, FieldNames::Canonical)
                        .ok_or_else(|| {
                            invalid_response(
                                DELETE.op,
                                "invalid bucket usage; body withheld",
                                evidence,
                            )
                        })?;
                    if usage.name != target.bucket {
                        return Err(invalid_response(
                            DELETE.op,
                            "bucket identity did not match; nothing was deleted",
                            evidence,
                        ));
                    }
                    Ok(usage)
                },
            )
            .await
            .map_err(|cause| {
                Box::new(bucket_read_error(
                    *cause,
                    "storage.DeleteBucket: reading the bucket before the delete",
                    evidence,
                ))
            })?;
        let mut sources = target.sources.clone();
        sources.extend(usage.sources()?);
        let usage = usage.recheck(evidence)?;
        let reason = match (usage.count, usage.size.unwrap_or_default(), usage.used_capacity.unwrap_or_default()) {
            (Some(count), _, _) if count < 0 => "bucket usage is invalid; nothing was deleted".to_owned(),
            (_, size, used) if size < 0.0 || used < 0.0 => "bucket usage is invalid; nothing was deleted".to_owned(),
            (None, _, _) => "the bucket read did not report an object count; nothing was deleted".to_owned(),
            (Some(count), _, _) if count > 0 => format!("bucket holds {count} objects; empty it with an S3 client first"),
            (_, size, used) if size > 0.0 || used > 0.0 => "bucket reports stored data though the object count is 0; empty it with an S3 client first".to_owned(),
            _ => return decide_with_sources(evidence, &sources, |_| sources.clone()),
        };
        Err(Box::new(
            Error::new(ErrorClass::Api)
                .with_outer_detail(BucketNotEmpty)
                .with_outer_detail(RecoveryAdvice::new(&reason)),
        ))
    }

    async fn wait_bucket_gone(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<DeleteBucketOutput>> {
        let clock = self.session.clock();
        let bounded = ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(30));
        let failure = |cause: Error, evidence: &Evidence| {
            sent(bucket_read_error(
                cause,
                "storage.DeleteBucket: the delete was accepted, but reading the bucket afterward failed",
                evidence,
            ))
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
        let mut next = target.sources.clone();
        crate::wire::product::guard::guarded_poll!(evidence, {
            check_wait(evidence)?;
            let read = BucketTarget {
                sources: &next,
                ..*target
            };
            let result = self.read_bucket_source(&bounded, &read, evidence).await;
            check_wait(evidence)?;
            let mut sources = target.sources.clone();
            match result {
                Err(error) => {
                    let absence = match bucket_absence(&error, target) {
                        Ok(absence) => absence,
                        Err(refusal) => {
                            let not_found = is_not_found_diagnostic(&error);
                            let cause = *refusal.into_error(*error);
                            return if not_found {
                                Err(unsettled(DELETE.op, cause, None, DELETE_RECOVERY, evidence))
                            } else {
                                Err(failure(cause, evidence))
                            };
                        }
                    };
                    if let Some(absence) = absence {
                        sources.extend(&absence);
                        return decide_with_sources(evidence, &sources, |_| ())
                            .map_err(|cause| failure(*cause, evidence));
                    }
                    if is_not_found_diagnostic(&error) {
                        return Err(unsettled(
                            DELETE.op,
                            *error,
                            None,
                            DELETE_RECOVERY,
                            evidence,
                        ));
                    }
                    if !still_deleting(&error) {
                        return Err(failure(*error, evidence));
                    }
                    let observed = match error.receipt_detail::<BucketObservation>() {
                        Ok(Some(observed)) => observed,
                        Ok(None) => return Err(failure(*error, evidence)),
                        Err(crate::error::terminal::Refused) => {
                            return Err(failure((*error).into_terminal(), evidence));
                        }
                    };
                    sources.extend(&observed.0);
                }
                Ok(observed) => sources.extend(
                    observed
                        .sources()
                        .map_err(|cause| failure(*cause, evidence))?,
                ),
            }
            next = sources;
            let pause = bounded.child_with_deadline(clock.monotonic_now() + Duration::from_secs(1));
            let _ = pause.wait(clock).await;
        });
    }
}

fn incomplete_bucket_encryption(
    failure: Failure<()>,
    target: &BucketTarget<'_>,
    evidence: &Evidence,
) -> Failure<CreateBucketOutput> {
    let (cause, _, dispatch) = failure.into_parts();
    let state = if dispatch == WriteDispatch::MayHaveBeenSent
        && (super::settings::encryption_unknown(&cause)
            || cause.has_identity(ErrorClass::Cancelled)
            || cause.has_identity(ErrorClass::DeadlineExceeded))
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
    sent(bucket_recovery_diagnostic(
        error,
        &guidance,
        &[&message, &without_bucket, &guidance],
        evidence,
    ))
}

fn bucket_diagnostic(error: Error, messages: &[&str], evidence: &Evidence) -> Error {
    match messages
        .iter()
        .find(|message| !evidence.text_reflects(message))
    {
        Some(message) => error.with_joined_service_display((*message).to_owned()),
        None => error,
    }
}

pub(super) fn bucket_recovery_diagnostic(
    error: Error,
    guidance: &str,
    messages: &[&str],
    evidence: &Evidence,
) -> Error {
    let error = match RecoveryAdvice::screened(&[guidance], |text| evidence.text_reflects(text)) {
        Some(advice) => error.with_outer_detail(advice),
        None => error,
    };
    bucket_diagnostic(error, messages, evidence)
}

fn bucket_read_error(cause: Error, note: &str, evidence: &Evidence) -> Error {
    let cause = cause.with_service_display();
    let message = format!("{note}: {cause}");
    bucket_recovery_diagnostic(cause, note, &[&message, note], evidence)
}

fn create_error(failure: Failure<()>, evidence: &Evidence) -> Failure<CreateBucketOutput> {
    let (error, _, dispatch) = failure.into_parts();
    let error = if dispatch != WriteDispatch::MayHaveBeenSent {
        error
    } else if let Some(api) = error.api_error() {
        if !api.retryable() && api.observed_status().is_none_or(|status| status >= 500) {
            let message = api.message();
            let message = if message.is_empty() {
                "request failed"
            } else {
                message
            };
            let combined = format!("{message}; {CREATE_RECOVERY}");
            let code = crate::error::SafeText::new(api.code(), &[]);
            let screened =
                crate::error::SafeText::screened(&combined, |text| evidence.text_reflects(text));
            let error = if screened.as_str() == combined {
                error.with_api_diagnostic(code, screened)
            } else {
                error
            };
            bucket_recovery_diagnostic(
                error,
                CREATE_RECOVERY,
                &[&combined, CREATE_RECOVERY],
                evidence,
            )
        } else {
            error
        }
    } else {
        bucket_recovery_diagnostic(error, CREATE_RECOVERY, &[CREATE_RECOVERY], evidence)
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
        let cause = error.with_service_display();
        let note = "storage.DeleteBucket: write outcome is unconfirmed";
        let message = format!("{note}; {cause}; {DELETE_RECOVERY}");
        let fallback = format!("{note}; {DELETE_RECOVERY}");
        return sent(bucket_recovery_diagnostic(
            Error::new(ErrorClass::NotSettled).with_cause(cause),
            DELETE_RECOVERY,
            &[&message, &fallback],
            evidence,
        ));
    }
    Failure::new(error, None, dispatch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Product, Response, Server, with_clock, with_product_loopback};
    use crate::{Clock, Config, ConfigOptions, EndpointOverrides, Secret, TestClock};
    use std::sync::Arc;

    #[tokio::test]
    async fn interruption_after_create_before_encryption_reports_unsent_put() {
        for deadline in [false, true] {
            let ack = br#"{"success":true}"#;
            let server = Server::start(vec![Response::Http {
                status: "200 OK".into(),
                headers: vec![("Content-Length".into(), ack.len().to_string())],
                body: ack.to_vec(),
            }]);
            let clock = Arc::new(TestClock::new(time::OffsetDateTime::UNIX_EPOCH));
            let options = ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_static_token(Secret::new("toy-storage-token"))
                .with_endpoint_overrides(EndpointOverrides {
                    storage: Some(server.origin.clone()),
                    ..Default::default()
                });
            let client = Client::new(
                &Config::new(with_clock(
                    with_product_loopback(Product::Storage, options, &server),
                    clock.clone(),
                ))
                .unwrap(),
            );
            let (ctx, cancel) = RequestContext::new();
            let duration = Duration::from_secs(5);
            let ctx = ctx.child_with_deadline(clock.monotonic_now() + duration);
            let target = BucketTarget {
                region: "region-id-2",
                sources: &SourceSet::default(),
                project: "proj-s1",
                bucket: "bucket-a",
            };
            let mut evidence = client.write_evidence();
            CREATE
                .send_bucket(
                    &client,
                    &ctx,
                    target.wire(&target.path()),
                    Some(&CreateBody { status: "Disabled" }),
                    &mut evidence,
                )
                .await
                .unwrap()
                .accepted(CREATE.op, &evidence, None)
                .unwrap();
            let class = if deadline {
                clock.advance(duration);
                ErrorClass::DeadlineExceeded
            } else {
                cancel.cancel();
                ErrorClass::Cancelled
            };
            let failure = client
                .set_bucket_encryption(&ctx, &target, true, &mut evidence)
                .await
                .err()
                .unwrap();
            let diagnostic = incomplete_bucket_encryption(failure, &target, &evidence);
            assert!(diagnostic.error().has_identity(class));
            assert_eq!(server.requests(), 1);
            assert!(
                diagnostic
                    .error()
                    .joined_diagnostic()
                    .unwrap()
                    .contains("the bucket exists without encryption enabled by this call"),
                "{class:?}"
            );
        }
    }
}
