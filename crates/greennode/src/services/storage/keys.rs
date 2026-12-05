use std::{cell::OnceCell, path::Path};

use clap::ArgMatches;
use greennode_sdk::storage::{
    AttachS3KeyInput, CreateS3KeyInput, DeleteS3KeyInput, DetachS3KeyInput,
    EnsureServiceAccountPrincipalInput, NoSecret, issued_s3_key_secret,
};
use greennode_sdk::{Config, RequestContext, Secret};
use serde::Serialize;

use crate::cli::dispatch::{ExecutionResult, FutureResult, LocalError, OperationFailure};
use crate::cli::{render, secret_file};

use super::*;

const KEY: Field = field("user-key-id", "string", true);
const ACCOUNT: Field = field("service-account-id", "string", true);
const OPTIONAL_ACCOUNT: Field = field("service-account-id", "string", false);
const SECRET_FILE: Field = secret_file::FLAG;

#[derive(Default)]
struct Input {
    region: String,
    project_id: String,
    user_key: String,
    account: String,
    delivery: OnceCell<CreateDelivery>,
}

struct CreateDelivery {
    path: String,
    account: String,
    destination: secret_file::Destination,
}

macro_rules! string_field {
    ($name:literal, $flag:ident, $field:ident, $required:expr) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$field = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.$field = flags.get_one::<String>($flag.name).ok_or(())?.clone();
                Ok(())
            }),
            requirement: $required,
        }
    };
}

const PROJECT_FIELD: InputField<Input> = InputField {
    json_name: "ProjectID",
    flag: None,
    secret: false,
    nullable: false,
    set_json: crate::cli::input::JsonSetter::Value(|input, value| {
        input.project_id = value.as_str().ok_or(())?.to_owned();
        Ok(())
    }),
    set_flag: None,
    requirement: Requirement::Nonzero(|input| !input.project_id.is_empty()),
};
const KEY_FIELD: InputField<Input> = string_field!(
    "UserKeyID",
    KEY,
    user_key,
    Requirement::Nonzero(|input| !input.user_key.is_empty())
);
const ACCOUNT_FIELD: InputField<Input> = string_field!(
    "ServiceAccountID",
    ACCOUNT,
    account,
    Requirement::Nonzero(|input| !input.account.is_empty())
);

const fn write_input(fields: &'static [InputField<Input>]) -> InputDescriptor<Input> {
    InputDescriptor {
        project_binding: Some(("ProjectID", |input, value| input.project_id = value.into())),
        ..descriptor(Input::default, fields)
    }
}

const KEY_INPUT: InputDescriptor<Input> = write_input(&[region!(), PROJECT_FIELD, KEY_FIELD]);
const ATTACH_INPUT: InputDescriptor<Input> =
    write_input(&[region!(), PROJECT_FIELD, KEY_FIELD, ACCOUNT_FIELD]);
const PRINCIPAL_INPUT: InputDescriptor<Input> =
    write_input(&[region!(), PROJECT_FIELD, ACCOUNT_FIELD]);
const CREATE_INPUT: InputDescriptor<Input> = InputDescriptor {
    guard: Some(check_create),
    ..write_input(&[region!(), PROJECT_FIELD])
};

fn check_create(input: &Input, matches: &ArgMatches) -> Result<(), InputError> {
    let path = matches
        .get_one::<String>(SECRET_FILE.name)
        .cloned()
        .unwrap_or_default();
    let destination = secret_file::Destination::check(Path::new(&path))?;
    let account = matches
        .get_one::<String>(OPTIONAL_ACCOUNT.name)
        .cloned()
        .unwrap_or_default();
    if matches.value_source(OPTIONAL_ACCOUNT.name) == Some(clap::parser::ValueSource::CommandLine)
        && (account.is_empty()
            || !account
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    {
        return Err(InputError(
            "--service-account-id must be a service account ID of letters, digits, and hyphens",
        ));
    }
    input
        .delivery
        .set(CreateDelivery {
            path,
            account,
            destination,
        })
        .map_err(|_| InputError("--secret-file destination already checked"))
}

macro_rules! write {
    ($name:literal, $sdk:literal, $help:literal, $kind:expr, $input:ident, $exec:ident, $flags:expr, $extra:expr, $notes:expr) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: None,
            presence_required_fields: &[],
            inherited_bindings: &[PROJECT],
            kind: $kind,
            flags: $flags,
            json_fields: &[REGION],
            extra_flags: $extra,
            notes: $notes,
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation, operation, matches, &$input, $exec,
                ))
            })),
        }
    };
}

