use super::*;
use crate::cli::input::{JsonSetter, NestedField, decode_list, decode_member, decode_struct};
use serde_json::{Value, value::RawValue};

const POLICY_NAME: Field = flag("name", "string", true);
const ACTION: Field = flag("action", "string", true);

macro_rules! option_field {
    ($field:ident, $flag:ident, $name:literal, $ty:ty, $decode:expr) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input: &mut _, value| {
                input.$field = Some(($decode)(value).ok_or(())?);
                Ok(())
            }),
            set_flag: Some(|input: &mut _, matches| {
                input.$field = Some(matches.get_one::<$ty>($flag.name).ok_or(())?.clone());
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}

macro_rules! json_list {
    ($field:ident, $name:literal, $decode:ident, $into:expr) => {
        InputField {
            json_name: $name,
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Raw(|input: &mut _, value| {
                input.$field = ($into)($decode(value)?);
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

fn rules(raw: &RawValue) -> Result<Vec<sdk::PolicyRuleInput>, ()> {
    decode_list(raw, |item| {
        decode_struct(
            item,
            sdk::PolicyRuleInput::default(),
            &[
                NestedField::scalar("Type", |rule, raw| {
                    rule.r#type = decode_member(raw)?;
                    Ok(())
                }),
                NestedField::scalar("CompareType", |rule, raw| {
                    rule.compare_type = decode_member(raw)?;
                    Ok(())
                }),
                NestedField::scalar("Value", |rule, raw| {
                    rule.value = decode_member(raw)?;
                    Ok(())
                }),
            ],
        )
    })
}

const UPDATE_ACTION: Field = flag("action", "*string", false);
const REDIRECT_POOL_ID: Field = flag("redirect-pool-id", "string", false);
const UPDATE_REDIRECT_POOL_ID: Field = flag("redirect-pool-id", "*string", false);
const REDIRECT_URL: Field = flag("redirect-url", "string", false);
const UPDATE_REDIRECT_URL: Field = flag("redirect-url", "*string", false);
const REDIRECT_HTTP_CODE: Field = flag("redirect-http-code", "int", false);
const UPDATE_REDIRECT_HTTP_CODE: Field = flag("redirect-http-code", "*int", false);
const KEEP_QUERY_STRING: Field = flag("keep-query-string", "bool", false);
const UPDATE_KEEP_QUERY_STRING: Field = flag("keep-query-string", "*bool", false);

pub(super) const CREATE_POLICY: Operation = operation!(
    @kind Kind::Write,
    CreatePolicyInput, create_policy, "create-policy", "CreatePolicy", "Create a listener policy",
    "greennode loadbalancer create-policy --load-balancer-id <load-balancer-id> --listener-id <listener-id> --name <name> --action <action>",
    &["Rules comes only through --cli-input-json, a list of objects each with Type, CompareType, and Value all required, for example '{\"Rules\":[{\"Type\":\"PATH\",\"CompareType\":\"STARTS_WITH\",\"Value\":\"/api\"}]}'. --action REDIRECT_TO_POOL requires --redirect-pool-id and refuses --redirect-url, --redirect-http-code, and --keep-query-string; REDIRECT_TO_URL requires --redirect-url and refuses --redirect-pool-id. Each write sends only the redirect fields its action carries. Another --action value reaches the server as given. --no-wait returns submitted redirect fields and rules without confirmation."], [
        LOAD_BALANCER_ID => required_id!(sdk::CreatePolicyInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        LISTENER_ID => required_id!(sdk::CreatePolicyInput, listener_id, LISTENER_ID, "ListenerID"),
        POLICY_NAME => required_id!(sdk::CreatePolicyInput, name, POLICY_NAME, "Name"),
        ACTION => required_id!(sdk::CreatePolicyInput, action, ACTION, "Action"),
        REDIRECT_POOL_ID => string_field!(sdk::CreatePolicyInput, redirect_pool_id, REDIRECT_POOL_ID, "RedirectPoolID", Requirement::Optional),
        REDIRECT_URL => string_field!(sdk::CreatePolicyInput, redirect_url, REDIRECT_URL, "RedirectURL", Requirement::Optional),
        REDIRECT_HTTP_CODE => int_field!(redirect_http_code, REDIRECT_HTTP_CODE, "RedirectHTTPCode"),
        KEEP_QUERY_STRING => optional_bool!(keep_query_string, KEEP_QUERY_STRING, "KeepQueryString"),
        NO_WAIT => optional_bool!(no_wait, NO_WAIT, "NoWait"),
    ], [
        flag("Rules", "[]loadbalancer.PolicyRuleInput", false) => json_list!(rules, "Rules", rules, std::convert::identity),
    ]
);

pub(super) const UPDATE_POLICY: Operation = operation!(
    @kind Kind::Write,
    UpdatePolicyInput, update_policy, "update-policy", "UpdatePolicy", "Update a listener policy",
    "greennode loadbalancer update-policy --load-balancer-id <load-balancer-id> --listener-id <listener-id> --policy-id <policy-id> --action <action>",
    &["At least one field must be set, checked before any request (InvalidUsage). Reads the policy, applies every set field, and sends the body for the merged action with the read values for the rest. A REDIRECT_TO_POOL action sends only redirectPoolId, and REDIRECT_TO_URL sends only redirectUrl, redirectHttpCode, and keepQueryString. A --cli-input-json Rules replaces the whole rule list; leaving it unset resends the rules read, refusing the write instead if one of them reads back missing Type, CompareType, or Value. The merged --action and redirect fields are checked exactly as create-policy checks them, so --redirect-http-code on a pool policy is refused. --no-wait returns submitted redirect fields and rules without confirmation."], [
        LOAD_BALANCER_ID => required_id!(sdk::UpdatePolicyInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        LISTENER_ID => required_id!(sdk::UpdatePolicyInput, listener_id, LISTENER_ID, "ListenerID"),
        POLICY_ID => required_id!(sdk::UpdatePolicyInput, policy_id, POLICY_ID, "PolicyID"),
        UPDATE_ACTION => option_field!(action, UPDATE_ACTION, "Action", String, |value: Value| value.as_str().map(str::to_owned)),
        UPDATE_REDIRECT_POOL_ID => option_field!(redirect_pool_id, UPDATE_REDIRECT_POOL_ID, "RedirectPoolID", String, |value: Value| value.as_str().map(str::to_owned)),
        UPDATE_REDIRECT_URL => option_field!(redirect_url, UPDATE_REDIRECT_URL, "RedirectURL", String, |value: Value| value.as_str().map(str::to_owned)),
        UPDATE_REDIRECT_HTTP_CODE => option_field!(redirect_http_code, UPDATE_REDIRECT_HTTP_CODE, "RedirectHTTPCode", i64, |value: Value| value.as_i64()),
        UPDATE_KEEP_QUERY_STRING => option_field!(keep_query_string, UPDATE_KEEP_QUERY_STRING, "KeepQueryString", bool, |value: Value| value.as_bool()),
        NO_WAIT => optional_bool!(no_wait, NO_WAIT, "NoWait"),
    ], [
        flag("Rules", "*[]loadbalancer.PolicyRuleInput", false) => json_list!(rules, "Rules", rules, Some),
    ]
);
