use std::{cell::OnceCell, path::Path, sync::Arc};

use clap::{ArgMatches, parser::ValueSource};
use greennode_sdk::iam as sdk;
use greennode_sdk::{Config, ErrorClass, RecoveryAdvice, RequestContext, Secret};
use serde::Serialize;

use super::{USER_ID, check_input_source, flag};
use crate::cli::dispatch::{self, ExecutionResult, FutureResult};
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation};
use crate::cli::{password, render, secret_file};

const USERNAME: Field = flag("username", "string", true);
const PASSWORD_LENGTH: Field = flag("password-length", "int", false);
const SECRET_FILE: Field = Field {
    required: false,
    ..secret_file::FLAG
};
const METHOD: Field = flag("method", "string", true);

#[derive(Default)]
struct Input {
    operand: String,
    password: Option<Secret>,
    path: String,
    password_length: i64,
    destination: OnceCell<Arc<secret_file::Destination>>,
}

const SECRET_PATH: InputField<Input> = InputField {
    json_name: "SecretFile",
    flag: Some(SECRET_FILE),
    secret: false,
    nullable: false,
    set_json: crate::cli::input::JsonSetter::Value(|_, _| Err(())),
    set_flag: Some(|input, flags| {
        input.path = flags.get_one::<String>(SECRET_FILE.name).ok_or(())?.clone();
        Ok(())
    }),
    requirement: Requirement::Optional,
};

const PRIVATE_PASSWORD: InputField<Input> = InputField {
    json_name: "Password",
    flag: None,
    secret: true,
    nullable: false,
    set_json: crate::cli::input::JsonSetter::Value(|_, _| Err(())),
    set_flag: None,
    requirement: Requirement::Optional,
};

const CREATE_INPUT: InputDescriptor<Input> = InputDescriptor {
    defaults: Input::default,
    fields: &[
        required_string!(Input, operand, USERNAME, "Username"),
        int_field!(Input, password_length, PASSWORD_LENGTH, "PasswordLength"),
        PRIVATE_PASSWORD,
        SECRET_PATH,
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_password_source),
    guard: Some(check_destination),
};

const RESET_INPUT: InputDescriptor<Input> = InputDescriptor {
    fields: &[
        required_string!(Input, operand, USER_ID, "UserID"),
        int_field!(Input, password_length, PASSWORD_LENGTH, "PasswordLength"),
        PRIVATE_PASSWORD,
        SECRET_PATH,
    ],
    ..CREATE_INPUT
};

pub(super) const CREATE: Operation = Operation {
    name: "create-user",
    sdk_operation: "iam.CreateUser",
    short_help: "Create an IAM user",
    kind: Kind::Write,
    flags: &[USERNAME, PASSWORD_LENGTH],
    json_fields: &[],
    extra_flags: &[password::FIELD, SECRET_FILE],
    notes: &[
        "Requires exactly one of --password-file <path> (or - for stdin) and --secret-file <new-path>. Password cannot be supplied through argv or --cli-input-json. --password-length applies only to generation: 8 to 50 characters, default 32, with uppercase, lowercase, digits, and @. Input files must be regular and private on Unix; a symlink to one is allowed. Input is capped at 4096 bytes, removes one final LF or CRLF, preserves spaces, and rejects controls and invalid UTF-8. Stdin refuses a terminal, requires EOF within 30 seconds, honors cancellation, and cannot be combined with file:// JSON. Read-only refuses before password input. Generated passwords are saved exclusively at mode 0600, including uncertain and accepted-but-unconfirmed outcomes. Use a trusted private parent directory; parent symlinks are followed, and Unix modes do not guarantee Windows access controls. Password always prints redacted; SecretFile appears only after a generated password is saved. Errors print no partial output. RequestFailed exits 1 for either create outcome sentinel, even if confirmation failed with 401 or 404. An uncertain outcome does not establish password ownership: do not retry; reconcile with list-users --name and other administrators before trusting the password, resetting or deleting a candidate. SecretFileFailed sends no cleanup request and names manual delete-user --user-id <id> --yes recovery; a removal failure warns that a partial file may remain. Process termination before persistence can lose the generated password. Creation attaches no rights and configures no MFA. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/IAM.md#iam-users).",
    ],
    example: Some(
        "greennode iam create-user --username <username> --secret-file <private-directory>/password",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[],
    handler: Some(Handler::new(
        &CREATE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_with_password(
                invocation,
                operation,
                matches,
                &CREATE_INPUT,
                create,
                bind_password,
            ))
        },
    )),
};