pub(super) const ATTACH: Operation = write!(
    "attach-s3-key",
    "storage.AttachS3Key",
    "Attach S3 key",
    Kind::DestructiveWrite,
    ATTACH_INPUT,
    attach,
    &[KEY, ACCOUNT],
    &[],
    &[
        "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Needs `--yes`: the key loses its creator's rights on every bucket and acts as the service account, whose rights come only from bucket policies that name its principal (see ensure-service-account-principal), so a running app that uses the key can lose access. `--service-account-id` is the IAM service account ID as iam list-service-accounts prints it, without the `sa-` prefix. An attached key still lists the project's buckets and creates buckets whatever the bucket policies say. The data plane follows within 3 seconds. The server refuses with error code `114` (exit 1) and says why: the key is already attached with this service account, or with another one (checked first, so any attach of an attached key gives one of these), `StatusCode=404` for an unknown service account, or `S3 key not found`. The call is sent once and never retried. If it fails with a 5xx or a network error, the message says the change may have happened: run list-s3-keys and read `SubUserID`, which is empty for an unrestricted key. A rerun that answers \"already attached with this service account\" means the first try took effect."
    ]
);
pub(super) const DETACH: Operation = write!(
    "detach-s3-key",
    "storage.DetachS3Key",
    "Detach S3 key",
    Kind::DestructiveWrite,
    KEY_INPUT,
    detach,
    &[KEY],
    &[],
    &[
        "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Needs `--yes`: the key has its creator's rights on every bucket of the project again, at once. The server refuses a key that is not attached with error code `114` (exit 1) and the message `This S3 key is not attached to any service account.`; an unknown key is `S3 key not found`. The call is sent once and never retried. If it fails with a 5xx or a network error, the message says the change may have happened: run list-s3-keys and read `SubUserID`. A rerun that answers \"not attached\" means the first try took effect."
    ]
);
pub(super) const DELETE: Operation = write!(
    "delete-s3-key",
    "storage.DeleteS3Key",
    "Delete S3 key",
    Kind::DestructiveWrite,
    KEY_INPUT,
    delete,
    &[KEY],
    &[],
    &[
        "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Needs `--yes`: a deleted key stops working at once and cannot be restored. The server answers success for a `UserKeyID` it does not know, and refuses a repeat delete of a deleted key with error code `114` (exit 1)."
    ]
);
pub(super) const PRINCIPAL: Operation = write!(
    "ensure-service-account-principal",
    "storage.EnsureServiceAccountPrincipal",
    "Ensure service account principal",
    Kind::Write,
    PRINCIPAL_INPUT,
    principal,
    &[ACCOUNT],
    &[],
    &[
        "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. `--service-account-id` is the IAM service account ID as iam list-service-accounts prints it, without the `sa-` prefix. Makes the service account's storage sub-user if it does not exist and prints `SubUserID` and `PrincipalARN`, the value a bucket policy puts in its `Principal`. It is a write, so a read-only profile refuses it with exit 2 before any request. It needs no `--yes`: a repeat returns the same sub-user, and the sub-user costs nothing and has no rights until a bucket policy names it. The console API cannot delete a sub-user. It is named from the service account's name, not its ID, so a new service account with the name of a deleted one may get the same principal and inherit any bucket policy that still names it: remove a service account from its bucket policies before deleting it. A response whose sub-user is not a service account's (no `:sa-` segment) is refused with error code `NotServiceAccountPrincipal` (exit 1) and prints nothing, so an IAM user's own principal never reaches a policy."
    ]
);
pub(super) const CREATE: Operation = write!(
    "create-s3-key",
    "storage.CreateS3Key",
    "Create S3 key",
    Kind::Write,
    CREATE_INPUT,
    create,
    &[],
    &[SECRET_FILE, OPTIONAL_ACCOUNT],
    &[
        "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`. Needs `--secret-file <path>`: the server returns the secret once, and the command writes it only to that file, at mode 0600, in the AWS shared credentials format (`[default]` with `aws_access_key_id` and `aws_secret_access_key`), which rclone and the AWS CLI read through `AWS_SHARED_CREDENTIALS_FILE`. The file holds no region or endpoint. The path must not exist, symlink included, and its directory must exist; both are checked before any request. The printed `SecretKey` is always `[redacted]` and `SecretFile` names the path. If writing the file fails, or the response holds no secret, the command deletes the new key and exits 1 with error code `SecretFileFailed`; if that delete also fails, the message names the key by its ID so it can be deleted with delete-s3-key. A key counts as deleted only when the delete succeeds or answers HTTP 200 with envelope code `114`; a 404, a redirect or any other failure is reported as a failed delete, and no second delete is sent. If the create fails in a way that may have reached the server, the message says a key may exist: compare a pre-create key baseline and establish creation ownership before cleanup. An unfamiliar `UserKeyID` alone never authorizes deletion. With `--service-account-id <id>` the command creates the key, attaches it to that service account, and only then writes the secret file, so a secret for an unrestricted key never reaches disk. `--service-account-id` is the IAM service account ID as iam list-service-accounts prints it, without the `sa-` prefix. It is checked before any request and needs no `--yes`, since the key is new. If the attach fails for any reason, a 5xx included, the command deletes the key, writes no file, and exits 1 with the attach's error code; if that delete also fails, the message names the key by its ID. The printed `SubUserID` stays empty because it comes from the create response, and `ServiceAccountID` names the account; list-s3-keys shows the attach as `SubUserID`. An attached key still lists the project's buckets and creates buckets whatever the bucket policies say. Set up one bucket in this order: create the bucket, create the service account, run ensure-service-account-principal, write a bucket policy that allows the `PrincipalARN`, then run this command with `--service-account-id`. Without the flag the key has the IAM user's rights on every bucket. A key not attached to a service account has the rights of the IAM user that made it on every bucket of the project. Make keys only with an IAM user scoped to vStorage. A project holds at most ten keys."
    ]
);

