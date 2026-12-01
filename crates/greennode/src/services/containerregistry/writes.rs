use super::check_input_source;
use crate::cli::dispatch::{self, ExecutionResult, FutureResult, OperationFailure};
use crate::cli::errors::{Rule, RuleExit, RuleName, RuleOperation};
use crate::cli::input::{
    InputDescriptor, InputError, InputField, JsonSetter, JsonShape, NestedField, Requirement,
    decode_list, decode_member, decode_strings, decode_struct,
};
use crate::cli::op::{Field, Handler, Kind, Operation};
use crate::cli::{render, secret_file};
use clap::ArgMatches;
use greennode_sdk::containerregistry::{
    Client, CreateRepositoryInput, CreateUserInput, CreateUserOutput, DeleteRepositoryInput,
    DeleteUserInput, ErrorDetail, User, UserPermission, issued_user_secret,
};
use greennode_sdk::{Config, RequestContext, Secret};
use serde::Serialize;
use serde_json::value::RawValue;
use std::{cell::OnceCell, path::Path};

const NAME: Field = Field {
    required: true,
    ..super::NAME
};
const REPOSITORY_ID: Field = super::REPOSITORY_ID;
const USER_ID: Field = Field {
    name: "user-id",
    ..REPOSITORY_ID
};
const NO_WAIT: Field = Field {
    name: "no-wait",
    go_type: "bool",
    required: false,
};
const QUOTA: Field = Field {
    name: "quota-limit-gb",
    go_type: "int",
    required: true,
};
const DESCRIPTION: Field = Field {
    name: "description",
    go_type: "string",
    required: false,
};
const DURATION: Field = Field {
    name: "duration-days",
    go_type: "*int",
    required: false,
};
const PERMISSIONS: Field = Field {
    name: "Permissions",
    go_type: "[]containerregistry.UserPermission",
    required: true,
};
const SECRET_FILE: Field = secret_file::FLAG;
const SAVE_FAILED: &str = "could not write --secret-file; create ownership is unproven and no cleanup was attempted; reconcile ownership with list-users and other administrators before any deletion";

pub(super) const ERROR_RULES: &[Rule] = &[
    rule("RepositoryNotEmpty", 27, RuleExit::Failure, |error| {
        error.detail::<ErrorDetail>() == Some(&ErrorDetail::RepositoryNotEmpty)
    }),
    rule("UserNotFound", 31, RuleExit::Failure, |error| {
        error.detail::<ErrorDetail>() == Some(&ErrorDetail::UserNotFound)
    }),
    rule("InvalidUsage", 49, RuleExit::Usage, |error| {
        error.detail::<ErrorDetail>() == Some(&ErrorDetail::InvalidInput)
    }),
];

const fn rule(
    code: &'static str,
    rank: u16,
    exit: RuleExit,
    matches: fn(&greennode_sdk::Error) -> bool,
) -> Rule {
    Rule {
        identity: code,
        matches,
        name: Some(RuleName {
            rank,
            code,
            operation: RuleOperation::Omit,
            include_api_status: false,
        }),
        exit: Some(exit),
        message: None,
    }
}

#[derive(Default)]
struct Input {
    name: String,
    quota: i64,
    no_wait: bool,
    id: String,
    description: String,
    duration: Option<i64>,
    permissions: Vec<UserPermission>,
    secret_file: String,
    secret_destination: OnceCell<secret_file::Destination>,
}

macro_rules! string_field {
    ($name:literal, $flag:ident, $member:ident, $requirement:expr) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.$member = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.$member = matches.get_one::<String>($flag.name).ok_or(())?.clone();
                Ok(())
            }),
            requirement: $requirement,
        }
    };
}

