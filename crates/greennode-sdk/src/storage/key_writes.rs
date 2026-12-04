use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;

use super::key_write_models::*;
use super::reads::key_reflects;
use super::wire::key_diagnostics_clean;
use super::write_wire::{Change, Target, api, field_id, not_sent, sent, unsettled};
use super::{Client, S3Key};
use crate::wire::product::redirect::Retry;
use crate::wire::product::{evidence::Evidence, guard::SourceSet};
use crate::wire::strict_json::{Shape, ShapeField, validate_canonical_shape};
use crate::{Error, Failure, RecoveryAdvice, RequestContext, Secret, WriteDispatch};

const CREATE: &str = "storage.CreateS3Key";
const DELETE: &str = "storage.DeleteS3Key";
const ATTACH: &str = "storage.AttachS3Key";
const DETACH: &str = "storage.DetachS3Key";
const PRINCIPAL: &str = "storage.EnsureServiceAccountPrincipal";
const KEY_PATH: &str = "internal/v1/users/s3_keys";
const KEY_UNKNOWN: &str = "; a key may exist: compare the key list with a pre-create baseline and establish creation ownership before cleanup; unfamiliar keys alone never authorize deletion";
const ATTACH_UNKNOWN: &str = "; list the keys (list-s3-keys) and read SubUserID to see the state";

const KEY_SUCCESS: &[StatusCode] = &[StatusCode::OK, StatusCode::NO_CONTENT];
pub(super) const DELETE_KEY: Change = Change {
    op: DELETE,
    route: "internal/v1/users/s3_keys/{}",
    method: &Method::DELETE,
    retry: Retry::Repeatable,
    success: KEY_SUCCESS,
    sensitive: false,
};
pub(super) const ATTACH_KEY: Change = Change {
    op: ATTACH,
    route: "internal/v1/users/s3_keys/{}/attach",
    method: &Method::PUT,
    retry: Retry::Once,
    success: KEY_SUCCESS,
    sensitive: false,
};

pub(super) const ENSURE_PRINCIPAL: Change = Change {
    op: PRINCIPAL,
    route: "internal/v1/users/details",
    method: &Method::GET,
    retry: Retry::Repeatable,
    success: &[StatusCode::OK],
    sensitive: false,
};