fn delete<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut sdk = DeleteS3KeyInput::new(&input.project_id, &input.user_key);
        sdk.region.clone_from(&input.region);
        dispatch::project_result(
            Client::new(config).delete_s3_key(ctx, sdk).await,
            std::convert::identity,
        )
    })
}

fn attach<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut sdk = AttachS3KeyInput::new(&input.project_id, &input.user_key, &input.account);
        sdk.region.clone_from(&input.region);
        dispatch::project_result(
            Client::new(config).attach_s3_key(ctx, sdk).await,
            std::convert::identity,
        )
    })
}

fn detach<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut sdk = DetachS3KeyInput::new(&input.project_id, &input.user_key);
        sdk.region.clone_from(&input.region);
        dispatch::project_result(
            Client::new(config).detach_s3_key(ctx, sdk).await,
            std::convert::identity,
        )
    })
}

fn principal<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut sdk = EnsureServiceAccountPrincipalInput::new(&input.project_id, &input.account);
        sdk.region.clone_from(&input.region);
        dispatch::project_result(
            Client::new(config)
                .ensure_service_account_principal(ctx, sdk)
                .await,
            std::convert::identity,
        )
    })
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct StoredKey<'a> {
    #[serde(rename = "UserKeyID")]
    user_key_id: &'a str,
    access_key: &'a str,
    #[serde(rename = "ProjectID")]
    project_id: &'a str,
    #[serde(rename = "RegionID")]
    region_id: &'a str,
    #[serde(rename = "UserID")]
    user_id: &'a str,
    #[serde(rename = "SubUserID")]
    sub_user_id: &'a str,
    created_date: &'a str,
    status: i64,
    secret_key: &'a Secret,
    #[serde(rename = "SecretFile")]
    path: &'a str,
    #[serde(rename = "ServiceAccountID")]
    account: &'a str,
}

