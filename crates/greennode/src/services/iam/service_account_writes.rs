use std::cell::OnceCell;
use std::path::Path;
use std::sync::Arc;

use clap::ArgMatches;
use greennode_sdk::iam as sdk;
use greennode_sdk::{Config, Failure, RecoveryAdvice, RequestContext, Secret};
use serde::Serialize;

use super::{
    DESCRIPTION, OPTIONAL_DESCRIPTION, REQUIRED_NAME, SERVICE_ACCOUNT_ID, check_input_source, flag,
};
use crate::cli::dispatch::{
    self, ExecutionFailure, ExecutionResult, FutureResult, LocalError, OperationFailure,
};
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation};
use crate::cli::{render, secret_file};

const LIFE_SPAN: Field = flag("access-token-life-span", "*int", false);
const LIFE_SPAN_FIELD: InputField<sdk::UpdateServiceAccountInput> = InputField {
    json_name: "AccessTokenLifeSpan",
    flag: Some(LIFE_SPAN),
    secret: false,
    nullable: true,
    set_json: crate::cli::input::JsonSetter::Value(|input, value| {
        input.access_token_life_span = if value.is_null() {
            None
        } else {
            Some(value.as_i64().ok_or(())?)
        };
        Ok(())
    }),
    set_flag: Some(|input, matches| {
        input.access_token_life_span = matches.get_one::<i64>(LIFE_SPAN.name).copied();
        Ok(())
    }),
    requirement: Requirement::Optional,
};

pub(super) const UPDATE: Operation = operation!(
    Write; UpdateServiceAccountInput, || sdk::UpdateServiceAccountInput::new(""), update_service_account,
    "update-service-account", "UpdateServiceAccount", "Update an IAM service account",
    Some("greennode iam update-service-account --service-account-id <service-account-id>"),
    &["Guard reads may run. Refuses before sending the mutation with error code SelfChange when the service account is the caller's own token, or the caller's own type is a service account (every service account target is refused then, not only the caller's own ID), and PrivilegedChange when the target holds a policy that grants an IAM write right; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off. Accepted updates whose response handling or confirmation fails return partial output with NotSettled. Check settlement before nested HTTP or context errors, and read the account before another write."], [
        SERVICE_ACCOUNT_ID => required_string!(sdk::UpdateServiceAccountInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
        OPTIONAL_DESCRIPTION => string_field!(sdk::UpdateServiceAccountInput, description, OPTIONAL_DESCRIPTION, "Description", Requirement::Optional, Some),
        LIFE_SPAN => LIFE_SPAN_FIELD,
    ]
);

#[derive(Default)]
struct Input {
    name: String,
    description: String,
    id: String,
    path: String,
    destination: OnceCell<Arc<secret_file::Destination>>,
}

const SECRET_FILE: Field = secret_file::FLAG;
const SECRET_PATH: InputField<Input> = InputField {
    json_name: "SecretFile",
    flag: Some(SECRET_FILE),
    secret: false,
    nullable: false,
    set_json: crate::cli::input::JsonSetter::Value(|_, _| Err(())),
    set_flag: Some(|input, matches| {
        input.path = matches
            .get_one::<String>(SECRET_FILE.name)
            .ok_or(())?
            .clone();
        Ok(())
    }),
    requirement: Requirement::Optional,
};

const CREATE_INPUT: InputDescriptor<Input> = InputDescriptor {
    defaults: Input::default,
    fields: &[
        required_string!(Input, name, REQUIRED_NAME, "Name"),
        string_field!(
            Input,
            description,
            DESCRIPTION,
            "Description",
            Requirement::Optional
        ),
        SECRET_PATH,
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_input_source),
    guard: Some(check_destination),
};

const RESET_INPUT: InputDescriptor<Input> = InputDescriptor {
    fields: &[
        required_string!(Input, id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
        SECRET_PATH,
    ],
    ..CREATE_INPUT
};

pub(super) const CREATE: Operation = Operation {
    name: "create-service-account",
    sdk_operation: "iam.CreateServiceAccount",
    short_help: "Create an IAM service account",
    kind: Kind::Write,
    flags: &[REQUIRED_NAME, DESCRIPTION],
    json_fields: &[],
    extra_flags: &[SECRET_FILE],
    notes: &[
        "Needs a new --secret-file path, including no existing symlink. The client secret is returned once and saved at mode 0600; printed ClientSecret is redacted. Persist every non-empty secret before handling an SDK error. A failed confirmation retains the attributable create ID and secret. A missing, invalid, or unsafe create ID returns WriteError::CreateUnconfirmed with the secret retained and an empty ID, which grants no cleanup authority. Dependent reads withhold captures and reject credential reflections. After secret-file failure, cleanup retains the issued secret and accumulated credentials as private values through every guard and request. Cleanup messages omit IDs because credentials can refresh during cleanup. For SDK cleanup, use `created.cleanup_input()` with `delete_service_account` when the create returned a verified ID. Missing secrets return WriteError::NoSecret. The create sends once; reconcile with list-service-accounts before another create. A name match alone never proves ownership. Recover ClientID for a safe create ID with get-service-account --service-account-id <id>, never another create. Configure a fresh profile using client_id and stdin-only client_secret, then set read_only last; see [Configuration](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/Configuration.md#service-account-profile).",
    ],
    example: Some("greennode iam create-service-account --name <name> --secret-file <secret-file>"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    handler: Some(Handler::new(
        &CREATE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management(
                invocation,
                operation,
                matches,
                &CREATE_INPUT,
                create,
            ))
        },
    )),
};

pub(super) const RESET: Operation = Operation {
    name: "reset-service-account-secret",
    sdk_operation: "iam.ResetServiceAccountSecret",
    short_help: "Rotate an IAM service-account secret",
    kind: Kind::DestructiveWrite,
    flags: &[SERVICE_ACCOUNT_ID],
    notes: &[
        "Needs --secret-file <path>, checked the same way as create-service-account: must not already exist, symlink included, checked before any request. The previous secret stops working for new exchanges when the reset request lands; if the response then holds no client secret at all, or if writing --secret-file fails, there is no way to get it back, so the command exits 1 with error code SecretFileFailed naming the service account and telling the caller to run reset-service-account-secret again, rather than deleting anything. Never retried after a failure that may have already reached the server: no read shows whether the secret changed, so treat the previous secret as replaced. Replace the protected credentials, rebuild configs, and restart consumers. Old issued tokens and cache entries may survive; reset does not promise immediate token revocation or automatic cache purging. A read_only profile needs a trusted editor or provisioner for rotation.",
        "Guard reads may run. Refuses before sending the mutation with error code SelfChange when the service account is the caller's own token, or the caller's own type is a service account (every service account target is refused then, not only the caller's own ID), and PrivilegedChange when the target holds a policy that grants an IAM write right; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off.",
    ],
    example: Some(
        "greennode iam reset-service-account-secret --service-account-id <service-account-id> --secret-file <secret-file> --yes",
    ),
    handler: Some(Handler::new(
        &RESET_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management(
                invocation,
                operation,
                matches,
                &RESET_INPUT,
                reset,
            ))
        },
    )),
    ..CREATE
};