const NAME_FIELD: InputField<Input> = string_field!(
    "Name",
    NAME,
    name,
    Requirement::Nonzero(|input| !input.name.is_empty())
);
const NO_WAIT_FIELD: InputField<Input> = InputField {
    json_name: "NoWait",
    flag: Some(NO_WAIT),
    secret: false,
    nullable: false,
    set_json: JsonSetter::Value(|input, value| {
        input.no_wait = value.as_bool().ok_or(())?;
        Ok(())
    }),
    set_flag: Some(|input, flags| {
        input.no_wait = *flags.get_one::<bool>(NO_WAIT.name).ok_or(())?;
        Ok(())
    }),
    requirement: Requirement::Optional,
};
const CREATE_REPOSITORY_INPUT: InputDescriptor<Input> = InputDescriptor {
    defaults: Input::default,
    fields: &[
        NAME_FIELD,
        InputField {
            json_name: "QuotaLimitGB",
            flag: Some(QUOTA),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.quota = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.quota = *flags.get_one::<i64>(QUOTA.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Nonzero(|input| input.quota != 0),
        },
        NO_WAIT_FIELD,
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_input_source),
    guard: None,
};
const DELETE_REPOSITORY_INPUT: InputDescriptor<Input> = InputDescriptor {
    fields: &[
        string_field!(
            "RepositoryID",
            REPOSITORY_ID,
            id,
            Requirement::Nonzero(|input| !input.id.is_empty())
        ),
        NO_WAIT_FIELD,
    ],
    ..CREATE_REPOSITORY_INPUT
};
const DELETE_USER_INPUT: InputDescriptor<Input> = InputDescriptor {
    fields: &[string_field!(
        "UserID",
        USER_ID,
        id,
        Requirement::Nonzero(|input| !input.id.is_empty())
    )],
    ..CREATE_REPOSITORY_INPUT
};
const CREATE_USER_INPUT: InputDescriptor<Input> = InputDescriptor {
    fields: &[
        NAME_FIELD,
        string_field!(
            "Description",
            DESCRIPTION,
            description,
            Requirement::Optional
        ),
        InputField {
            json_name: "DurationDays",
            flag: Some(DURATION),
            secret: false,
            nullable: true,
            set_json: JsonSetter::Value(|input, value| {
                input.duration = if value.is_null() {
                    None
                } else {
                    Some(value.as_i64().ok_or(())?)
                };
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.duration = flags.get_one::<i64>(DURATION.name).copied();
                Ok(())
            }),
            requirement: Requirement::Optional,
        },
        InputField {
            json_name: "Permissions",
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Structured(
                JsonShape::ObjectArray(&PERMISSION_FIELDS),
                |input, raw| {
                    input.permissions = decode_list(raw, permission)?;
                    Ok(())
                },
            ),
            set_flag: None,
            requirement: Requirement::Nonzero(|input| !input.permissions.is_empty()),
        },
        InputField {
            json_name: "SecretFile",
            flag: Some(SECRET_FILE),
            secret: false,
            nullable: true,
            set_json: JsonSetter::Value(|_, _| Err(())),
            set_flag: Some(|input, flags| {
                input.secret_file = flags.get_one::<String>(SECRET_FILE.name).ok_or(())?.clone();
                Ok(())
            }),
            requirement: Requirement::Optional,
        },
    ],
    guard: Some(check_secret_file),
    ..CREATE_REPOSITORY_INPUT
};

const PERMISSION_FIELDS: [NestedField<UserPermission>; 2] = [
    NestedField::scalar("RepositoryID", |permission, raw| {
        permission.repository_id = decode_member(raw)?;
        Ok(())
    }),
    NestedField::nullable("Actions", |permission, raw| {
        permission.actions = decode_strings(raw)?;
        Ok(())
    }),
];

fn permission(raw: &RawValue) -> Result<UserPermission, ()> {
    decode_struct(raw, UserPermission::new("", Vec::new()), &PERMISSION_FIELDS)
}

fn check_secret_file(input: &Input, _: &ArgMatches) -> Result<(), InputError> {
    let destination = secret_file::Destination::check(Path::new(&input.secret_file))?;
    input
        .secret_destination
        .set(destination)
        .map_err(|_| InputError("--secret-file destination was already checked"))
}

macro_rules! write {
    ($name:literal, $sdk:literal, $help:literal, $kind:ident, $flags:expr, $json:expr,
     $extra:expr, $notes:expr, $example:expr, $input:ident, $call:ident) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            kind: Kind::$kind,
            flags: $flags,
            json_fields: $json,
            extra_flags: $extra,
            notes: $notes,
            example: $example,
            presence_required_fields: &[],
            inherited_bindings: &[],
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation, operation, matches, &$input, $call,
                ))
            })),
        }
    };
}

pub(super) const CREATE_REPOSITORY: Operation = write!(
    "create-repository",
    "containerregistry.CreateRepository",
    "Create a private repository",
    Write,
    &[NAME, QUOTA, NO_WAIT],
    &[],
    &[],
    &[
        "Always creates a private repository; there is no --public flag. The server applies no account prefix, so the output's Name matches --name exactly. Never retried after a failure that may have already reached the server: run list-repositories --name <name> and match the exact name before creating again, rather than repeating this command blindly. The create response carries no status to wait on; without --no-wait, this command confirms the new repository with a read, polling for up to 60 seconds. A timeout, or any other failure during that confirm, is NotSettled, and the repository exists, so the create must not be sent again. The server requires --name to be 6 to 20 characters of lowercase letters, digits, '_' or '-', starting with a letter or digit, and refuses any other name with 400."
    ],
    None,
    CREATE_REPOSITORY_INPUT,
    create_repository
);
pub(super) const DELETE_REPOSITORY: Operation = write!(
    "delete-repository",
    "containerregistry.DeleteRepository",
    "Delete an empty repository",
    DestructiveWrite,
    &[REPOSITORY_ID, NO_WAIT],
    &[],
    &[],
    &[
        "Guard reads may run. Refuses before sending the mutation a repository that still holds images (error code RepositoryNotEmpty); delete the images with docker or the console first. Attached users are not a guard: they keep existing and lose access to the deleted repository. Without --no-wait, waits up to 60 seconds for a read of the repository to report it gone; a timeout, or any other failure during that wait, is NotSettled, but this command always reads first, so a rerun is safe either way."
    ],
    None,
    DELETE_REPOSITORY_INPUT,
    delete_repository
);
pub(super) const CREATE_USER: Operation = write!(
    "create-user",
    "containerregistry.CreateUser",
    "Create a repository user",
    Write,
    &[NAME, DESCRIPTION, DURATION],
    &[PERMISSIONS],
    &[SECRET_FILE],
    &[
        "Needs --secret-file <path>, which must be new, including no existing symlink. The server requires names of 6 to 14 letters, digits, '_' or '-', starting with a letter or digit. Permissions[].Actions must match list-permissions exactly. The SDK refuses an existing exact name before creating and checks every supported user page. A missing or invalid row name refuses the create because absence is unproven. Set --duration-days for temporary users. The create sends once. Its response carries a secret but no attributable user ID, so even one exact-name match is only a candidate. The SDK returns UserNotFound with the secret retained and User empty; the CLI saves the secret at mode 0600 and exits 1. Inspect both output and error in SDK callers. Never log `Secret::expose_secret()` output. Dependent reads withhold captures and reject reflected credentials. A name match does not authorize automatic cleanup, including after secret-file failure. Reconcile ownership with list-users --name and other administrators before any delete or another create. The printed SecretKey is redacted. Which name docker login needs remains unverified."
    ],
    Some(
        "greennode containerregistry create-user --name <name> --secret-file <secret-file> --cli-input-json '{\"Permissions\":[{\"RepositoryID\":\"<repository-id>\",\"Actions\":[\"Pull Images\"]}]}'"
    ),
    CREATE_USER_INPUT,
    create_user
);
pub(super) const DELETE_USER: Operation = write!(
    "delete-user",
    "containerregistry.DeleteUser",
    "Delete a repository user",
    DestructiveWrite,
    &[USER_ID],
    &[],
    &[],
    &[
        "A user holds no data of its own, so there is no pre-delete guard. A repeat delete of an already-deleted user returns NotFound."
    ],
    None,
    DELETE_USER_INPUT,
    delete_user
);

