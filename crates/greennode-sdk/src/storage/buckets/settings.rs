mod cors_body;

use cors_body::cors_body;
use http::{Method, StatusCode};
use serde::Serialize;

use super::super::write_wire::{Change, not_sent, sent};
use super::writes::bucket_recovery_diagnostic;
use super::*;
use crate::ErrorClass;
use crate::wire::product::redirect::Retry;

const GET_CORS: Read = Read::get(
    "storage.GetBucketCORS",
    "internal/v1/ceph/projects/{}/buckets/{}/cors",
);
const GET_POLICY: Read = Read::get(
    "storage.GetBucketPolicy",
    "internal/v1/ceph/projects/{}/buckets/{}/policy",
);
const GET_VERSIONING: Read = Read::get(
    "storage.GetBucketVersioning",
    "internal/v1/ceph/projects/{}/buckets/{}/versioning",
);
const GET_ENCRYPTION: Read = Read::get(
    "storage.GetBucketEncryption",
    "internal/v1/ceph/projects/{}/buckets/{}/encryption",
);

const fn change(op: &'static str, read: Read, method: &'static Method, retry: Retry) -> Change {
    Change {
        op,
        route: read.route,
        method,
        retry,
        success: &[StatusCode::OK, StatusCode::NO_CONTENT],
        sensitive: false,
    }
}

const PUT_CORS: Change = change(
    "storage.PutBucketCORS",
    GET_CORS,
    &Method::PUT,
    Retry::Repeatable,
);
const PUT_POLICY: Change = change(
    "storage.PutBucketPolicy",
    GET_POLICY,
    &Method::PUT,
    Retry::Repeatable,
);
const PUT_ENCRYPTION: Change = change(
    "storage.PutBucketEncryption",
    GET_ENCRYPTION,
    &Method::PUT,
    Retry::Once,
);

const ENCRYPTION_RECOVERY: &str = "check with GetBucketEncryption";
const ENCRYPTION_UNCONFIRMED: &str =
    "vngcloud: write outcome not confirmed: storage.PutBucketEncryption";

crate::model::wire::model! {
    @ private; @ true;
    struct CORSReply {
        rules: Vec<CORSReplyRule> => "rules", "Rules";
    }
}

crate::model::wire::model! {
    @ true;
    struct CORSReplyRule {
        allowed_origins: Option<Vec<String>> => "allowedOrigins", "AllowedOrigins";
        allowed_methods: Option<Vec<String>> => "allowedMethods", "AllowedMethods";
        allowed_headers: Option<Vec<String>> => "allowedHeaders", "AllowedHeaders";
        max_age_seconds: i64 => "maxAgeSeconds", "MaxAgeSeconds";
        exposed_headers: Option<Vec<String>> => "exposedHeaders", "ExposedHeaders";
    }
}

impl From<CORSReplyRule> for CORSRule {
    fn from(rule: CORSReplyRule) -> Self {
        Self {
            allowed_origins: rule.allowed_origins,
            allowed_methods: rule.allowed_methods,
            allowed_headers: rule.allowed_headers,
            max_age_seconds: rule.max_age_seconds,
            expose_allowed_headers: rule
                .exposed_headers
                .as_ref()
                .is_some_and(|headers| !headers.is_empty()),
            exposed_headers: rule.exposed_headers,
        }
    }
}

crate::model::wire::model! {
    @ private; @ true;
    struct VersioningState {
        enabled: bool => "versioning", "Enabled";
        status: String => "versioningStatus", "Status";
    }
}

crate::model::wire::model! {
    @ private; @ true;
    struct EncryptionState {
        enabled: Option<bool> => "encryption", "Enabled";
    }
}

#[derive(Serialize)]
struct Enabled {
    enable: bool,
}

#[derive(Serialize)]
struct Policy<'a> {
    policy: &'a str,
}

#[derive(Debug)]
pub(super) struct EncryptionMismatch;

impl crate::error::DetailValue for EncryptionMismatch {}