fn check_destination(input: &Input, _: &ArgMatches) -> Result<(), InputError> {
    let destination = secret_file::Destination::check(Path::new(&input.path))?;
    input
        .destination
        .set(Arc::new(destination))
        .map_err(|_| InputError("--secret-file destination was already checked"))
}

#[derive(Serialize)]
struct Created<'a> {
    #[serde(rename = "ServiceAccount")]
    account: &'a sdk::ServiceAccount,
    #[serde(rename = "ClientSecret")]
    secret: &'a Secret,
    #[serde(rename = "SecretFile")]
    path: &'a str,
}

#[derive(Serialize)]
struct Rotated<'a> {
    #[serde(rename = "ClientSecret")]
    secret: &'a Secret,
    #[serde(rename = "SecretFile")]
    path: &'a str,
}

fn create<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let client = sdk::Client::new(config);
        let mut request = sdk::CreateServiceAccountInput::new(&input.name);
        request.description.clone_from(&input.description);
        match client.create_service_account(ctx, request).await {
            Ok(output) => {
                let secret = output
                    .client_secret()
                    .ok_or_else(|| secret_file::failure("create response held no client secret"))?;
                save_created(&client, input, secret, output.cleanup_input()).await?;
                Ok(Some(render::project(&Created {
                    account: &output.service_account,
                    secret,
                    path: output.redact_reflections(&input.path),
                })))
            }
            Err(failed) => {
                if let Some(secret) = sdk::issued_service_account_secret(&failed) {
                    let cleanup = sdk::failed_service_account_cleanup(&failed);
                    let attributable = cleanup.is_some();
                    save_created(&client, input, secret, cleanup).await?;
                    let path = sdk::redact_failed_service_account_create(&failed, &input.path);
                    let message = match failed.partial().filter(|_| attributable) {
                        Some(partial) => format!(
                            "service account {} was created and its secret saved to {path}, but the read to confirm it failed; run list-service-accounts to check it: iam: created but not confirmed by a read",
                            partial.service_account.id
                        ),
                        None => format!(
                            "create identity and ownership are unproven; secret saved to {path}; reconcile with list-service-accounts before any cleanup: iam: created but not confirmed by a read"
                        ),
                    };
                    return Err(local_failure("RequestFailed", message).into());
                }
                if matches!(
                    failed.error().detail::<sdk::WriteError>(),
                    Some(sdk::WriteError::NoSecret | sdk::WriteError::CreateUnconfirmed)
                ) {
                    let id = failed
                        .partial()
                        .map_or("", |partial| partial.service_account.id.as_str());
                    return Err(local_failure("SecretFileFailed", format!("service account {id} was created but the response held no client secret; no file was written; run reset-service-account-secret to get one")).into());
                }
                Err(operation_failure(failed))
            }
        }
    })
}

