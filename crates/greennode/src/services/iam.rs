use clap::ArgMatches;
use greennode_sdk::iam as sdk;

use crate::cli::dispatch;
use crate::cli::errors::{Rule, RuleExit, RuleName, RuleOperation};
use crate::cli::input::{InputDescriptor, InputError, InputField, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation, Service};

const fn flag(name: &'static str, go_type: &'static str, required: bool) -> Field {
    Field {
        name,
        go_type,
        required,
    }
}

const NAME: Field = flag("name", "string", false);
const REQUIRED_NAME: Field = flag("name", "string", true);
const OPTIONAL_NAME: Field = flag("name", "*string", false);
const DESCRIPTION: Field = flag("description", "string", false);
const OPTIONAL_DESCRIPTION: Field = flag("description", "*string", false);
const PAGE: Field = flag("page", "int", false);
const SIZE: Field = flag("size", "int", false);
const GROUP_ID: Field = flag("group-id", "string", true);
const POLICY_ID: Field = flag("policy-id", "string", true);
const SERVICE_ACCOUNT_ID: Field = flag("service-account-id", "string", true);
const USER_ID: Field = flag("user-id", "string", true);

fn check_input_source(_: &ArgMatches, json: Option<&str>) -> Result<(), InputError> {
    if json == Some("file://") {
        return Err(InputError("--cli-input-json: cannot open file"));
    }
    Ok(())
}

macro_rules! string_field {
    ($input:ty, $field:ident, $flag:ident, $name:literal, $requirement:expr) => {
        string_field!(
            $input,
            $field,
            $flag,
            $name,
            $requirement,
            std::convert::identity
        )
    };
    ($input:ty, $field:ident, $flag:ident, $name:literal, $requirement:expr, $wrap:path) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut $input, value| {
                let serde_json::Value::String(value) = value else {
                    return Err(());
                };
                input.$field = $wrap(value);
                Ok(())
            }),
            set_flag: Some(|input: &mut $input, matches| {
                input.$field = $wrap(matches.get_one::<String>($flag.name).ok_or(())?.clone());
                Ok(())
            }),
            requirement: $requirement,
        }
    };
}

macro_rules! required_string {
    ($input:ty, $field:ident, $flag:ident, $name:literal) => {
        string_field!(
            $input,
            $field,
            $flag,
            $name,
            Requirement::Nonzero(|input| !input.$field.is_empty())
        )
    };
}

macro_rules! int_field {
    ($input:ty, $field:ident, $flag:ident, $name:literal) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut $input, value| {
                input.$field = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input: &mut $input, matches| {
                input.$field = *matches.get_one::<i64>($flag.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}

macro_rules! operation {
    ($input:ident, $defaults:expr, $method:ident, $name:literal, $go:literal,
     $help:literal, $example:expr, $notes:expr, [$($flag:ident => $field:expr),* $(,)?]) => {
        operation!(Read; $input, $defaults, $method, $name, $go, $help, $example, $notes, [$($flag => $field),*])
    };
    ($kind:ident; $input:ident, $defaults:expr, $method:ident, $name:literal, $go:literal,
     $help:literal, $example:expr, $notes:expr, [$($flag:ident => $field:expr),* $(,)?]) => {{
        const INPUT: InputDescriptor<sdk::$input> = InputDescriptor {
            defaults: $defaults,
            fields: &[$($field),*],
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: Some(check_input_source),
            guard: None,
        };
        Operation {
            name: $name,
            sdk_operation: concat!("iam.", $go),
            short_help: $help,
            example: $example,
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: Kind::$kind,
            flags: &[$($flag),*],
            json_fields: &[],
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&INPUT, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation, operation, matches, &INPUT,
                    |ctx, config, input| Box::pin(async move {
                        let result = sdk::Client::new(config).$method(ctx, input.clone()).await;
                        dispatch::project_result(result, std::convert::identity)
                    }),
                ))
            })),
        }
    }};
}

mod policy_writes;
mod service_account_writes;
mod user_writes;

