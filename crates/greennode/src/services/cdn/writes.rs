use serde_json::value::RawValue;

use greennode_sdk::cdn::{
    Client, DeleteWebAcceleratorInput, DisableWebAcceleratorInput, EnableWebAcceleratorInput,
    PurgePathsInput, RuleActionInput, UpdateWebAcceleratorInput, UpstreamInput,
};

use super::check_input;
use crate::cli::dispatch;
use crate::cli::input::{
    InputDescriptor, InputField, JsonSetter, JsonShape, NestedField, Requirement, decode_integer,
    decode_list, decode_member, decode_struct,
};
use crate::cli::op::{Field, Handler, Kind, Operation};

struct Input {
    update: UpdateWebAcceleratorInput,
    cdn_domain: String,
    paths: Vec<String>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            update: UpdateWebAcceleratorInput::new(""),
            cdn_domain: String::new(),
            paths: Vec::new(),
        }
    }
}

const fn field(name: &'static str, go_type: &'static str, required: bool) -> Field {
    Field {
        name,
        go_type,
        required,
    }
}

const CDN_ID: Field = field("cdn-id", "string", true);
const CDN_DOMAIN: Field = field("cdn-domain", "string", true);
const NO_WAIT: Field = field("no-wait", "bool", false);
const LB_TYPE: Field = field("lb-type", "*string", false);
const CERTIFICATE_ID: Field = field("certificate-id", "*string", false);
const ORIGIN_HOST_HEADER: Field = field("origin-host-header", "*string", false);
const SET_RULE_ACTIONS: Field = field("SetRuleActions", "[]cdn.RuleActionInput", false);
const REMOVE_RULE_ACTIONS: Field = field("RemoveRuleActions", "[]string", false);
const UPSTREAMS: Field = field("Upstreams", "[]cdn.UpstreamInput", false);
const FAIL_OVER_ERROR_CODES: Field = field("FailOverErrorCodes", "[]string", false);
const C_NAMES: Field = field("CNames", "[]string", false);
const PATHS: Field = field("Paths", "[]string", true);

macro_rules! bind {
    ($name:expr, $flag:expr, $requirement:expr, $($key:ident).+, $setter:expr) => {
        InputField {
            json_name: $name,
            flag: $flag,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.$($key).+ = serde_json::from_value(value).map_err(|_| ())?;
                Ok(())
            }),
            set_flag: $setter,
            requirement: $requirement,
        }
    };
}

macro_rules! required_string {
    ($name:literal, $flag:ident, $($key:ident).+) => {
        bind!($name, Some($flag), Requirement::Nonzero(|input| !input.$($key).+.is_empty()), $($key).+, Some(|input, matches| {
            input.$($key).+ = matches.get_one::<String>($flag.name).cloned().ok_or(())?;
            Ok(())
        }))
    };
}

macro_rules! optional_string {
    ($name:literal, $flag:ident, $member:ident) => {
        bind!(
            $name,
            Some($flag),
            Requirement::Optional,
            update.$member,
            Some(|input, matches| {
                input.update.$member = matches.get_one::<String>($flag.name).cloned();
                Ok(())
            })
        )
    };
}

const ID_INPUT: InputField<Input> = required_string!("CDNID", CDN_ID, update.cdn_id);
const NO_WAIT_INPUT: InputField<Input> = bind!(
    "NoWait",
    Some(NO_WAIT),
    Requirement::Optional,
    update.no_wait,
    Some(|input, matches| {
        input.update.no_wait = *matches.get_one::<bool>(NO_WAIT.name).ok_or(())?;
        Ok(())
    })
);

const fn descriptor(fields: &'static [InputField<Input>]) -> InputDescriptor<Input> {
    InputDescriptor {
        defaults: Input::default,
        fields,
        allow_json: true,
        allow_query: true,
        project_binding: None,
        pre_guard: Some(check_input),
        guard: None,
    }
}

const DELETE_INPUT: InputDescriptor<Input> = descriptor(&[ID_INPUT]);
const TOGGLE_INPUT: InputDescriptor<Input> = descriptor(&[ID_INPUT, NO_WAIT_INPUT]);
const PURGE_INPUT: InputDescriptor<Input> = descriptor(&[
    required_string!("CDNDomain", CDN_DOMAIN, cdn_domain),
    bind!(
        PATHS.name,
        None,
        Requirement::Nonzero(|input| !input.paths.is_empty()),
        paths,
        None
    ),
]);
const RULE_ACTION_FIELDS: [NestedField<(Option<String>, String)>; 2] = [
    NestedField::scalar("Name", |row, raw| {
        row.0 = Some(decode_member(raw)?);
        Ok(())
    }),
    NestedField::scalar("Value", |row, raw| {
        row.1 = decode_member(raw)?;
        Ok(())
    }),
];

