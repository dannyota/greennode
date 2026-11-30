mod writes;

use crate::cli::dispatch::{self, ExecutionResult, FutureResult};
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation, Service};
use clap::ArgMatches;
use greennode_sdk::containerregistry::{
    Client, GetRepositoryInput, ListPermissionsInput, ListRepositoriesInput,
    ListRepositoryUsersInput, ListUsersInput,
};
use greennode_sdk::{Config, RequestContext};

const ACCESS_LEVEL: Field = Field {
    name: "access-level",
    go_type: "string",
    required: false,
};
const NAME: Field = Field {
    name: "name",
    go_type: "string",
    required: false,
};
const PAGE: Field = Field {
    name: "page",
    go_type: "int",
    required: false,
};
const SIZE: Field = Field {
    name: "size",
    go_type: "int",
    required: false,
};
const REPOSITORY_ID: Field = Field {
    name: "repository-id",
    go_type: "string",
    required: true,
};

fn check_input_source(_: &ArgMatches, json: Option<&str>) -> Result<(), InputError> {
    if json == Some("file://") {
        return Err(InputError("--cli-input-json: cannot open file"));
    }
    Ok(())
}
#[derive(Default)]
struct Input {
    access_level: String,
    name: String,
    page: i64,
    size: i64,
    repository_id: String,
}
macro_rules! string_field {
    ($json:literal, $flag:ident, $member:ident, $requirement:expr) => {
        InputField {
            json_name: $json,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut Input, value| {
                input.$member = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input: &mut Input, matches| {
                input.$member = matches.get_one::<String>($flag.name).ok_or(())?.clone();
                Ok(())
            }),
            requirement: $requirement,
        }
    };
}
macro_rules! number_field {
    ($json:literal, $flag:ident, $member:ident) => {
        InputField {
            json_name: $json,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut Input, value| {
                input.$member = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input: &mut Input, matches| {
                input.$member = *matches.get_one::<i64>($flag.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}
macro_rules! descriptor {
    ($($field:expr),* $(,)?) => { InputDescriptor { defaults: Input::default, fields: &[$($field),*], allow_json: true, allow_query: true, project_binding: None, pre_guard: Some(check_input_source), guard: None } };
}
const REPOSITORIES: InputDescriptor<Input> = descriptor![
    string_field!(
        "AccessLevel",
        ACCESS_LEVEL,
        access_level,
        Requirement::Optional
    ),
    string_field!("Name", NAME, name, Requirement::Optional)
];
const USERS: InputDescriptor<Input> = descriptor![
    string_field!("Name", NAME, name, Requirement::Optional),
    number_field!("Page", PAGE, page),
    number_field!("Size", SIZE, size)
];
const REPOSITORY_USERS: InputDescriptor<Input> = descriptor![
    string_field!(
        "RepositoryID",
        REPOSITORY_ID,
        repository_id,
        Requirement::Nonzero(|input: &Input| !input.repository_id.is_empty())
    ),
    string_field!("Name", NAME, name, Requirement::Optional),
    number_field!("Page", PAGE, page),
    number_field!("Size", SIZE, size)
];
const GET: InputDescriptor<Input> = descriptor![string_field!(
    "RepositoryID",
    REPOSITORY_ID,
    repository_id,
    Requirement::Nonzero(|input: &Input| !input.repository_id.is_empty())
)];
const EMPTY: InputDescriptor<Input> = descriptor![];

macro_rules! operation {
    ($name:literal, $sdk:literal, $help:literal, $flags:expr, $input:ident, $call:ident $(, $notes:expr)?) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: None,
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: Kind::Read,
            flags: $flags,
            json_fields: &[],
            extra_flags: &[],
            notes: operation!(@notes $($notes)?),
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation, operation, matches, &$input, $call,
                ))
            })),
        }
    };
    (@notes) => { &[] };
    (@notes $notes:expr) => { $notes };
}
pub(super) const SERVICE: Service = Service {
    name: "containerregistry",
    short_help: "Container registry repositories",
    notes: &[],
    error_rules: writes::ERROR_RULES,
    operations: &[
        operation!(
            "list-repositories",
            "containerregistry.ListRepositories",
            "List repositories",
            &[ACCESS_LEVEL, NAME],
            REPOSITORIES,
            list_repositories,
            &[
                "The server applies no account prefix: a row's Name equals the create name. A response reporting more pages returns partial output and an explicit incomplete-list error, since repository continuation parameters remain unverified. Never use that partial output as a complete inventory."
            ]
        ),
        operation!(
            "get-repository",
            "containerregistry.GetRepository",
            "Get a repository",
            &[REPOSITORY_ID],
            GET,
            get_repository,
            &[
                "How a missing repository reads is unconfirmed: the API reference documents only a 500 status for this call besides 401, never 404. After any other 5xx, this command lists repositories once to check whether the id is still there before deciding NotFound."
            ]
        ),
        writes::CREATE_REPOSITORY,
        writes::DELETE_REPOSITORY,
        operation!(
            "list-users",
            "containerregistry.ListUsers",
            "List users",
            &[NAME, PAGE, SIZE],
            USERS,
            list_users,
            &[
                "The server applies no account prefix: a row's Name is exactly the value given to create-user's own --name."
            ]
        ),
        operation!(
            "list-repository-users",
            "containerregistry.ListRepositoryUsers",
            "List repository users",
            &[REPOSITORY_ID, NAME, PAGE, SIZE],
            REPOSITORY_USERS,
            list_repository_users,
            &[
                "The server applies no account prefix: a row's Name is exactly the value given to create-user's own --name."
            ]
        ),
        operation!(
            "list-permissions",
            "containerregistry.ListPermissions",
            "List permissions",
            &[],
            EMPTY,
            list_permissions
        ),
        writes::CREATE_USER,
        writes::DELETE_USER,
    ],
};
fn list_repositories<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let mut result = dispatch::project_result(
            Client::new(config)
                .list_repositories(
                    ctx,
                    ListRepositoriesInput {
                        access_level: input.access_level.clone(),
                        name: input.name.clone(),
                    },
                )
                .await,
            std::convert::identity,
        );
        if let Err(dispatch::ExecutionFailure::Sdk(failure)) = &mut result {
            failure.partial = None;
        }
        result
    })
}
fn get_repository<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .get_repository(ctx, GetRepositoryInput::new(&input.repository_id))
                .await,
            std::convert::identity,
        )
    })
}
fn list_users<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .list_users(
                    ctx,
                    ListUsersInput {
                        name: input.name.clone(),
                        page: input.page,
                        size: input.size,
                    },
                )
                .await,
            std::convert::identity,
        )
    })
}
fn list_repository_users<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .list_repository_users(
                    ctx,
                    ListRepositoryUsersInput {
                        repository_id: input.repository_id.clone(),
                        name: input.name.clone(),
                        page: input.page,
                        size: input.size,
                    },
                )
                .await,
            std::convert::identity,
        )
    })
}
fn list_permissions<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    _: &'a Input,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .list_permissions(ctx, ListPermissionsInput {})
                .await,
            std::convert::identity,
        )
    })
}