macro_rules! permission_change {
    ($input:ident, $method:ident, $name:literal, $go:literal, $help:literal,
     $reason:literal, [$($flag:ident => $field:expr),+ $(,)?]) => {
        permission_change!($input, $method, $name, $go, $help, $reason, &[], [$($flag => $field),+])
    };
    ($input:ident, $method:ident, $name:literal, $go:literal, $help:literal,
     $reason:literal, $notes:expr, [$($flag:ident => $field:expr),+ $(,)?]) => {{
        const INPUT: InputDescriptor<sdk::$input> = InputDescriptor {
            defaults: || sdk::$input::new("", ""),
            fields: &[$($field),+],
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: Some(check_input_source),
            guard: None,
        };
        Operation {
            name: $name,
            sdk_operation: concat!("iam.", $go),
            short_help: $help,
            example: None,
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: Kind::DestructiveWrite,
            flags: &[$($flag),+],
            json_fields: &[],
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&INPUT, |op, matches, invocation| {
                Box::pin(dispatch::management_with_confirmation(
                    invocation, op, matches, &INPUT,
                    |ctx, config, input| Box::pin(async move {
                        dispatch::project_result(sdk::Client::new(config).$method(ctx, input.clone()).await, std::convert::identity)
                    }),
                    concat!("iam ", $name, " ", $reason, "; pass --yes to confirm"),
                ))
            })),
        }
    }};
}

macro_rules! write_rule {
    ($identity:ident, $rank:expr) => {
        Rule {
            identity: stringify!($identity),
            matches: |error| error.detail::<sdk::WriteError>() == Some(&sdk::WriteError::$identity),
            name: Some(RuleName {
                rank: $rank,
                code: stringify!($identity),
                operation: RuleOperation::Omit,
                include_api_status: false,
            }),
            exit: Some(RuleExit::Failure),
            message: None,
        }
    };
}