#[expect(
    clippy::result_large_err,
    reason = "Write failures retain partial output and dispatch state"
)]
impl Client {
    /// Creates a project S3 key once and returns its one-time secret.
    pub async fn create_s3_key(
        &self,
        ctx: &RequestContext,
        input: CreateS3KeyInput,
    ) -> Result<CreateS3KeyOutput, Failure<CreateS3KeyOutput>> {
        crate::wire::product::exit::finish!("storage.CreateS3Key", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id);
            let mut evidence = self.write_evidence();
            field_id(CREATE, "ProjectID", &input.project_id, &evidence)
                .map_err(|error| not_sent(*error))?;
            let region = self
                .resolve_region(ctx, CREATE, &input.region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let operation = Change {
                op: CREATE,
                route: KEY_PATH,
                method: &Method::POST,
                retry: Retry::Once,
                success: &[StatusCode::OK, StatusCode::CREATED],
                sensitive: true,
            };
            let body = json!({ "projectId": input.project_id });
            let mut answer = operation
                .send(
                    self,
                    ctx,
                    Target::region(&region.region_id, &region.sources),
                    Some(&body),
                    &mut evidence,
                )
                .await
                .map_err(|failure| change_error(failure, operation, KEY_UNKNOWN, &evidence))?;
            let metadata = answer.key_metadata.take().unwrap_or(Ok(None));
            let Ok(key) = metadata else {
                let issued = answer.issued.filter(|_| answer.success == Some(true));
                return Err(unconfirmed_key(issued, &evidence));
            };
            if key.as_ref().is_some_and(|key| key_reflects(key, &evidence))
                || !key_diagnostics_clean(
                    answer.raw_code.as_deref(),
                    answer.code.as_deref(),
                    answer.error_msg.as_deref(),
                    &evidence,
                )
            {
                let issued = answer.issued.filter(|_| answer.success == Some(true));
                return Err(unconfirmed_key(issued, &evidence));
            }
            answer.accepted(CREATE, &evidence, None).map_err(convert)?;
            let (Some(mut key), Some(acknowledged)) = (key, answer.acknowledged) else {
                return Err(unconfirmed_key(answer.issued, &evidence));
            };
            if key.access_key.is_empty()
                || evidence.id_reflects(&input.project_id)
                || acknowledged.recheck(&evidence).is_err()
            {
                return Err(unconfirmed_key(answer.issued, &evidence));
            }
            key.project_id = input.project_id;
            let secret = answer
                .issued
                .filter(crate::wire::product::exit::private_safe)
                .unwrap_or_else(|| Secret::new(""));
            let Some(acknowledged) = acknowledged.detach() else {
                return Err(unconfirmed_key(Some(secret), &evidence));
            };
            let region_sources = region
                .sources
                .into_cached()
                .map_err(|_| unconfirmed_key(Some(secret.clone()), &evidence))?;
            let output = CreateS3KeyOutput {
                key,
                secret_key: secret,
                acknowledged,
                evidence: evidence.held(crate::wire::product::evidence::HeldRoles::All),
                client: self.clone(),
                region_id: region.region_id,
                region_sources,
            };
            if output.secret_key.expose_secret().is_empty() {
                let error = api(
                CREATE,
                None,
                "NoSecret",
                "storage.CreateS3Key: the key exists but is unusable; delete it with DeleteS3Key",
                &evidence,
            )
            .with_detail(NoSecret);
                return Err(Failure::new(
                    error,
                    Some(output),
                    WriteDispatch::MayHaveBeenSent,
                ));
            }
            Ok(output)
        })
    }

    /// Deletes a project S3 key.
    pub async fn delete_s3_key(
        &self,
        ctx: &RequestContext,
        input: DeleteS3KeyInput,
    ) -> Result<DeleteS3KeyOutput, Failure<DeleteS3KeyOutput>> {
        crate::wire::product::exit::finish!("storage.DeleteS3Key", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id, user_key_id);
            self.change_key(
                ctx,
                DELETE_KEY,
                (&input.region, &input.project_id, &input.user_key_id),
                None,
                None,
                &mut self.write_evidence(),
            )
            .await
            .map_err(convert)?;
            Ok(DeleteS3KeyOutput {})
        })
    }

    /// Restricts a key to the named service account.
    pub async fn attach_s3_key(
        &self,
        ctx: &RequestContext,
        input: AttachS3KeyInput,
    ) -> Result<AttachS3KeyOutput, Failure<AttachS3KeyOutput>> {
        crate::wire::product::exit::finish!("storage.AttachS3Key", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id, user_key_id, service_account_id);
            self.change_key(
                ctx,
                ATTACH_KEY,
                (&input.region, &input.project_id, &input.user_key_id),
                Some(&input.service_account_id),
                None,
                &mut self.write_evidence(),
            )
            .await
            .map_err(convert)?;
            Ok(AttachS3KeyOutput {})
        })
    }

    /// Removes the service account attachment from an S3 key.
    pub async fn detach_s3_key(
        &self,
        ctx: &RequestContext,
        input: DetachS3KeyInput,
    ) -> Result<DetachS3KeyOutput, Failure<DetachS3KeyOutput>> {
        crate::wire::product::exit::finish!("storage.DetachS3Key", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id, user_key_id);
            let change = Change {
                op: DETACH,
                route: "internal/v1/users/s3_keys/{}/detach",
                method: &Method::PUT,
                retry: Retry::Once,
                success: KEY_SUCCESS,
                sensitive: false,
            };
            self.change_key(
                ctx,
                change,
                (&input.region, &input.project_id, &input.user_key_id),
                None,
                None,
                &mut self.write_evidence(),
            )
            .await
            .map_err(convert)?;
            Ok(DetachS3KeyOutput {})
        })
    }

    /// Ensures the service account has a vStorage principal in the project.
    pub async fn ensure_service_account_principal(
        &self,
        ctx: &RequestContext,
        input: EnsureServiceAccountPrincipalInput,
    ) -> Result<EnsureServiceAccountPrincipalOutput, Failure<EnsureServiceAccountPrincipalOutput>>
    {
        crate::wire::product::exit::finish!("storage.EnsureServiceAccountPrincipal", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; region, project_id, service_account_id);
            let mut evidence = self.write_evidence();
            field_id(PRINCIPAL, "ProjectID", &input.project_id, &evidence)
                .map_err(|error| not_sent(*error))?;
            field_id(
                PRINCIPAL,
                "ServiceAccountID",
                &input.service_account_id,
                &evidence,
            )
            .map_err(|error| not_sent(*error))?;
            let region = self
                .resolve_region(ctx, PRINCIPAL, &input.region, &mut evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            let account = format!("sa-{}", input.service_account_id);
            let operation = ENSURE_PRINCIPAL;
            let target = Target {
                region: &region.region_id,
                sources: &region.sources,
                path: &[],
                query: &[
                    ("generated", "true"),
                    ("project_id", &input.project_id),
                    ("iam_account_id", &account),
                ],
            };
            let answer = operation
                .send(self, ctx, target, None, &mut evidence)
                .await
                .map_err(convert)?;
            answer
                .accepted(PRINCIPAL, &evidence, None)
                .map_err(convert)?;
            answer
                .principal
                .unwrap_or_else(|| decode_principal(None, &evidence))
                .map_err(sent)
        })
    }

    pub(super) async fn change_key(
        &self,
        ctx: &RequestContext,
        change: Change,
        path: (&str, &str, &str),
        account: Option<&str>,
        delivered: Option<&SourceSet>,
        evidence: &mut Evidence,
    ) -> Result<(), Failure<()>> {
        let (region, project_id, user_key_id) = path;
        field_id(change.op, "ProjectID", project_id, evidence).map_err(|error| not_sent(*error))?;
        field_id(change.op, "UserKeyID", user_key_id, evidence)
            .map_err(|error| not_sent(*error))?;
        if let Some(account) = account {
            field_id(change.op, "ServiceAccountID", account, evidence)
                .map_err(|error| not_sent(*error))?;
        }
        let resolved;
        let (region, sources) = if let Some(sources) = delivered {
            (region, sources)
        } else {
            resolved = self
                .resolve_region(ctx, change.op, region, evidence)
                .await
                .map_err(|error| not_sent(*error))?;
            (resolved.region_id.as_str(), &resolved.sources)
        };
        let body = match account {
            Some(account) => json!({ "projectId": project_id, "serviceAccountId": account }),
            None => json!({ "projectId": project_id }),
        };
        let target = Target {
            region,
            sources,
            path: &[user_key_id],
            query: &[],
        };
        let result = change.send(self, ctx, target, Some(&body), evidence).await;
        let answer = if change.op == ATTACH || change.op == DETACH {
            result.map_err(|failure| change_error(failure, change, ATTACH_UNKNOWN, evidence))?
        } else {
            result?
        };
        answer.accepted(change.op, evidence, None)
    }

    pub(super) fn write_evidence(&self) -> Evidence {
        let mut evidence = Evidence::for_write();
        evidence.absorb(self.session.configured_credentials());
        evidence
    }
}