pub(super) const RESET: Operation = Operation {
    name: "reset-user-password",
    sdk_operation: "iam.ResetUserPassword",
    short_help: "Reset an IAM user's password",
    kind: Kind::DestructiveWrite,
    flags: &[USER_ID, PASSWORD_LENGTH],
    notes: &[
        "Requires --yes, --user-id, and exactly one of --password-file <path> (or - for stdin) and --secret-file <new-path>. Password cannot be supplied through argv or JSON. --password-length applies only to generation: 8 to 50, default 32, with uppercase, lowercase, digits, and @. Uses create-user's private regular-file and bounded stdin rules, including the 30-second deadline and refusal to share stdin with file:// JSON. Read-only refuses before password input. Refuses self (SelfChange), root or unknown callers and protected users (PrivilegedChange), and unproven IAM origin or mismatched target IDs (RequestFailed). Protection includes direct and group IAM write rights. Guard reads require permission and fail closed; checks and writes are not atomic. Sends at most one POST, with no confirmation, automatic sign-in, rollback, or cleanup. Accepted reset has no undo; treat the old password as unusable after acceptance and potentially unusable after an uncertain send. Session and token revocation remain unknown. Generated passwords are saved exclusively at mode 0600, including accepted response failures (NotSettled) and uncertain sends (RequestFailed). Both outcomes exit 1 before nested 401/404 errors. Generated success prints redacted Password and the saved SecretFile; supplied mode prints neither. Errors print no partial object and report whether the password was saved. SecretFileFailed retains outcome identity, sends no further request, and names manual reset-user-password --user-id <user-id> --secret-file <fresh-private-path> --yes recovery. Coordinate a deliberate new reset with the user and other administrators. Removal failure warns that a partial password file may remain. Use a trusted private directory; process termination before persistence can lose the generated password. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/IAM.md#reset-user-password).",
    ],
    example: Some(
        "greennode iam reset-user-password --user-id <user-id> --secret-file <private-directory>/password --yes",
    ),
    handler: Some(Handler::new(
        &RESET_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_with_password(
                invocation,
                operation,
                matches,
                &RESET_INPUT,
                reset,
                bind_password,
            ))
        },
    )),
    ..CREATE
};

pub(super) const DELETE: Operation = operation!(
    DestructiveWrite; DeleteUserInput, || sdk::DeleteUserInput::new(""), delete_user,
    "delete-user", "DeleteUser", "Delete an IAM user",
    Some("greennode iam delete-user --user-id <user-id> --yes"),
    &["Requires --yes. Refuses the caller's own user (SelfChange), root or unknown callers (PrivilegedChange), and an unproven IAM origin or mismatched ID (RequestFailed). Guard refusals may read but send no DELETE. No privilege or attachment guard applies; server 409 remains Conflict, without automatic detach. DELETE keeps SDK retries; a final 404 remains NotFound. After an uncertain delete, inspect the same ID with get-user. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/IAM.md#iam-users)."], [
        USER_ID => required_string!(sdk::DeleteUserInput, user_id, USER_ID, "UserID"),
    ]
);