fn rule_action(raw: &RawValue) -> Result<RuleActionInput, ()> {
    let (name, value) = decode_struct(raw, (None, String::new()), &RULE_ACTION_FIELDS)?;
    Ok(RuleActionInput {
        name: name.ok_or(())?,
        value,
    })
}

const UPSTREAM_FIELDS: [NestedField<(UpstreamInput, Option<String>)>; 6] = [
    NestedField::scalar("ID", |row, raw| {
        row.0.id = decode_member(raw)?;
        Ok(())
    }),
    NestedField::scalar("Priority", |row, raw| {
        row.0.priority = decode_integer(raw)?;
        Ok(())
    }),
    NestedField::scalar("IPAddress", |row, raw| {
        row.1 = Some(decode_member(raw)?);
        Ok(())
    }),
    NestedField::scalar("UpstreamType", |row, raw| {
        row.0.upstream_type = decode_member(raw)?;
        Ok(())
    }),
    NestedField::nullable("OriginValue", |row, raw| {
        row.0.origin_value = decode_member(raw)?;
        Ok(())
    }),
    NestedField::scalar("UseSSL", |row, raw| {
        row.0.use_ssl = decode_member(raw)?;
        Ok(())
    }),
];

fn upstream(raw: &RawValue) -> Result<UpstreamInput, ()> {
    let initial = UpstreamInput {
        id: String::new(),
        priority: 0,
        ip_address: String::new(),
        upstream_type: String::new(),
        origin_value: None,
        use_ssl: false,
    };
    let (mut upstream, ip_address) = decode_struct(raw, (initial, None), &UPSTREAM_FIELDS)?;
    upstream.ip_address = ip_address.ok_or(())?;
    Ok(upstream)
}

const UPDATE_INPUT: InputDescriptor<Input> = descriptor(&[
    ID_INPUT,
    InputField {
        set_json: JsonSetter::Structured(
            JsonShape::ObjectArray(&RULE_ACTION_FIELDS),
            |input, raw| {
                input.update.set_rule_actions = decode_list(raw, rule_action)?;
                Ok(())
            },
        ),
        ..bind!(
            SET_RULE_ACTIONS.name,
            None,
            Requirement::Optional,
            update.set_rule_actions,
            None
        )
    },
    bind!(
        REMOVE_RULE_ACTIONS.name,
        None,
        Requirement::Optional,
        update.remove_rule_actions,
        None
    ),
    InputField {
        set_json: JsonSetter::Structured(JsonShape::ObjectArray(&UPSTREAM_FIELDS), |input, raw| {
            input.update.upstreams = decode_list(raw, upstream)?;
            Ok(())
        }),
        ..bind!(
            UPSTREAMS.name,
            None,
            Requirement::Optional,
            update.upstreams,
            None
        )
    },
    optional_string!("LBType", LB_TYPE, lb_type),
    bind!(
        FAIL_OVER_ERROR_CODES.name,
        None,
        Requirement::Optional,
        update.fail_over_error_codes,
        None
    ),
    optional_string!("CertificateID", CERTIFICATE_ID, certificate_id),
    optional_string!("OriginHostHeader", ORIGIN_HOST_HEADER, origin_host_header),
    bind!(
        C_NAMES.name,
        None,
        Requirement::Optional,
        update.c_names,
        None
    ),
    NO_WAIT_INPUT,
]);

macro_rules! write {
    ($name:literal, $sdk:literal, $help:literal, $kind:ident, $method:ident, $input:ident, $value:expr, $flags:expr, $json:expr, $notes:expr, $example:expr) => {
        Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: Some($example),
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: Kind::$kind,
            flags: $flags,
            json_fields: $json,
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation,
                    operation,
                    matches,
                    &$input,
                    |ctx, config, input| {
                        Box::pin(async move {
                            let value = ($value)(input);
                            let result = Client::new(config).$method(ctx, value).await;
                            dispatch::project_result(result, std::convert::identity)
                        })
                    },
                ))
            })),
        }
    };
}