/// Borrows the one-time secret when key creation could not be confirmed.
pub fn issued_s3_key_secret(failure: &Failure<CreateS3KeyOutput>) -> Option<&Secret> {
    failure.private_delivery()
}

pub(super) fn decode_created(raw: &serde_json::value::RawValue) -> Result<S3Key, ()> {
    #[derive(Deserialize)]
    struct Issued<'a> {
        #[serde(borrow, rename = "secretKey")]
        secret: Option<&'a serde_json::value::RawValue>,
    }
    const FIELDS: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "secretKey",
            shape: Shape::Any,
        },
        ShapeField {
            name: "userKeyId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "accessKey",
            shape: Shape::Any,
        },
        ShapeField {
            name: "projectId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "regionId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "userId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "subUserId",
            shape: Shape::Any,
        },
        ShapeField {
            name: "createdDate",
            shape: Shape::Any,
        },
        ShapeField {
            name: "status",
            shape: Shape::Any,
        },
    ]);
    let text = raw.get();
    validate_canonical_shape(text.as_bytes(), &FIELDS, text.len()).map_err(|_| ())?;
    let issued: Issued<'_> = serde_json::from_str(text).map_err(|_| ())?;
    if issued
        .secret
        .is_some_and(|secret| !secret.get().starts_with('"'))
    {
        return Err(());
    }
    serde_json::from_str(text).map_err(|_| ())
}