macro_rules! mfa_operation {
    ($input:ident, $method:ident, $name:literal, $op:literal, $help:literal, $notes:expr) => {{
        const INPUT: InputDescriptor<sdk::$input> = InputDescriptor {
            defaults: || sdk::$input::new("", ""),
            fields: &[
                required_string!(sdk::$input, user_id, USER_ID, "UserID"),
                required_string!(sdk::$input, method, METHOD, "Method"),
            ],
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: Some(check_input_source),
            guard: None,
        };
        Operation {
            name: $name,
            sdk_operation: $op,
            short_help: $help,
            kind: Kind::DestructiveWrite,
            flags: &[USER_ID, METHOD],
            json_fields: &[],
            extra_flags: &[],
            notes: $notes,
            example: Some(concat!(
                "greennode iam ",
                $name,
                " --user-id <user-id> --method google --yes"
            )),
            presence_required_fields: &[],
            inherited_bindings: &[],
            handler: Some(Handler::new(&INPUT, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation,
                    operation,
                    matches,
                    &INPUT,
                    |ctx, config, input| {
                        Box::pin(async move {
                            let result = sdk::Client::new(config).$method(ctx, input.clone()).await;
                            Ok(Some(render::project(&result.map_err(
                                super::service_account_writes::operation_failure,
                            )?)))
                        })
                    },
                ))
            })),
        }
    }};
}

pub(super) const ENABLE_MFA: Operation = mfa_operation!(
    EnableUserMfaInput,
    enable_user_mfa,
    "enable-user-mfa",
    "iam.EnableUserMFA",
    "Enable Google MFA for an IAM user",
    &[
        "Requires --yes, --user-id, and --method google. Only Google factor administration is supported; enable requires an existing verified factor, even for a no-op. Factor enrolment and possession verification stay external: this command accepts no password, seed, code, or secret file. Refuses self (SelfChange), root or unknown callers and protected users (PrivilegedChange), including direct and group IAM write rights. An unproven IAM origin, mismatched ID, unknown factor state, or unverified enable fails closed. Guard reads require permission and run before a no-op; read-only refuses before any request. Checks and writes are not atomic. After guards, matching state returns Changed=false without a mutation. Otherwise sends at most one bodyless POST and makes one logical confirmation read, without replay, rollback, sign-in, profile edits, or cache repair. Success prints Method, nullable Enabled, and Changed. Changed means a 204 was observed. NotSettled means acceptance was observed but response handling or confirmation failed; RequestFailed covers an uncertain send. Both outcomes exit 1 ahead of nested 401/404 errors and print no partial object. Inspect get-user and coordinate with the user and other administrators before deliberately repeating a change. Disabling MFA creates takeover risk; enabling a factor the user cannot access creates lockout risk. Account-wide MFA effects and session or token revocation remain unknown. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/IAM.md#google-mfa)."
    ]
);
pub(super) const DISABLE_MFA: Operation = mfa_operation!(
    DisableUserMfaInput,
    disable_user_mfa,
    "disable-user-mfa",
    "iam.DisableUserMFA",
    "Disable Google MFA for an IAM user",
    &[
        "Requires --yes, --user-id, and --method google. Only Google factor administration is supported; enable requires an existing verified factor, even for a no-op. Factor enrolment and possession verification stay external: this command accepts no password, seed, code, or secret file. Refuses self (SelfChange), root or unknown callers and protected users (PrivilegedChange), including direct and group IAM write rights. An unproven IAM origin, mismatched ID, unknown factor state, or unverified enable fails closed. Guard reads require permission and run before a no-op; read-only refuses before any request. Checks and writes are not atomic. After guards, matching state returns Changed=false without a mutation. Otherwise sends at most one bodyless POST and makes one logical confirmation read, without replay, rollback, sign-in, profile edits, or cache repair. Success prints Method, nullable Enabled, and Changed. Changed means a 204 was observed. NotSettled means acceptance was observed but response handling or confirmation failed; RequestFailed covers an uncertain send. Both outcomes exit 1 ahead of nested 401/404 errors and print no partial object. Inspect get-user and coordinate with the user and other administrators before deliberately repeating a change. Disabling MFA creates takeover risk; enabling a factor the user cannot access creates lockout risk. Account-wide MFA effects and session or token revocation remain unknown. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/IAM.md#google-mfa)."
    ]
);