fn delivery_error(message: String) -> LocalError {
    LocalError {
        code: "SecretFileFailed",
        message: message.into(),
        exit: 1,
    }
}

fn create<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let client = Client::new(config);
        let delivery = input
            .delivery
            .get()
            .ok_or_else(|| secret_file::failure("secret file destination unavailable"))?;
        let destination = &delivery.destination;
        let mut sdk = CreateS3KeyInput::new(&input.project_id);
        sdk.region.clone_from(&input.region);
        let mut output = match client.create_s3_key(ctx, sdk).await {
            Ok(output) => output,
            Err(failure) => {
                if let Some(secret) = issued_s3_key_secret(&failure) {
                    let message = if !delivery.account.is_empty() {
                        "S3 key creation is unconfirmed. Attachment could not be confirmed and no secret file was written. Reconcile with list-s3-keys."
                    } else if destination.write(secret).is_ok() {
                        "S3 key creation is unconfirmed. The secret was saved to --secret-file. The file cannot be used as AWS credentials. Reconcile with list-s3-keys."
                    } else {
                        "S3 key creation is unconfirmed. The secret file could not be written. Reconcile with list-s3-keys."
                    };
                    return Err(LocalError {
                        code: "NotSettled",
                        message: message.into(),
                        exit: 1,
                    }
                    .into());
                }
                let (error, partial, dispatch) = failure.into_parts();
                if error.detail::<NoSecret>().is_some()
                    && let Some(mut output) = partial
                {
                    let deleted = output.discard_after_delivery_failure().await;
                    let key = output.redact_reflections(&output.key().user_key_id);
                    let message = if deleted {
                        format!(
                            "s3 key {key} was created but the response held no secret; no file was written; the key was deleted"
                        )
                    } else {
                        format!("s3 key {key} exists and could not be deleted; delete it manually")
                    };
                    return Err(delivery_error(message).into());
                }
                return Err(OperationFailure {
                    error,
                    partial: None,
                    dispatch,
                    query_partial: false,
                }
                .into());
            }
        };
        if !delivery.account.is_empty()
            && let Err(failure) = output.attach_for_delivery(ctx, &delivery.account).await
        {
            let (error, _, dispatch) = failure.into_parts();
            return Err(OperationFailure {
                error,
                partial: None,
                dispatch,
                query_partial: false,
            }
            .into());
        }
        let access = &output.key().access_key;
        let secret = output.secret_key().expose_secret();
        let content = Secret::new(format!(
            "[default]\naws_access_key_id = {access}\naws_secret_access_key = {secret}\n"
        ));
        if access.contains(['\r', '\n'])
            || secret.contains(['\r', '\n'])
            || destination.write(&content).is_err()
        {
            let deleted = output.discard_after_delivery_failure().await;
            let id = output.redact_reflections(&output.key().user_key_id);
            let message = if deleted {
                format!(
                    "s3 key {id} was created but the secret file could not be written; the key was deleted"
                )
            } else {
                format!("s3 key {id} exists and could not be deleted; delete it manually")
            };
            return Err(delivery_error(message).into());
        }
        Ok(Some(render::project(&StoredKey {
            user_key_id: &output.key().user_key_id,
            access_key: &output.key().access_key,
            project_id: &output.key().project_id,
            region_id: &output.key().region_id,
            user_id: &output.key().user_id,
            sub_user_id: &output.key().sub_user_id,
            created_date: &output.key().created_date,
            status: output.key().status,
            secret_key: output.secret_key(),
            path: output.redact_reflections(&delivery.path),
            account: output.redact_reflections(&delivery.account),
        })))
    })
}