macro_rules! change_setting {
    ($(#[$doc:meta])* $method:ident, $public_name:literal, $input:ty, $output:ident, $read:ident, $method_verb:ident, $body:expr $(, $extra:ident)*) => {
        $(#[$doc])*
        pub async fn $method(
            &self,
            ctx: &RequestContext,
            input: $input,
        ) -> Result<$output, Failure<$output>> {
            crate::wire::product::exit::finish!($public_name, async {
                crate::wire::product::exit::record_origins!(self.session, input, $input; region, project_id, bucket $(, $extra)*);
                let operation = change($public_name, $read, &Method::$method_verb, Retry::Repeatable);
                let (input, body) = $body(input).map_err(|error| not_sent(*error))?;
                let mut evidence = self.write_evidence();
                let region = self
                    .bucket_region(
                        ctx,
                        operation.op,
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
                self.change_bucket_setting(ctx, operation, &target, body.as_ref(), &mut evidence)
                    .await
                    .map_err(change_failure)?;
                Ok($output {})
            })
        }
    };
}

#[expect(
    clippy::result_large_err,
    reason = "A write failure retains its dispatch state"
)]
impl Client {
    /// Reads the configured cross-origin rules for a bucket.
    pub async fn get_bucket_cors(
        &self,
        ctx: &RequestContext,
        input: GetBucketCORSInput,
    ) -> Result<GetBucketCORSOutput, Failure<GetBucketCORSOutput>> {
        crate::wire::product::exit::finish!("storage.GetBucketCORS", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetBucketCORSInput; region, project_id, bucket);
            self.get_bucket_setting(
                ctx,
                GET_CORS,
                (&input.region, &input.project_id, &input.bucket),
                cors,
            )
            .await
        })
    }

    /// Reads the bucket policy as JSON text.
    pub async fn get_bucket_policy(
        &self,
        ctx: &RequestContext,
        input: GetBucketPolicyInput,
    ) -> Result<GetBucketPolicyOutput, Failure<GetBucketPolicyOutput>> {
        crate::wire::product::exit::finish!("storage.GetBucketPolicy", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetBucketPolicyInput; region, project_id, bucket);
            self.get_bucket_setting(
                ctx,
                GET_POLICY,
                (&input.region, &input.project_id, &input.bucket),
                policy,
            )
            .await
        })
    }

    /// Reads whether versioning is enabled and its current status.
    pub async fn get_bucket_versioning(
        &self,
        ctx: &RequestContext,
        input: GetBucketVersioningInput,
    ) -> Result<GetBucketVersioningOutput, Failure<GetBucketVersioningOutput>> {
        crate::wire::product::exit::finish!("storage.GetBucketVersioning", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetBucketVersioningInput; region, project_id, bucket);
            self.get_bucket_setting(
                ctx,
                GET_VERSIONING,
                (&input.region, &input.project_id, &input.bucket),
                versioning,
            )
            .await
        })
    }

    /// Reads the default encryption state for future uploads.
    pub async fn get_bucket_encryption(
        &self,
        ctx: &RequestContext,
        input: GetBucketEncryptionInput,
    ) -> Result<GetBucketEncryptionOutput, Failure<GetBucketEncryptionOutput>> {
        crate::wire::product::exit::finish!("storage.GetBucketEncryption", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetBucketEncryptionInput; region, project_id, bucket_name);
            self.get_bucket_setting(
                ctx,
                GET_ENCRYPTION,
                (&input.region, &input.project_id, &input.bucket_name),
                encryption,
            )
            .await
        })
    }

    change_setting!(
        /// Removes all bucket CORS rules.
        delete_bucket_cors,
        "storage.DeleteBucketCORS",
        DeleteBucketCORSInput,
        DeleteBucketCORSOutput,
        GET_CORS,
        DELETE,
        |input| Ok::<_, Box<Error>>((input, None::<()>))
    );
    change_setting!(
        /// Removes the bucket policy.
        delete_bucket_policy,
        "storage.DeleteBucketPolicy",
        DeleteBucketPolicyInput,
        DeleteBucketPolicyOutput,
        GET_POLICY,
        DELETE,
        |input| Ok::<_, Box<Error>>((input, None::<()>))
    );
    change_setting!(
        /// Enables or suspends versioning.
        put_bucket_versioning,
        "storage.PutBucketVersioning",
        PutBucketVersioningInput,
        PutBucketVersioningOutput,
        GET_VERSIONING,
        PUT,
        |input: PutBucketVersioningInput| {
            let enable = input
                .enabled
                .ok_or_else(|| invalid_input("storage.PutBucketVersioning requires Enabled"))?;
            Ok::<_, Box<Error>>((input, Some(Enabled { enable })))
        },
        enabled
    );

    /// Replaces the bucket CORS rules.
    pub async fn put_bucket_cors(
        &self,
        ctx: &RequestContext,
        input: PutBucketCORSInput,
    ) -> Result<PutBucketCORSOutput, Failure<PutBucketCORSOutput>> {
        crate::wire::product::exit::finish!("storage.PutBucketCORS", async {
            crate::wire::product::exit::record_origins!(self.session, input, PutBucketCORSInput; region, project_id, bucket, rules);
            let body = cors_body(&input.rules).map_err(|error| not_sent(*error))?;
            let mut evidence = self.write_evidence();
            self.put_bucket_setting(
                ctx,
                PUT_CORS,
                (&input.region, &input.project_id, &input.bucket),
                &body,
                &mut evidence,
            )
            .await
            .map_err(change_failure)?;
            Ok(PutBucketCORSOutput {})
        })
    }

    /// Replaces the bucket policy with the supplied JSON document.
    pub async fn put_bucket_policy(
        &self,
        ctx: &RequestContext,
        input: PutBucketPolicyInput,
    ) -> Result<PutBucketPolicyOutput, Failure<PutBucketPolicyOutput>> {
        crate::wire::product::exit::finish!("storage.PutBucketPolicy", async {
            policy::check_policy(PUT_POLICY.op, &input.policy).map_err(|error| not_sent(*error))?;
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(
                &(
                    &input.region,
                    &input.project_id,
                    &input.bucket,
                    policy::origin_values(&input.policy),
                ),
                None,
            );
            let mut evidence = self.write_evidence();
            self.put_bucket_setting(
                ctx,
                PUT_POLICY,
                (&input.region, &input.project_id, &input.bucket),
                &Policy {
                    policy: &input.policy,
                },
                &mut evidence,
            )
            .await
            .map_err(change_failure)?;
            Ok(PutBucketPolicyOutput {})
        })
    }

    /// Sets and confirms the bucket's default encryption state.
    pub async fn put_bucket_encryption(
        &self,
        ctx: &RequestContext,
        input: PutBucketEncryptionInput,
    ) -> Result<PutBucketEncryptionOutput, Failure<PutBucketEncryptionOutput>> {
        crate::wire::product::exit::finish!("storage.PutBucketEncryption", async {
            crate::wire::product::exit::record_origins!(self.session, input, PutBucketEncryptionInput; region, project_id, bucket_name, enabled);
            let enabled = input.enabled.ok_or_else(|| {
                not_sent(*invalid_input(
                    "storage.PutBucketEncryption requires Enabled",
                ))
            })?;
            let mut evidence = self.write_evidence();
            let region = self
                .bucket_region(
                    ctx,
                    PUT_ENCRYPTION.op,
                    &input.region,
                    &input.project_id,
                    &input.bucket_name,
                    &mut evidence,
                )
                .await
                .map_err(|error| not_sent(*error))?;
            let target = BucketTarget {
                region: &region.region_id,
                sources: &region.sources,
                project: &input.project_id,
                bucket: &input.bucket_name,
            };
            self.set_bucket_encryption(ctx, &target, enabled, &mut evidence)
                .await
                .map_err(change_failure)?;
            Ok(PutBucketEncryptionOutput {})
        })
    }

    async fn get_bucket_setting<T: serde::Serialize>(
        &self,
        ctx: &RequestContext,
        read: Read,
        (region, project, bucket): (&str, &str, &str),
        decode: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<T, Failure<T>> {
        let mut evidence = self.bucket_evidence();
        let region = self
            .bucket_region(ctx, read.id, region, project, bucket, &mut evidence)
            .await
            .map_err(|error| read_failure(*error))?;
        let target = BucketTarget {
            region: &region.region_id,
            sources: &region.sources,
            project,
            bucket,
        };
        self.read_bucket_setting(ctx, read, &target, &mut evidence, decode)
            .await
            .map_err(|error| read_failure(*error))
    }

    async fn put_bucket_setting(
        &self,
        ctx: &RequestContext,
        change: Change,
        (region, project, bucket): (&str, &str, &str),
        body: &impl Serialize,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<()>> {
        let region = self
            .bucket_region(ctx, change.op, region, project, bucket, evidence)
            .await
            .map_err(|error| not_sent(*error))?;
        let target = BucketTarget {
            region: &region.region_id,
            sources: &region.sources,
            project,
            bucket,
        };
        self.change_bucket_setting(ctx, change, &target, Some(body), evidence)
            .await
            .map(drop)
    }

    async fn change_bucket_setting(
        &self,
        ctx: &RequestContext,
        change: Change,
        target: &BucketTarget<'_>,
        body: Option<&impl Serialize>,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Failure<()>> {
        match change
            .send_bucket(self, ctx, target.wire(&target.path()), body, evidence)
            .await
        {
            Ok(ack) => {
                ack.accepted(change.op, evidence, None)?;
                if change.op == PUT_ENCRYPTION.op {
                    ack.confirmation_sources(change.op)
                        .map_err(|error| sent(*error))
                } else {
                    Ok(SourceSet::default())
                }
            }
            Err(failure) => {
                let empty = match failure
                    .error()
                    .receipt_detail::<super::super::write_wire::EmptyWrite>()
                {
                    Ok(empty) => empty,
                    Err(crate::error::terminal::Refused) => {
                        let (error, _, dispatch) = failure.into_parts();
                        return Err(Failure::new(error.into_terminal(), None, dispatch));
                    }
                };
                if let Some(empty) = empty {
                    let mut sources = target.sources.clone();
                    sources.extend(&empty.0);
                    let probe = BucketTarget {
                        sources: &sources,
                        ..*target
                    };
                    match self
                        .probe_missing_bucket(ctx, &probe, change.op, evidence)
                        .await
                    {
                        Ok(Some(error)) => return Err(sent(error)),
                        Ok(None) => {}
                        Err(refusal) => {
                            let (error, partial, dispatch) = failure.into_parts();
                            return Err(Failure::new(
                                error.into_terminal().with_cause(*refusal),
                                partial,
                                dispatch,
                            ));
                        }
                    }
                }
                Err(failure)
            }
        }
    }

    pub(super) async fn set_bucket_encryption(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        enabled: bool,
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Failure<()>> {
        let acknowledgement = self
            .change_bucket_setting(
                ctx,
                PUT_ENCRYPTION,
                target,
                Some(&Enabled { enable: enabled }),
                evidence,
            )
            .await
            .map_err(|failure| {
                let (error, output, dispatch) = failure.into_parts();
                let error = if encryption_unknown(&error)
                    && dispatch == crate::WriteDispatch::MayHaveBeenSent
                {
                    let error = error.with_service_display();
                    let bucket = crate::go_text::go_quote(target.bucket);
                    let note = "the change may have happened; check with GetBucketEncryption";
                    let message =
                        format!("storage.PutBucketEncryption: bucket {bucket}: {note}: {error}");
                    bucket_recovery_diagnostic(error, note, &[&message, note], evidence)
                } else {
                    error
                };
                Failure::new(error, output, dispatch)
            })?;
        let mut sources = target.sources.clone();
        sources.extend(&acknowledgement);
        let confirmation = BucketTarget {
            sources: &sources,
            ..*target
        };
        let state = async {
            match GET_ENCRYPTION
                .bucket_source(
                    self,
                    ctx,
                    confirmation.wire(&confirmation.path()),
                    evidence,
                    BucketRead::Setting,
                    |reply, evidence| {
                        reply.require_success(GET_ENCRYPTION.id, evidence)?;
                        encryption(reply, evidence)
                    },
                )
                .await
            {
                Ok(state) => state.into_checked_parts(evidence),
                Err(error) => Err(self
                    .setting_read_error(ctx, GET_ENCRYPTION, &confirmation, evidence, error)
                    .await),
            }
        }
        .await
        .map_err(|cause| {
            let cause = cause.with_service_display();
            let bucket = crate::go_text::go_quote(target.bucket);
            let message = format!(
                "{ENCRYPTION_UNCONFIRMED}: bucket {bucket}: {ENCRYPTION_RECOVERY}: {cause}"
            );
            let fallback = format!("{ENCRYPTION_UNCONFIRMED}: {ENCRYPTION_RECOVERY}: {cause}");
            sent(bucket_recovery_diagnostic(
                Error::new(ErrorClass::NotSettled).with_cause(cause),
                ENCRYPTION_RECOVERY,
                &[&message, &fallback, ENCRYPTION_RECOVERY],
                evidence,
            ))
        })?;
        let (state, proof) = state;
        sources.extend(proof.sources().map_err(|error| sent(*error))?);
        if !decide_with_sources(evidence, &sources, |_| state.enabled == enabled)
            .map_err(|error| sent(*error))?
        {
            let bucket = crate::go_text::go_quote(target.bucket);
            let message = format!(
                "{ENCRYPTION_UNCONFIRMED}: bucket {bucket} did not match the requested state; {ENCRYPTION_RECOVERY}"
            );
            let fallback = format!(
                "{ENCRYPTION_UNCONFIRMED}: bucket did not match the requested state; {ENCRYPTION_RECOVERY}"
            );
            return Err(sent(bucket_recovery_diagnostic(
                Error::new(ErrorClass::NotSettled).with_outer_detail(EncryptionMismatch),
                ENCRYPTION_RECOVERY,
                &[&message, &fallback, ENCRYPTION_RECOVERY],
                evidence,
            )));
        }
        Ok(sources)
    }
}

pub(super) fn encryption_unknown(error: &Error) -> bool {
    if error.detail::<EncryptionMismatch>().is_some() {
        return false;
    }
    if error.has_identity(ErrorClass::NotSettled) {
        return true;
    }
    error.api_error().is_some_and(|api| !api.retryable() && (api.code() == "EmptyResponse" || matches!(api.observed_status(), None | Some(300..=399 | 500..=599 | 201..=203 | 205..=299))))
}

fn cors(reply: Envelope, evidence: &Evidence) -> Result<GetBucketCORSOutput, Box<Error>> {
    let invalid = || {
        invalid_response(
            GET_CORS.id,
            "the response's rules are not a list of CORS rules",
            evidence,
        )
    };
    let Some(raw) = reply.data() else {
        return Ok(GetBucketCORSOutput::default());
    };
    let mut data = decode_field::<CORSReply>(raw, FieldNames::Compatible).ok_or_else(invalid)?;
    if !data.redact(evidence) {
        return Err(invalid());
    }
    Ok(GetBucketCORSOutput {
        rules: data.rules.into_iter().map(CORSRule::from).collect(),
    })
}

fn policy(reply: Envelope, evidence: &Evidence) -> Result<GetBucketPolicyOutput, Box<Error>> {
    let mut policy = reply
        .data()
        .map_or(Some(String::new()), |raw| {
            serde_json::from_str(raw.get()).ok()
        })
        .ok_or_else(|| {
            invalid_response(
                GET_POLICY.id,
                "the policy in the response is not a JSON string",
                evidence,
            )
        })?;
    if !policy.redact(evidence) {
        return Err(invalid_response(
            GET_POLICY.id,
            "the policy in the response was withheld",
            evidence,
        ));
    }
    Ok(GetBucketPolicyOutput { policy })
}

fn versioning(
    reply: Envelope,
    evidence: &Evidence,
) -> Result<GetBucketVersioningOutput, Box<Error>> {
    let mut state = reply
        .data()
        .and_then(|raw| decode_field::<VersioningState>(raw, FieldNames::Compatible))
        .ok_or_else(|| {
            invalid_response(
                GET_VERSIONING.id,
                "the response has no versioning state",
                evidence,
            )
        })?;
    if !state.redact(evidence) {
        return Err(invalid_response(
            GET_VERSIONING.id,
            "the response has no versioning state",
            evidence,
        ));
    }
    Ok(GetBucketVersioningOutput {
        enabled: state.enabled,
        status: state.status,
    })
}

fn encryption(
    reply: Envelope,
    evidence: &Evidence,
) -> Result<GetBucketEncryptionOutput, Box<Error>> {
    let enabled = reply
        .data()
        .and_then(|raw| decode_field::<EncryptionState>(raw, FieldNames::Canonical))
        .and_then(|state| state.enabled)
        .ok_or_else(|| {
            invalid_response(
                GET_ENCRYPTION.id,
                "the response has no boolean encryption state",
                evidence,
            )
        })?;
    if evidence.text_reflects(if enabled { "true" } else { "false" }) {
        return Err(invalid_response(
            GET_ENCRYPTION.id,
            "the response has no boolean encryption state",
            evidence,
        ));
    }
    Ok(GetBucketEncryptionOutput { enabled })
}

fn change_failure<T>(failure: Failure<()>) -> Failure<T> {
    let (error, _, dispatch) = failure.into_parts();
    Failure::new(error, None, dispatch)
}

#[test]
fn policy_read_keeps_reserved_key_as_text() {
    for text in [
        r#"{"ordinary":1,"$serde_json::private::RawValue":2}"#,
        r#"{"ordinary":1}"#,
    ] {
        let body = serde_json::json!({"data": text}).to_string();
        let envelope: Envelope = serde_json::from_str(&body).unwrap();
        let output = policy(envelope, &Evidence::new()).unwrap();
        assert!(output.policy == text);
    }
}