fn check_password_source(matches: &ArgMatches, json: Option<&str>) -> Result<(), InputError> {
    let password = password::path(matches);
    let secret = matches
        .get_one::<String>(SECRET_FILE.name)
        .filter(|path| !path.is_empty());
    if password.is_some() == secret.is_some() {
        return Err(InputError(
            "exactly one of --password-file and --secret-file is required",
        ));
    }
    if let Some(path) = password {
        if matches.value_source(PASSWORD_LENGTH.name) == Some(ValueSource::CommandLine) {
            return Err(InputError("--password-length requires --secret-file"));
        }
        password::check_conflict(path, json)?;
    }
    check_input_source(matches, json)
}

fn check_destination(input: &Input, matches: &ArgMatches) -> Result<(), InputError> {
    if password::path(matches).is_some() {
        return if input.password_length == 0 {
            Ok(())
        } else {
            Err(InputError("PasswordLength requires --secret-file"))
        };
    }
    let destination = secret_file::Destination::check(Path::new(&input.path))?;
    input
        .destination
        .set(Arc::new(destination))
        .map_err(|_| InputError("--secret-file destination was already checked"))
}

fn bind_password(input: &mut Input, password: Secret) {
    input.password = Some(password);
}

#[derive(Serialize)]
struct Created<'a> {
    #[serde(rename = "User")]
    user: &'a sdk::UserDetail,
    #[serde(rename = "Password")]
    password_marker: &'static str,
    #[serde(rename = "CreatedID")]
    created_id: &'a str,
    #[serde(rename = "CandidateID")]
    candidate_id: &'a str,
    #[serde(rename = "SecretFile", skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
}

#[derive(Serialize)]
struct Reset<'a> {
    #[serde(rename = "Password", skip_serializing_if = "Option::is_none")]
    password_marker: Option<&'static str>,
    #[serde(rename = "SecretFile", skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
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

fn create<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let request = sdk::CreateUserInput {
            username: input.operand.clone(),
            password: input.password.clone(),
            password_length: input.password_length,
        };
        let output = match sdk::Client::new(config).create_user(ctx, request).await {
            Ok(output) => output,
            Err(failed) => {
                let error = failed.error();
                let identity = error.detail::<sdk::WriteError>();
                if !matches!(
                    identity,
                    Some(sdk::WriteError::UserCreateUncertain | sdk::WriteError::CreateUnconfirmed)
                ) {
                    return Err(super::service_account_writes::operation_failure(failed));
                }
                let path = sdk::redact_create_user_failure(&failed, &input.path);
                let state = if let Some(password) = sdk::generated_create_user_password(&failed) {
                    if !persist(input, password).await {
                        let outcome = if identity == Some(&sdk::WriteError::UserCreateUncertain) {
                            "create outcome is uncertain and password ownership is unproven"
                        } else {
                            "create was accepted but not confirmed"
                        };
                        return Err(create_file_failure(outcome, path, failed.partial()));
                    }
                    format!("generated password saved to {path}")
                } else {
                    "password was not saved (supplied-password mode)".into()
                };
                let advice = error
                    .detail::<RecoveryAdvice>()
                    .map_or("IAM user creation is unconfirmed", RecoveryAdvice::message);
                let message = if identity == Some(&sdk::WriteError::UserCreateUncertain) {
                    format!(
                        "{state}; password ownership is unproven; reconcile with list-users --name and other administrators before trusting the password, resetting or deleting any candidate; do not retry: {advice}"
                    )
                } else {
                    format!("{state}: {advice}")
                };
                return Err(
                    super::service_account_writes::local_failure("RequestFailed", message).into(),
                );
            }
        };
        let path = if let Some(password) = output.generated_password() {
            if !persist(input, password).await {
                return Err(create_file_failure(
                    "create was accepted",
                    output.redact_reflections(&input.path),
                    Some(&output),
                ));
            }
            Some(output.redact_reflections(&input.path))
        } else {
            None
        };
        Ok(Some(render::project(&Created {
            user: &output.user,
            password_marker: "[redacted]",
            created_id: &output.created_id,
            candidate_id: &output.candidate_id,
            path,
        })))
    })
}

