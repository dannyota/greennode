use greennode_sdk::storage::{
    AttachAfterCreateFailed, BucketEncryptionIncomplete, BucketNotEmpty, CreateProjectInput,
    DeleteProjectInput, PaymentRequired, ProjectNotEmpty,
};
use greennode_sdk::{Config, RequestContext};

use crate::cli::dispatch::{ExecutionResult, FutureResult, OperationFailure};
use crate::cli::errors::{Rule, RuleExit, RuleName, RuleOperation};

use super::*;

const NAME: Field = field("name", "string", true);
const TYPE: Field = field("type", "string", true);
const QUOTA: Field = field("quota-gb", "int64", true);
const MAX_PRICE: Field = field("max-price", "float64", false);
const NO_WAIT: Field = field("no-wait", "bool", false);

macro_rules! input_field {
    ($json:literal, $flag:ident, $extract:ident, $type:ty, $field:ident, $required:expr) => {
        InputField {
            json_name: $json,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$field = value.$extract().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.$field = flags.get_one::<$type>($flag.name).ok_or(())?.to_owned();
                Ok(())
            }),
            requirement: $required,
        }
    };
}

const CREATE_INPUT: InputDescriptor<CreateProjectInput> = descriptor(
    || CreateProjectInput::new("", 0),
    &[
        region!(),
        input_field!(
            "Name",
            NAME,
            as_str,
            String,
            name,
            Requirement::Nonzero(|input| !input.name.is_empty())
        ),
        input_field!(
            "Type",
            TYPE,
            as_str,
            String,
            type_name,
            Requirement::Nonzero(|input| !input.type_name.is_empty())
        ),
        input_field!(
            "QuotaGB",
            QUOTA,
            as_i64,
            i64,
            quota_gb,
            Requirement::Nonzero(|input| input.quota_gb != 0)
        ),
        input_field!(
            "MaxPrice",
            MAX_PRICE,
            as_f64,
            f64,
            max_price,
            Requirement::Optional
        ),
        input_field!(
            "NoWait",
            NO_WAIT,
            as_bool,
            bool,
            no_wait,
            Requirement::Optional
        ),
    ],
);

const DELETE_INPUT: InputDescriptor<DeleteProjectInput> = InputDescriptor {
    project_binding: Some(("ProjectID", |input, value| input.project_id = value.into())),
    ..descriptor(
        || DeleteProjectInput::new(""),
        &[
            region!(),
            InputField {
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
            },
            input_field!(
                "NoWait",
                NO_WAIT,
                as_bool,
                bool,
                no_wait,
                Requirement::Optional
            ),
        ],
    )
};

pub(super) const CREATE: Operation = Operation {
    name: "create-project",
    sdk_operation: "storage.CreateProject",
    short_help: "Create project",
    example: Some(
        "greennode storage create-project --name <name> --type <type> --quota-gb <quota-gb> --max-price <vnd>",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Write,
    flags: &[NAME, TYPE, QUOTA, MAX_PRICE, NO_WAIT],
    json_fields: &[REGION],
    extra_flags: &[],
    notes: &[
        REGION_NOTE,
        "Orders one monthly package with auto-renew disabled. `--max-price` bounds the quote in VND. If the outcome is unconfirmed, check projects, pending orders, and billing before retrying.",
    ],
    handler: Some(Handler::new(&CREATE_INPUT, |op, matches, invocation| {
        Box::pin(dispatch::management(
            invocation,
            op,
            matches,
            &CREATE_INPUT,
            create,
        ))
    })),
};

pub(super) const DELETE: Operation = Operation {
    name: "delete-project",
    sdk_operation: "storage.DeleteProject",
    short_help: "Delete project",
    example: None,
    presence_required_fields: &[],
    inherited_bindings: &[PROJECT],
    kind: Kind::DestructiveWrite,
    flags: &[NO_WAIT],
    json_fields: &[REGION],
    extra_flags: &[],
    notes: &[
        REGION_NOTE,
        "Requires a complete inventory showing an empty project. Stop bucket writers before deleting.",
    ],
    handler: Some(Handler::new(&DELETE_INPUT, |op, matches, invocation| {
        Box::pin(dispatch::management(
            invocation,
            op,
            matches,
            &DELETE_INPUT,
            delete,
        ))
    })),
};

pub(super) const RULES: &[Rule] = &[
    Rule {
        identity: "storage:bucket-encryption-incomplete",
        matches: |error| error.detail::<BucketEncryptionIncomplete>().is_some(),
        name: Some(RuleName {
            rank: 9,
            code: "BucketEncryptionIncomplete",
            operation: RuleOperation::Omit,
            include_api_status: false,
        }),
        exit: Some(RuleExit::Failure),
        message: None,
    },
    Rule {
        identity: "storage:bucket-not-empty",
        matches: |error| error.detail::<BucketNotEmpty>().is_some(),
        name: Some(RuleName {
            rank: 34,
            code: "BucketNotEmpty",
            operation: RuleOperation::Omit,
            include_api_status: false,
        }),
        exit: Some(RuleExit::Failure),
        message: None,
    },
    Rule {
        identity: "storage:attach-for-delivery",
        matches: |error| error.detail::<AttachAfterCreateFailed>().is_some(),
        name: None,
        exit: Some(RuleExit::Failure),
        message: None,
    },
    Rule {
        identity: "storage:payment-required",
        matches: |error| error.detail::<PaymentRequired>().is_some(),
        name: Some(RuleName {
            rank: 32,
            code: "PaymentRequired",
            operation: RuleOperation::Omit,
            include_api_status: false,
        }),
        exit: Some(RuleExit::Failure),
        message: None,
    },
    Rule {
        identity: "storage:project-not-empty",
        matches: |error| error.detail::<ProjectNotEmpty>().is_some(),
        name: Some(RuleName {
            rank: 33,
            code: "ProjectNotEmpty",
            operation: RuleOperation::Omit,
            include_api_status: false,
        }),
        exit: Some(RuleExit::Failure),
        message: None,
    },
];

fn create<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a CreateProjectInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        match Client::new(config).create_project(ctx, input.clone()).await {
            Err(failure) if failure.error().detail::<PaymentRequired>().is_some() => {
                let (error, _, dispatch) = failure.into_parts();
                Err(OperationFailure {
                    error,
                    partial: None,
                    dispatch,
                    query_partial: false,
                }
                .into())
            }
            result => dispatch::project_result(result, std::convert::identity),
        }
    })
}

fn delete<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a DeleteProjectInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config).delete_project(ctx, input.clone()).await,
            std::convert::identity,
        )
    })
}
