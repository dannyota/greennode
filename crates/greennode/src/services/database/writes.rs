use super::{GET_INPUT, ID, ZONE_ID, string};
use crate::cli::dispatch::{self, ExecutionResult, FutureResult};
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation};
use crate::cli::password;
use clap::ArgMatches;
use greennode_sdk::database::{
    Client, CreateDatabaseInstanceInput, DeleteDatabaseInstanceInput, GetDatabaseInstanceInput,
};
use greennode_sdk::{Config, RequestContext, Secret};

const NAME: Field = Field {
    name: "name",
    go_type: "string",
    required: true,
};
const FLAVOR_ID: Field = Field {
    name: "flavor-id",
    go_type: "int",
    required: true,
};
const STORAGE_TYPE_ID: Field = Field {
    name: "storage-type-id",
    ..NAME
};
const STORAGE_SIZE: Field = Field {
    name: "storage-size",
    ..FLAVOR_ID
};
const VPC_ID: Field = Field {
    name: "vpc-id",
    ..NAME
};
const SUBNET_ID: Field = Field {
    name: "subnet-id",
    ..NAME
};
const DATABASE_NAME: Field = Field {
    name: "database-name",
    ..NAME
};
const USERNAME: Field = Field {
    name: "username",
    ..NAME
};

#[derive(Default)]
struct CreateInput {
    name: String,
    zone_id: String,
    flavor_id: i64,
    storage_type_id: String,
    storage_size: i64,
    vpc_id: String,
    subnet_id: String,
    database_name: String,
    username: String,
    password: Option<Secret>,
}

macro_rules! integer_field {
    ($json:literal, $flag:ident, $member:ident) => {
        InputField {
            json_name: $json,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$member = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.$member = *matches.get_one::<i64>($flag.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Nonzero(|input| input.$member != 0),
        }
    };
}

const INPUT: InputDescriptor<CreateInput> = InputDescriptor {
    defaults: CreateInput::default,
    fields: &[
        string_field!("Name", NAME, name),
        string_field!("ZoneID", ZONE_ID, zone_id),
        integer_field!("FlavorID", FLAVOR_ID, flavor_id),
        string_field!("StorageTypeID", STORAGE_TYPE_ID, storage_type_id),
        integer_field!("StorageSize", STORAGE_SIZE, storage_size),
        string_field!("VPCID", VPC_ID, vpc_id),
        string_field!("SubnetID", SUBNET_ID, subnet_id),
        string_field!("DatabaseName", DATABASE_NAME, database_name),
        string_field!("Username", USERNAME, username),
        InputField {
            json_name: "Password",
            flag: None,
            secret: true,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|_, _| Err(())),
            set_flag: None,
            requirement: Requirement::Optional,
        },
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(|matches, json| {
        let path = password::path(matches).ok_or(InputError("--password-file is required"))?;
        password::check_conflict(path, json)
    }),
    guard: Some(confirm_charges),
};

fn confirm_charges(_: &CreateInput, matches: &ArgMatches) -> Result<(), InputError> {
    if matches.get_one::<bool>("yes") == Some(&true) {
        Ok(())
    } else {
        Err(InputError(
            "create-database-instance requires --yes to confirm charges",
        ))
    }
}

pub(super) const CREATE: Operation = Operation {
    name: "create-database-instance",
    sdk_operation: "database.CreateDatabaseInstance",
    short_help: "Create a private single-node MySQL 8.0 instance with backups off; it spends credits.",
    example: Some(
        "greennode database create-database-instance --name <name> --zone-id <zone-id> --flavor-id <flavor-id> --storage-type-id <storage-type> --storage-size <gb> --vpc-id <vpc-id> --subnet-id <subnet-id> --database-name <database> --username <user> --password-file <path> --yes",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Write,
    flags: &[
        NAME,
        ZONE_ID,
        FLAVOR_ID,
        STORAGE_TYPE_ID,
        STORAGE_SIZE,
        VPC_ID,
        SUBNET_ID,
        DATABASE_NAME,
        USERNAME,
    ],
    json_fields: &[],
    extra_flags: &[password::FIELD],
    notes: &[
        "Requires --yes. Creates one private, single-node MySQL 8.0 instance with automatic backup off, paid from credits through IAM Auto Payment. The `monthlyCost` of a flavor from `list-database-flavors` is a catalog estimate, not a quote; no quote API is available, so no price is checked before the charge. The instance name is 1 to 20 letters, digits, hyphens, or underscores, starting with a letter or digit. A 400 reply names only the rejected input fields, as `invalid input rejected by the API: Name, Password`, with fixed text and no provider message or value. Choose every ID from the matching `list-database-*` catalog for one zone. The master password must be 8 to 32 characters of letters, digits, and `$ ^ _ < >`, start with a letter, and end with a letter or digit; it is checked before any request. It comes only from `--password-file`, a private file or `-` for stdin, and never from argv, JSON input, or the environment. The create is sent once and never resent. It waits up to 30 minutes for ACTIVE, treating a 404 right after the create as not yet visible. On NotSettled or WriteFailed the partial output on stdout holds only the instance ID, when one is known; inspect inventory and billing before another mutation. Deleting does not promise a refund.",
    ],
    handler: Some(Handler::new(&INPUT, |operation, matches, invocation| {
        Box::pin(dispatch::management_with_password(
            invocation,
            operation,
            matches,
            &INPUT,
            create,
            |input, password| input.password = Some(password),
        ))
    })),
};

pub(super) const DELETE: Operation = Operation {
    name: "delete-database-instance",
    sdk_operation: "database.DeleteDatabaseInstance",
    short_help: "Delete a database instance and its data",
    example: Some("greennode database delete-database-instance --id <id> --yes"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::DestructiveWrite,
    flags: &[ID],
    json_fields: &[],
    extra_flags: &[],
    notes: &[
        "Requires --yes. Refuses, sending nothing, unless the instance is an ACTIVE MySQL instance that is not shared, is in the selected project and a database zone of this region, and has no backups and no replicas. Sends one guarded delete with no final backup and no backup purge, and waits up to 30 minutes for a DELETED state or a 404 with the observed not-found shape; any other 404 is NotSettled. A missing instance at the first read is NotFound only with that shape. `Deleted` is true only after that. Deleting does not promise a refund. On NotSettled the partial output holds the instance ID; inspect inventory and billing before another mutation.",
    ],
    handler: Some(Handler::new(
        &GET_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_with_confirmation(
                invocation,
                operation,
                matches,
                &GET_INPUT,
                delete,
                "database delete-database-instance deletes the instance and its data without a final backup; pass --yes to confirm",
            ))
        },
    )),
};

fn create<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    staged: &'a CreateInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        let input = CreateDatabaseInstanceInput::new(
            &staged.name,
            &staged.zone_id,
            staged.flavor_id,
            &staged.storage_type_id,
            staged.storage_size,
            &staged.vpc_id,
            &staged.subnet_id,
            &staged.database_name,
            &staged.username,
            staged.password.clone().unwrap_or_else(|| Secret::new("")),
        );
        dispatch::project_result(
            Client::new(config)
                .create_database_instance(ctx, input)
                .await,
            std::convert::identity,
        )
    })
}

fn delete<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    staged: &'a GetDatabaseInstanceInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .delete_database_instance(ctx, DeleteDatabaseInstanceInput::new(&staged.id))
                .await,
            std::convert::identity,
        )
    })
}