fn create_repository<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut staged = CreateRepositoryInput::new(&input.name, input.quota);
        staged.no_wait = input.no_wait;
        dispatch::project_result(
            Client::new(config).create_repository(ctx, staged).await,
            std::convert::identity,
        )
    })
}

fn delete_repository<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut staged = DeleteRepositoryInput::new(&input.id);
        staged.no_wait = input.no_wait;
        dispatch::project_result(
            Client::new(config).delete_repository(ctx, staged).await,
            std::convert::identity,
        )
    })
}

fn delete_user<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let staged = DeleteUserInput::new(&input.id);
        dispatch::project_result(
            Client::new(config).delete_user(ctx, staged).await,
            std::convert::identity,
        )
    })
}

#[derive(Serialize)]
struct SavedUser<'a> {
    #[serde(rename = "User")]
    user: &'a User,
    #[serde(rename = "SecretKey")]
    secret_key: &'a Secret,
    #[serde(rename = "SecretFile")]
    path: &'a str,
}

fn create_user<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let destination = input
            .secret_destination
            .get()
            .ok_or_else(|| secret_file::failure(SAVE_FAILED))?;
        let mut staged = CreateUserInput::new(&input.name, input.permissions.clone());
        staged.description.clone_from(&input.description);
        staged.duration_days = input.duration;
        let result = Client::new(config).create_user(ctx, staged).await;
        let project = |output: &CreateUserOutput| {
            render::project(&SavedUser {
                user: &output.user,
                secret_key: output.secret_key(),
                path: output.redact_reflections(&input.secret_file),
            })
        };
        let save = |secret: &Secret| {
            destination
                .write(secret)
                .map_err(|_| secret_file::failure(SAVE_FAILED))
        };
        match result {
            Ok(output) => {
                save(output.secret_key())?;
                Ok(Some(project(&output)))
            }
            Err(failure) => {
                if let Some(secret) = issued_user_secret(&failure) {
                    save(secret)?;
                }
                let (error, partial, dispatch) = failure.into_parts();
                let partial = partial.as_ref().and_then(|output| project(output).ok());
                Err(OperationFailure {
                    error,
                    partial,
                    dispatch,
                    query_partial: false,
                }
                .into())
            }
        }
    })
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn permission_fields_use_go_simple_fold() {
        let value = serde_json::from_str(r#"{"Actionſ":["pull"]}"#).unwrap();
        assert_eq!(permission(value).unwrap().actions, vec!["pull"]);
        let unknown = serde_json::from_str(r#"{"Actionß":[]}"#).unwrap();
        assert!(permission(unknown).is_err());
    }
    #[test]
    fn null_permission_action_decodes_as_the_go_zero_string() {
        let raw = serde_json::from_str(r#"{"Actions":["pull",null]}"#).unwrap();
        let actions = permission(raw).unwrap().actions;
        assert!(
            actions == ["pull", ""],
            "null action did not decode as the zero string"
        );
    }

    #[test]
    fn permission_repository_id_uses_go_simple_fold() {
        let value = serde_json::from_str(r#"{"RepoſitoryID":"repo-1"}"#).unwrap();
        assert_eq!(permission(value).unwrap().repository_id, "repo-1");
        let unknown = serde_json::from_str(r#"{"RepoßitoryID":"repo-1"}"#).unwrap();
        assert!(permission(unknown).is_err());
    }
}