fn reset<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let request = sdk::ResetUserPasswordInput {
            user_id: input.operand.clone(),
            password: input.password.clone(),
            password_length: input.password_length,
        };
        let output = match sdk::Client::new(config)
            .reset_user_password(ctx, request)
            .await
        {
            Ok(output) => output,
            Err(failed) => {
                let error = failed.error();
                let accepted = error.has_identity(ErrorClass::NotSettled);
                let code = if accepted {
                    "NotSettled"
                } else if error.detail::<sdk::WriteError>()
                    == Some(&sdk::WriteError::UserWriteUncertain)
                {
                    "RequestFailed"
                } else {
                    return Err(super::service_account_writes::operation_failure(failed));
                };
                let path = sdk::redact_reset_user_failure(&failed, &input.path);
                let state = if let Some(password) = sdk::generated_reset_user_password(&failed) {
                    if !persist(input, password).await {
                        let outcome = if accepted {
                            "reset was accepted but response handling did not settle"
                        } else {
                            "reset outcome is uncertain; the previous password may be unusable"
                        };
                        return Err(reset_file_failure(
                            outcome,
                            path,
                            sdk::redact_reset_user_id(&failed, &input.operand),
                        ));
                    }
                    format!("generated password saved to {path}")
                } else {
                    "password was not saved (supplied-password mode)".into()
                };
                let advice = error
                    .detail::<RecoveryAdvice>()
                    .map_or("IAM password reset is unconfirmed", RecoveryAdvice::message);
                let message = format!(
                    "{state}; do not retry automatically; coordinate recovery with the user and other administrators: {advice}"
                );
                return Err(super::service_account_writes::local_failure(code, message).into());
            }
        };
        let path = if let Some(password) = output.generated_password() {
            if !persist(input, password).await {
                return Err(reset_file_failure(
                    "reset was accepted",
                    output.redact_reflections(&input.path),
                    output.redact_user_id(&input.operand),
                ));
            }
            Some(output.redact_reflections(&input.path))
        } else {
            None
        };
        Ok(Some(render::project(&Reset {
            password_marker: path.map(|_| "[redacted]"),
            path,
        })))
    })
}

fn create_file_failure(
    outcome: &str,
    path: &str,
    output: Option<&sdk::CreateUserOutput>,
) -> dispatch::ExecutionFailure {
    let (target, id) = match output {
        Some(output) if !output.created_id.is_empty() => (
            format!("user {}", output.created_id),
            output.created_id.as_str(),
        ),
        Some(output) => (format!("username {}", output.user.username), "<id>"),
        None => ("unconfirmed user".to_owned(), "<id>"),
    };
    let message = format!(
        "{outcome}; could not save generated password to {path} for {target}; no cloud cleanup was attempted; establish ownership and current state, then delete manually with greennode iam delete-user --user-id {id} --yes"
    );
    super::service_account_writes::local_failure("SecretFileFailed", message).into()
}

fn reset_file_failure(outcome: &str, path: &str, id: &str) -> dispatch::ExecutionFailure {
    let message = format!(
        "{outcome}; could not save generated password to {path} for user {id}; no further request was sent; coordinate a deliberate new reset with greennode iam reset-user-password --user-id {id} --secret-file <fresh-private-path> --yes"
    );
    super::service_account_writes::local_failure("SecretFileFailed", message).into()
}