fn reset<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let request = sdk::ResetServiceAccountSecretInput::new(&input.id);
        let output = match sdk::Client::new(config)
            .reset_service_account_secret(ctx, request)
            .await
        {
            Ok(output) => output,
            Err(failed)
                if failed.error().detail::<sdk::WriteError>()
                    == Some(&sdk::WriteError::NoSecret) =>
            {
                let message = failed.error().detail::<RecoveryAdvice>().map_or(
                    "reset response held no client secret",
                    RecoveryAdvice::message,
                );
                return Err(local_failure("SecretFileFailed", message.to_owned()).into());
            }
            Err(failed) => {
                if let Some(secret) = sdk::issued_reset_service_account_secret(&failed)
                    && !persist(input, secret).await
                {
                    return Err(local_failure("SecretFileFailed", "could not write --secret-file; reset is unconfirmed and the issued secret could not be saved".to_owned()).into());
                }
                return Err(operation_failure(failed));
            }
        };
        let secret = output.client_secret();
        if !persist(input, secret).await {
            let id = output.redact_account_id(&input.id);
            let message = format!(
                "could not write --secret-file: secret file could not be saved; the service account {id} secret was already reset and cannot be recovered here; run reset-service-account-secret again"
            );
            return Err(local_failure("SecretFileFailed", message).into());
        }
        Ok(Some(render::project(&Rotated {
            secret,
            path: output.redact_reflections(&input.path),
        })))
    })
}

async fn persist(input: &Input, secret: &Secret) -> bool {
    let Some(destination) = input.destination.get().cloned() else {
        return false;
    };
    let secret = secret.clone();
    tokio::task::spawn_blocking(move || destination.write(&secret))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn save_created(
    client: &sdk::Client,
    input: &Input,
    secret: &Secret,
    cleanup: Option<sdk::DeleteServiceAccountInput>,
) -> Result<(), LocalError> {
    if persist(input, secret).await {
        return Ok(());
    }
    let Some(cleanup) = cleanup else {
        return Err(secret_file::failure(
            "could not write --secret-file; create identity and ownership are unproven; no cleanup was attempted; reconcile with list-service-accounts before any deletion",
        ));
    };
    let (cleanup_ctx, _) = RequestContext::new();
    let removed = match client.delete_service_account(&cleanup_ctx, cleanup).await {
        Ok(_) => true,
        Err(failed) => {
            failed.write_dispatch() == greennode_sdk::WriteDispatch::MayHaveBeenSent
                && greennode_sdk::confirms_absence(
                    failed.error(),
                    "iam.DeleteServiceAccount",
                    "DELETE",
                    "accounts-api/v1/service-accounts/{}",
                )
        }
    };
    let message = if removed {
        "could not write --secret-file; the new service account was deleted"
    } else {
        "could not write --secret-file; cleanup could not be confirmed; reconcile ownership with list-service-accounts before any deletion"
    };
    Err(secret_file::failure(message))
}

pub(super) fn local_failure(code: &'static str, message: String) -> LocalError {
    LocalError {
        code,
        message: message.into(),
        exit: 1,
    }
}

pub(super) fn operation_failure<T>(failure: Failure<T>) -> ExecutionFailure {
    let (error, _, dispatch) = failure.into_parts();
    OperationFailure {
        error,
        partial: None,
        dispatch,
        query_partial: false,
    }
    .into()
}

#[cfg(all(test, unix))]
mod tests;
