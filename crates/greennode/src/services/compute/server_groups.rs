use super::server_commands::{execute, server_operation};
use super::*;
use crate::cli::errors::{Rule, RuleName, RuleOperation};

pub(super) const GROUP_IN_USE: Rule = Rule {
    identity: "compute-server-group-in-use",
    matches: |error| error.detail::<sdk::ServerGroupInUse>().is_some(),
    name: Some(RuleName {
        rank: 29,
        code: "ServerGroupInUse",
        operation: RuleOperation::Omit,
        include_api_status: false,
    }),
    exit: None,
    message: None,
};

const GROUP_NAME: Field = flag("name", "string", true);
const POLICY_ID: Field = flag("policy-id", "string", true);
const DESCRIPTION: Field = flag("description", "string", false);
const NEW_NAME: Field = flag("name", "*string", false);
const NEW_DESCRIPTION: Field = flag("description", "*string", false);

macro_rules! optional_text {
    ($name:literal, $field:ident, $flag:ident) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(
                |input: &mut sdk::UpdateServerGroupInput, value| {
                    input.$field = Some(value.as_str().ok_or(())?.to_owned());
                    Ok(())
                },
            ),
            set_flag: Some(|input, matches| {
                input.$field = Some(matches.get_one::<String>($flag.name).ok_or(())?.clone());
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}

execute!(create_server_group, sdk::CreateServerGroupInput);
server_operation!(
    CREATE,
    "create-server-group",
    "compute.CreateServerGroup",
    Write,
    "Create server group",
    &[
        "A duplicate --name fails with the server's own message at status 400. The group's policy cannot change after create; update-server-group has no --policy-id flag."
    ],
    sdk::CreateServerGroupInput,
    create_server_group,
    &[GROUP_NAME, POLICY_ID, DESCRIPTION],
    &[],
    &[],
    [
        required_id!(sdk::CreateServerGroupInput, name, GROUP_NAME, "Name"),
        required_id!(
            sdk::CreateServerGroupInput,
            policy_id,
            POLICY_ID,
            "PolicyID"
        ),
        string_field!(
            sdk::CreateServerGroupInput,
            description,
            DESCRIPTION,
            "Description",
            Requirement::Optional
        ),
    ]
);

execute!(update_server_group, sdk::UpdateServerGroupInput);
server_operation!(
    UPDATE,
    "update-server-group",
    "compute.UpdateServerGroup",
    Write,
    "Update server group",
    &[],
    sdk::UpdateServerGroupInput,
    update_server_group,
    &[SERVER_GROUP_ID, NEW_NAME, NEW_DESCRIPTION],
    &[],
    &[],
    [
        required_id!(
            sdk::UpdateServerGroupInput,
            server_group_id,
            SERVER_GROUP_ID,
            "ServerGroupID"
        ),
        optional_text!("Name", name, NEW_NAME),
        optional_text!("Description", description, NEW_DESCRIPTION),
    ]
);

execute!(delete_server_group, sdk::DeleteServerGroupInput);
server_operation!(
    DELETE,
    "delete-server-group",
    "compute.DeleteServerGroup",
    DestructiveWrite,
    "Delete server group",
    &[
        "Refuses, before any write, a group with any server attached, found by a pre-delete list scan. Whether the server itself refuses a delete as in use for some other reason, and what status that refusal carries, has not been confirmed live."
    ],
    sdk::DeleteServerGroupInput,
    delete_server_group,
    &[SERVER_GROUP_ID],
    &[],
    &[],
    [required_id!(
        sdk::DeleteServerGroupInput,
        server_group_id,
        SERVER_GROUP_ID,
        "ServerGroupID"
    ),]
);