pub(super) const SERVICE: Service = Service {
    name: "iam",
    short_help: "Callers, users, service accounts, groups, and policies",
    notes: &[
        "The guards documented below stop mistakes, not a caller that already holds IAM write rights: give agent profiles an IAM user without IAM write rights, and turn on read_only where they only read, so the server itself refuses what a guard would. A caller whose own type is a service account is refused on every write that targets an existing service account (update-service-account, delete-service-account, and reset-service-account-secret), since its own identity cannot be confirmed against a target's ID or ClientID.",
    ],
    error_rules: &[
        Rule {
            identity: "IamUserWriteUncertain",
            matches: |error| {
                matches!(
                    error.detail::<sdk::WriteError>(),
                    Some(
                        sdk::WriteError::UserWriteUncertain
                            | sdk::WriteError::UserCreateUncertain
                            | sdk::WriteError::OriginNotIam
                    )
                )
            },
            name: Some(RuleName {
                rank: 19,
                code: "RequestFailed",
                operation: RuleOperation::Omit,
                include_api_status: false,
            }),
            exit: Some(RuleExit::Failure),
            message: None,
        },
        write_rule!(SelfChange, 41),
        write_rule!(PrivilegedChange, 42),
        write_rule!(ManagedPolicy, 43),
        write_rule!(ResourceInUse, 44),
    ],
    operations: &[
        user_writes::CREATE,
        user_writes::DELETE,
        user_writes::RESET,
        user_writes::ENABLE_MFA,
        user_writes::DISABLE_MFA,
        permission_change!(
            AddUserToGroupInput, add_user_to_group, "add-user-to-group", "AddUserToGroup",
            "Add an IAM user to a group", "grants permissions", &["Reads the caller identity, IAM actions, user policy attachments, group memberships, and relevant policies. Refuses before the mutation, with error code SelfChange when the user is the caller or the group is one the caller already belongs to, and PrivilegedChange when the user or the group otherwise holds a privileged policy or has a protected member; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                GROUP_ID => required_string!(sdk::AddUserToGroupInput, group_id, GROUP_ID, "GroupID"),
                USER_ID => required_string!(sdk::AddUserToGroupInput, user_id, USER_ID, "UserID"),
            ]
        ),
        permission_change!(
            AttachGroupPolicyInput, attach_group_policy, "attach-group-policy", "AttachGroupPolicy",
            "Attach an IAM policy to a group", "grants permissions", &["Reads the caller identity, IAM actions, group memberships and policy attachments, and relevant policies. Refuses before the mutation, with error code SelfChange when the group is one the caller already belongs to, and PrivilegedChange when the policy grants an IAM write action or the group otherwise holds one or has a protected member; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::AttachGroupPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                GROUP_ID => required_string!(sdk::AttachGroupPolicyInput, group_id, GROUP_ID, "GroupID"),
            ]
        ),
        permission_change!(
            AttachServiceAccountPolicyInput, attach_service_account_policy, "attach-service-account-policy", "AttachServiceAccountPolicy",
            "Attach an IAM policy to a service account", "grants permissions", &["Reads the caller identity, IAM actions, the service account's policy attachments, and the relevant policies. Refuses before the mutation, with error code SelfChange when the caller's own type is a service account, and PrivilegedChange when the policy grants an IAM write action or the target service account already holds one; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::AttachServiceAccountPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                SERVICE_ACCOUNT_ID => required_string!(sdk::AttachServiceAccountPolicyInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
            ]
        ),
        permission_change!(
            AttachUserPolicyInput, attach_user_policy, "attach-user-policy", "AttachUserPolicy",
            "Attach an IAM policy to a user", "grants permissions", &["Reads the caller identity, IAM actions, user policy attachments, group memberships, and relevant policies. Refuses before the mutation, with error code SelfChange when the user is the caller, and PrivilegedChange when the policy grants an IAM write action or the user otherwise holds one, directly or through a group; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::AttachUserPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                USER_ID => required_string!(sdk::AttachUserPolicyInput, user_id, USER_ID, "UserID"),
            ]
        ),
        permission_change!(
            DetachGroupPolicyInput, detach_group_policy, "detach-group-policy", "DetachGroupPolicy",
            "Detach an IAM policy from a group", "removes permissions", &["Reads the caller identity, IAM actions, group memberships and policy attachments, and relevant policies. Refuses before the mutation, with error code SelfChange when the group is one the caller already belongs to, and PrivilegedChange when the policy grants an IAM write action or the group otherwise holds one or has a protected member; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::DetachGroupPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                GROUP_ID => required_string!(sdk::DetachGroupPolicyInput, group_id, GROUP_ID, "GroupID"),
            ]
        ),
        permission_change!(
            DetachServiceAccountPolicyInput, detach_service_account_policy, "detach-service-account-policy", "DetachServiceAccountPolicy",
            "Detach an IAM policy from a service account", "removes permissions", &["Reads the caller identity, IAM actions, the service account's policy attachments, and the relevant policies. Refuses before the mutation, with error code SelfChange when the caller's own type is a service account, and PrivilegedChange when the policy grants an IAM write action or the target service account already holds one; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::DetachServiceAccountPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                SERVICE_ACCOUNT_ID => required_string!(sdk::DetachServiceAccountPolicyInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
            ]
        ),
        permission_change!(
            DetachUserPolicyInput, detach_user_policy, "detach-user-policy", "DetachUserPolicy",
            "Detach an IAM policy from a user", "removes permissions", &["Reads the caller identity, IAM actions, user policy attachments, group memberships, and relevant policies. Refuses before the mutation, with error code SelfChange when the user is the caller, and PrivilegedChange when the policy grants an IAM write action or the user otherwise holds one, directly or through a group; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                POLICY_ID => required_string!(sdk::DetachUserPolicyInput, policy_id, POLICY_ID, "PolicyID"),
                USER_ID => required_string!(sdk::DetachUserPolicyInput, user_id, USER_ID, "UserID"),
            ]
        ),
        permission_change!(
            RemoveUserFromGroupInput, remove_user_from_group, "remove-user-from-group", "RemoveUserFromGroup",
            "Remove an IAM user from a group", "removes permissions", &["Reads the caller identity, IAM actions, user policy attachments, group memberships, and relevant policies. Refuses before the mutation, with error code SelfChange when the user is the caller or the group is one the caller already belongs to, and PrivilegedChange when the user or the group otherwise holds a privileged policy or has a protected member; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off."], [
                GROUP_ID => required_string!(sdk::RemoveUserFromGroupInput, group_id, GROUP_ID, "GroupID"),
                USER_ID => required_string!(sdk::RemoveUserFromGroupInput, user_id, USER_ID, "UserID"),
            ]
        ),
        policy_writes::CREATE,
        operation!(
            DestructiveWrite; DeletePolicyInput, || sdk::DeletePolicyInput::new(""), delete_policy,
            "delete-policy", "DeletePolicy", "Delete an unattached customer IAM policy",
            Some("greennode iam delete-policy --policy-id <policy-id> --yes"),
            &["Reads the caller, policy, and attachments. Refuses before the delete, with error code ManagedPolicy when the policy is managed, and ResourceInUse when it is attached to a group, an IAM user, or a service account; see the IAM design's guard rules."], [
                POLICY_ID => required_string!(sdk::DeletePolicyInput, policy_id, POLICY_ID, "PolicyID"),
            ]
        ),
        policy_writes::UPDATE,
        service_account_writes::CREATE,
        service_account_writes::RESET,
        operation!(
            DestructiveWrite; DeleteServiceAccountInput, || sdk::DeleteServiceAccountInput::new(""), delete_service_account,
            "delete-service-account", "DeleteServiceAccount", "Delete an IAM service account",
            Some("greennode iam delete-service-account --service-account-id <service-account-id> --yes"),
            &["Reads the caller identity, IAM actions, and the service account's policy attachments and policies. Refuses before the mutation, with error code SelfChange when the service account is the caller's own token, or the caller's own type is a service account (every service account target is refused then, not only the caller's own ID), and PrivilegedChange when the target holds a policy that grants an IAM write right; see the IAM design's guard rules. Neither guard has a flag or Input field that turns it off. The guard reads and the DELETE refuse redirects and never request the target; after a create-service-account secret-file failure, a redirect leaves cleanup unconfirmed."], [
                SERVICE_ACCOUNT_ID => required_string!(sdk::DeleteServiceAccountInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
            ]
        ),
        service_account_writes::UPDATE,
        operation!(
            Write; CreateGroupInput, || sdk::CreateGroupInput::new(""), create_group,
            "create-group", "CreateGroup", "Create an empty IAM group",
            Some("greennode iam create-group --name <name>"),
            &["Changes no one's rights and has no guard beyond read-only: a new group starts with no members and no attached policy, added only through add-user-to-group and attach-group-policy. Never retried after a failure that may have already reached the server: list groups by --name before creating it again rather than repeating this command."], [
                REQUIRED_NAME => required_string!(sdk::CreateGroupInput, name, REQUIRED_NAME, "Name"),
                DESCRIPTION => string_field!(sdk::CreateGroupInput, description, DESCRIPTION, "Description", Requirement::Optional),
            ]
        ),
        operation!(
            DestructiveWrite; DeleteGroupInput, || sdk::DeleteGroupInput::new(""), delete_group,
            "delete-group", "DeleteGroup", "Delete an empty IAM group",
            Some("greennode iam delete-group --group-id <group-id> --yes"),
            &["Reads the caller identity, group members, and policy attachments. Refuses before the delete, with error code ResourceInUse when the group has a member or an attached policy, protected or not: removing it would silently take rights from whatever it is attached to. See the IAM design's guard rules."], [
                GROUP_ID => required_string!(sdk::DeleteGroupInput, group_id, GROUP_ID, "GroupID"),
            ]
        ),
        operation!(
            GetCallerIdentityInput,
            sdk::GetCallerIdentityInput::default,
            get_caller_identity,
            "get-caller-identity",
            "GetCallerIdentity",
            "Read the caller identity",
            None,
            &[],
            []
        ),
        operation!(
            GetGroupInput, || sdk::GetGroupInput::new(""), get_group,
            "get-group", "GetGroup", "Read an IAM group", Some("greennode iam get-group --group-id <group-id> --query Group"), &[], [
                GROUP_ID => required_string!(sdk::GetGroupInput, group_id, GROUP_ID, "GroupID"),
            ]
        ),
        operation!(
            GetPolicyInput, || sdk::GetPolicyInput::new(""), get_policy,
            "get-policy", "GetPolicy", "Read an IAM policy", Some("greennode iam get-policy --policy-id <policy-id> --query Policy"), &[], [
                POLICY_ID => required_string!(sdk::GetPolicyInput, policy_id, POLICY_ID, "PolicyID"),
            ]
        ),
        operation!(
            GetServiceAccountInput, || sdk::GetServiceAccountInput::new(""), get_service_account,
            "get-service-account", "GetServiceAccount", "Read an IAM service account", Some("greennode iam get-service-account --service-account-id <service-account-id> --query ServiceAccount"), &["Use list-service-account-policies --service-account-id <id> to see attached policies."], [
                SERVICE_ACCOUNT_ID => required_string!(sdk::GetServiceAccountInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
            ]
        ),
        operation!(
            GetUserInput, || sdk::GetUserInput::new(""), get_user,
            "get-user", "GetUser", "Read an IAM user", Some("greennode iam get-user --user-id <user-id> --query User"), &[
            "Returns nullable MFA factor state under User.MFA, with Email and GoogleAuthenticator factors and nullable Verified and Enabled booleans. Missing or null means unknown, not false. Contact details and factor secrets are omitted. See [IAM](https://github.com/dannyota/vngcloud/blob/v1.8.7/docs/wiki/IAM.md#google-mfa). Use list-user-policies --user-id <id> and list-user-groups --user-id <id> to see attached policies and group memberships.",
        ], [
                USER_ID => required_string!(sdk::GetUserInput, user_id, USER_ID, "UserID"),
            ]
        ),
        operation!(
            ListActionsInput,
            sdk::ListActionsInput::default,
            list_actions,
            "list-actions",
            "ListActions",
            "List IAM actions",
            None,
            &[],
            []
        ),
        operation!(
            ListGroupPoliciesInput, || sdk::ListGroupPoliciesInput::new(""), list_group_policies,
            "list-group-policies", "ListGroupPolicies", "List policies attached to an IAM group", None, &["Returns Items and nullable PageNumber, PageSize, TotalItems, and TotalPages from the response. Missing metadata stays null; zero is a real value. Use the existing --page and --size inputs for continuation, and do not infer completeness when metadata is missing."], [
                GROUP_ID => required_string!(sdk::ListGroupPoliciesInput, group_id, GROUP_ID, "GroupID"),
                PAGE => int_field!(sdk::ListGroupPoliciesInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListGroupPoliciesInput, size, SIZE, "Size"),
            ]
        ),
        operation!(
            ListGroupsInput,
            sdk::ListGroupsInput::default,
            list_groups,
            "list-groups",
            "ListGroups",
            "List IAM groups",
            None,
            &[],
            []
        ),
        operation!(
            ListPoliciesInput, sdk::ListPoliciesInput::default, list_policies,
            "list-policies", "ListPolicies", "List IAM policies", None, &["Returns Items and nullable PageNumber, PageSize, TotalItems, and TotalPages from the response. Missing metadata stays null; zero is a real value. Use the existing --page and --size inputs for continuation, and do not infer completeness when metadata is missing."], [
                NAME => string_field!(sdk::ListPoliciesInput, name, NAME, "Name", Requirement::Optional),
                PAGE => int_field!(sdk::ListPoliciesInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListPoliciesInput, size, SIZE, "Size"),
            ]
        ),
        operation!(
            ListPolicyAttachmentsInput, || sdk::ListPolicyAttachmentsInput::new(""), list_policy_attachments,
            "list-policy-attachments", "ListPolicyAttachments", "List the principals attached to an IAM policy", None, &[], [
                POLICY_ID => required_string!(sdk::ListPolicyAttachmentsInput, policy_id, POLICY_ID, "PolicyID"),
            ]
        ),
        operation!(
            ListServiceAccountPoliciesInput, || sdk::ListServiceAccountPoliciesInput::new(""), list_service_account_policies,
            "list-service-account-policies", "ListServiceAccountPolicies", "List policies attached to a service account", None, &["Returns Items and nullable PageNumber, PageSize, TotalItems, and TotalPages from the response. Missing metadata stays null; zero is a real value. Use the existing --page and --size inputs for continuation, and do not infer completeness when metadata is missing."], [
                SERVICE_ACCOUNT_ID => required_string!(sdk::ListServiceAccountPoliciesInput, service_account_id, SERVICE_ACCOUNT_ID, "ServiceAccountID"),
                PAGE => int_field!(sdk::ListServiceAccountPoliciesInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListServiceAccountPoliciesInput, size, SIZE, "Size"),
            ]
        ),
        operation!(
            ListServiceAccountsInput, sdk::ListServiceAccountsInput::default, list_service_accounts,
            "list-service-accounts", "ListServiceAccounts", "List IAM service accounts", None, &["Use list-service-account-policies --service-account-id <id> to see attached policies."], [
                NAME => string_field!(sdk::ListServiceAccountsInput, name, NAME, "Name", Requirement::Optional),
                PAGE => int_field!(sdk::ListServiceAccountsInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListServiceAccountsInput, size, SIZE, "Size"),
            ]
        ),
        operation!(
            ListUserGroupsInput, || sdk::ListUserGroupsInput::new(""), list_user_groups,
            "list-user-groups", "ListUserGroups", "List the groups containing an IAM user", None, &[], [
                USER_ID => required_string!(sdk::ListUserGroupsInput, user_id, USER_ID, "UserID"),
            ]
        ),
        operation!(
            ListUserPoliciesInput, || sdk::ListUserPoliciesInput::new(""), list_user_policies,
            "list-user-policies", "ListUserPolicies", "List policies attached to an IAM user", None, &["Returns Items and nullable PageNumber, PageSize, TotalItems, and TotalPages from the response. Missing metadata stays null; zero is a real value. Use the existing --page and --size inputs for continuation, and do not infer completeness when metadata is missing."], [
                USER_ID => required_string!(sdk::ListUserPoliciesInput, user_id, USER_ID, "UserID"),
                PAGE => int_field!(sdk::ListUserPoliciesInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListUserPoliciesInput, size, SIZE, "Size"),
            ]
        ),
        operation!(
            ListUsersInput, sdk::ListUsersInput::default, list_users,
            "list-users", "ListUsers", "List IAM users", None, &["--name adds the server's observed case-insensitive substring filter; compare exact usernames and IDs before reconciliation. A name match proves current state only, never ownership of a create or its password. Paging remains one zero-based page, with default size 10000. Returns Items and nullable PageNumber, PageSize, TotalItems, and TotalPages from the response. Missing metadata stays null; zero is a real value. Use the existing --page and --size inputs for continuation, and do not infer completeness when metadata is missing. Use list-user-policies --user-id <id> and list-user-groups --user-id <id> to see attached policies and group memberships."], [
                PAGE => int_field!(sdk::ListUsersInput, page, PAGE, "Page"),
                SIZE => int_field!(sdk::ListUsersInput, size, SIZE, "Size"),
                NAME => string_field!(sdk::ListUsersInput, name, NAME, "Name", Requirement::Optional),
            ]
        ),
        operation!(
            Write; UpdateGroupInput, || sdk::UpdateGroupInput::new(""), update_group,
            "update-group", "UpdateGroup", "Update an IAM group name or description",
            Some("greennode iam update-group --group-id <group-id> --description <description>"),
            &["Changes no one's rights and has no guard beyond read-only. Sends a full PATCH, reading the group first to fill Name when left unset, since the request requires a name either way; Description is sent only when set, and left as is otherwise."], [
                GROUP_ID => required_string!(sdk::UpdateGroupInput, group_id, GROUP_ID, "GroupID"),
                OPTIONAL_NAME => string_field!(sdk::UpdateGroupInput, name, OPTIONAL_NAME, "Name", Requirement::Optional, Some),
                OPTIONAL_DESCRIPTION => string_field!(sdk::UpdateGroupInput, description, OPTIONAL_DESCRIPTION, "Description", Requirement::Optional, Some),
            ]
        ),
    ],
};