pub(super) const UPDATE: Operation = write!(
    "update-web-accelerator",
    "cdn.UpdateWebAccelerator",
    "Update a Web Accelerator",
    Write,
    update_web_accelerator,
    UPDATE_INPUT,
    |input: &Input| input.update.clone(),
    &[CDN_ID, LB_TYPE, CERTIFICATE_ID, ORIGIN_HOST_HEADER, NO_WAIT],
    &[
        SET_RULE_ACTIONS,
        REMOVE_RULE_ACTIONS,
        UPSTREAMS,
        FAIL_OVER_ERROR_CODES,
        C_NAMES
    ],
    &[
        "Requires detail with explicit status and matching CDN ID before writing. Merges changes into a fresh CDN read. Use --cli-input-json for every list. --no-wait makes one follow-up read and skips the settle wait."
    ],
    "greennode cdn update-web-accelerator --cdn-id <cdn-id> --cli-input-json file://changes.json"
);

pub(super) const DELETE: Operation = write!(
    "delete-web-accelerator",
    "cdn.DeleteWebAccelerator",
    "Delete a Web Accelerator",
    DestructiveWrite,
    delete_web_accelerator,
    DELETE_INPUT,
    |input: &Input| DeleteWebAcceleratorInput::new(&input.update.cdn_id),
    &[CDN_ID],
    &[],
    &[
        "Requires detail with explicit status and matching CDN ID before deleting. Deletes the CDN and its generated CNAME target. Pass --yes to confirm."
    ],
    "greennode cdn delete-web-accelerator --cdn-id <cdn-id> --yes"
);

pub(super) const ENABLE: Operation = write!(
    "enable-web-accelerator",
    "cdn.EnableWebAccelerator",
    "Enable a Web Accelerator",
    Write,
    enable_web_accelerator,
    TOGGLE_INPUT,
    |input: &Input| EnableWebAcceleratorInput {
        cdn_id: input.update.cdn_id.clone(),
        no_wait: input.update.no_wait,
    },
    &[CDN_ID, NO_WAIT],
    &[],
    &[
        "Requires detail with explicit status and matching CDN ID before toggling. Returns WebAccelerator and Changed. It confirms with reads at 0, 2, 4, and 8 seconds. --no-wait skips only the settle wait. A CDN that does not settle prints its last read on stdout and exits 1."
    ],
    "greennode cdn enable-web-accelerator --cdn-id <cdn-id>"
);

pub(super) const DISABLE: Operation = write!(
    "disable-web-accelerator",
    "cdn.DisableWebAccelerator",
    "Disable a Web Accelerator",
    DestructiveWrite,
    disable_web_accelerator,
    TOGGLE_INPUT,
    |input: &Input| DisableWebAcceleratorInput {
        cdn_id: input.update.cdn_id.clone(),
        no_wait: input.update.no_wait,
    },
    &[CDN_ID, NO_WAIT],
    &[],
    &[
        "Requires detail with explicit status and matching CDN ID before toggling. Returns WebAccelerator and Changed. It confirms with reads at 0, 2, 4, and 8 seconds. --no-wait skips only the settle wait. A CDN that does not settle prints its last read on stdout and exits 1."
    ],
    "greennode cdn disable-web-accelerator --cdn-id <cdn-id> --yes"
);

pub(super) const PURGE: Operation = write!(
    "purge-paths",
    "cdn.PurgePaths",
    "Purge exact cached CDN paths",
    Write,
    purge_paths,
    PURGE_INPUT,
    |input: &Input| PurgePathsInput::new(&input.cdn_domain, input.paths.clone()),
    &[CDN_DOMAIN],
    &[PATHS],
    &[
        "Purges exact cached paths. Supply Paths through --cli-input-json. Wait at least 30 seconds before another purge of the same CDN. Each purge consumes the package's daily purge limit; the Basic package permits five per day."
    ],
    "greennode cdn purge-paths --cdn-domain <cdn-domain> --cli-input-json '{\"Paths\":[\"/<path>\"]}'"
);

#[cfg(test)]
mod origin_tests {
    use super::*;
    use clap::{Arg, Command};

    #[tokio::test]
    async fn purge_json_excludes_secret_capable_paths() {
        let secret = "/asset?token=toy-token";
        let document =
            serde_json::json!({"CDNDomain": "public-cdn-domain", "Paths": [secret]}).to_string();
        let matches = Command::new("test")
            .arg(Arg::new(CDN_DOMAIN.name).long(CDN_DOMAIN.name))
            .try_get_matches_from(["test"])
            .unwrap();
        greennode_sdk::testing::flow_check_composite_scope("purge path origin", &[], None, async {
            assert!(
                crate::cli::input::parse(&PURGE_INPUT, &matches, Some(&document), None).is_ok()
            );
            assert!(greennode_sdk::testing::flow_origin_contains(
                "public-cdn-domain"
            ));
            assert!(!greennode_sdk::testing::flow_origin_contains(secret));
        })
        .await;
    }
}