#[expect(
    clippy::result_large_err,
    reason = "The operation passes a typed SDK error into its failure"
)]
pub(super) fn decode_principal(
    raw: Option<&str>,
    evidence: &Evidence,
) -> Result<EnsureServiceAccountPrincipalOutput, Error> {
    #[derive(Deserialize)]
    struct Principal {
        #[serde(rename = "subUserId")]
        sub_user_id: Option<String>,
    }
    let sub_user_id = raw
        .and_then(|raw| serde_json::from_str::<Principal>(raw).ok())
        .and_then(|principal| principal.sub_user_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            api(
                PRINCIPAL,
                Some(200),
                "NoPrincipal",
                "the response had no subUserId; no principal was made",
                evidence,
            )
        })?;
    let valid = sub_user_id.split_once(':').is_some_and(|(user, rest)| {
        !user.is_empty()
            && rest
                .strip_prefix("sa-")
                .is_some_and(|name| !name.is_empty() && !name.contains(':'))
    });
    let principal_arn = format!("arn:aws:iam:::user/{sub_user_id}");
    if !valid || evidence.id_reflects(&sub_user_id) || evidence.text_reflects(&principal_arn) {
        return Err(api(
            PRINCIPAL,
            Some(200),
            "NotServiceAccountPrincipal",
            "the response subUserId is not a service account sub-user (not \"<user>:sa-<name>\"); it is not returned",
            evidence,
        ));
    }
    Ok(EnsureServiceAccountPrincipalOutput {
        sub_user_id,
        principal_arn,
    })
}

fn unconfirmed_key(issued: Option<Secret>, evidence: &Evidence) -> Failure<CreateS3KeyOutput> {
    let cause = api(
        CREATE,
        None,
        "InvalidResponse",
        "invalid key response; body withheld",
        evidence,
    );
    let failure = unsettled(
        CREATE,
        cause,
        None,
        KEY_UNKNOWN.trim_start_matches("; "),
        evidence,
    );
    match issued.filter(crate::wire::product::exit::private_safe) {
        Some(secret) => failure.with_private_delivery(secret),
        None => failure,
    }
}

fn convert<T>(failure: Failure<()>) -> Failure<T> {
    let (error, _, dispatch) = failure.into_parts();
    Failure::new(error, None, dispatch)
}

fn change_error<T>(
    failure: Failure<()>,
    change: Change,
    tip: &str,
    evidence: &Evidence,
) -> Failure<T> {
    let issued = failure.private_delivery().cloned();
    let (error, _, dispatch) = failure.into_parts();
    let advice = error
        .api_error()
        .filter(|api| {
            dispatch == WriteDispatch::MayHaveBeenSent
                && !api.retryable()
                && api.observed_response_status().is_none_or(|status| {
                    status >= 500
                        || ((200..300).contains(&status)
                            && StatusCode::from_u16(status)
                                .is_ok_and(|status| !change.success.contains(&status)))
                        || api.code() == "EmptyResponse"
                })
        })
        .map(|api| {
            let message = if api.message().is_empty() {
                "request failed"
            } else {
                api.message()
            };
            let uncertainty = if change.op != CREATE && !message.contains("may have happened") {
                "; the change may have happened"
            } else {
                ""
            };
            format!("{message}{uncertainty}{tip}")
        });
    let error = match advice {
        Some(advice) if !evidence.text_reflects(&advice) => {
            error.with_outer_detail(RecoveryAdvice::new(&advice))
        }
        _ => error,
    };
    let failure = Failure::new(error, None, dispatch);
    match issued.filter(crate::wire::product::exit::private_safe) {
        Some(secret) => failure.with_private_delivery(secret),
        None => failure,
    }
}
