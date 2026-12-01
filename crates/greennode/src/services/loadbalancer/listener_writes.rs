use std::net::Ipv4Addr;

use super::*;
use crate::cli::input::{
    JsonSetter, JsonShape, NestedField, decode_list, decode_member, decode_strings, decode_struct,
};
use serde_json::{Value, value::RawValue};

const NAME_REQUIRED: Field = flag("name", "string", true);
const PROTOCOL: Field = flag("protocol", "string", true);
const PORT: Field = flag("port", "int", true);
const CIDRS_REQUIRED: Field = flag("allowed-cidrs", "string", true);
const CIDRS: Field = flag("allowed-cidrs", "string", false);

const CIDRS_REQUIRED_MESSAGE: &str =
    "--allowed-cidrs is required (or set AllowedCIDRs through --cli-input-json)";
const PUBLIC_CREATE_MESSAGE: &str = "create-listener: AllowedCIDRs has an entry outside every private range (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10); pass --yes to confirm";
const PUBLIC_UPDATE_MESSAGE: &str = "update-listener: AllowedCIDRs has an entry outside every private range (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10); pass --yes to confirm";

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
    ($field:ident, $name:literal, $decode:ident, $into:expr, $shape:expr) => {
        InputField {
            json_name: $name,
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Structured($shape, |input: &mut _, raw| {
                input.$field = ($into)($decode(raw)?);
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

macro_rules! cidr_field {
    ($flag:ident, $into:expr) => {
        InputField {
            json_name: "AllowedCIDRs",
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Raw(|input: &mut _, raw| {
                input.allowed_cidrs = ($into)(decode_strings(raw)?);
                Ok(())
            }),
            set_flag: Some(|input: &mut _, matches| {
                let text = matches.get_one::<String>($flag.name).ok_or(())?;
                input.allowed_cidrs = ($into)(split_cidrs(text));
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}

macro_rules! listener_op {
    ($input:ident, $method:ident, $name:literal, $go:literal, $help:literal, $example:literal,
     $notes:expr, $guard:ident, [$($flag:ident => $field:expr),* $(,)?], [$($json_flag:expr => $json_field:expr),+ $(,)?]) => {{
        const INPUT: InputDescriptor<sdk::$input> = InputDescriptor {
            defaults: sdk::$input::default,
            fields: &[$($field,)* $($json_field,)*],
            allow_json: true,
            allow_query: true,
            project_binding: None,
            pre_guard: Some(check_input_source),
            guard: Some($guard),
        };
        Operation {
            name: $name,
            sdk_operation: concat!("loadbalancer.", $go),
            short_help: $help,
            example: Some($example),
            presence_required_fields: &[],
            inherited_bindings: &[],
            kind: Kind::Write,
            flags: &[$($flag),*],
            json_fields: &[$($json_flag),*],
            extra_flags: &[],
            notes: $notes,
            handler: Some(Handler::new(&INPUT, |operation, matches, invocation| {
                Box::pin(dispatch::management_with_view(
                    invocation, operation, matches, &INPUT,
                    |ctx, config, input| Box::pin(async move {
                        let result = sdk::Client::new(config).$method(ctx, input.clone()).await;
                        dispatch::project_result(result, std::convert::identity)
                    }),
                    OutputView::default(),
                ))
            })),
        }
    }};
}

const HEADER_FIELDS: [NestedField<sdk::ListenerInsertHeader>; 2] = [
    NestedField::scalar("headerName", |header, raw| {
        header.header_name = decode_member(raw)?;
        Ok(())
    }),
    NestedField::scalar("headerValue", |header, raw| {
        header.header_value = decode_member(raw)?;
        Ok(())
    }),
];

fn headers(raw: &RawValue) -> Result<Vec<sdk::ListenerInsertHeader>, ()> {
    decode_list(raw, |item| {
        decode_struct(item, sdk::ListenerInsertHeader::default(), &HEADER_FIELDS)
    })
}

fn split_cidrs(value: &str) -> Vec<String> {
    if value.is_empty() {
        Vec::new()
    } else {
        value
            .split(',')
            .map(|part| part.trim().to_owned())
            .collect()
    }
}

fn private_cidr(value: &str) -> bool {
    let Some((address, bits)) = value.split_once('/') else {
        return false;
    };
    let Ok(address) = address.parse::<Ipv4Addr>() else {
        return false;
    };
    let Ok(length) = bits.parse::<u8>() else {
        return false;
    };
    if length > 32 || bits.starts_with('+') || (bits.starts_with('0') && bits.len() > 1) {
        return false;
    }
    let address = u32::from(address);
    let private = [
        (0x0a000000, 8_u8),
        (0xac100000, 12),
        (0xc0a80000, 16),
        (0x64400000, 10),
    ];
    private.into_iter().any(|(network, bits)| {
        length >= bits && (address >> (32 - bits)) == (network >> (32 - bits))
    })
}

fn confirm_cidrs(
    matches: &ArgMatches,
    cidrs: &[String],
    message: &'static str,
) -> Result<(), InputError> {
    if matches.get_one::<bool>("yes").copied().unwrap_or(false)
        || cidrs.iter().all(|cidr| private_cidr(cidr))
    {
        Ok(())
    } else {
        Err(InputError(message))
    }
}

fn guard_create(input: &sdk::CreateListenerInput, matches: &ArgMatches) -> Result<(), InputError> {
    if input.allowed_cidrs.is_empty() {
        return Err(InputError(CIDRS_REQUIRED_MESSAGE));
    }
    confirm_cidrs(matches, &input.allowed_cidrs, PUBLIC_CREATE_MESSAGE)
}

fn guard_update(input: &sdk::UpdateListenerInput, matches: &ArgMatches) -> Result<(), InputError> {
    confirm_cidrs(
        matches,
        input.allowed_cidrs.as_deref().unwrap_or_default(),
        PUBLIC_UPDATE_MESSAGE,
    )
}

const DEFAULT_POOL_ID: Field = flag("default-pool-id", "string", false);
const UPDATE_DEFAULT_POOL_ID: Field = flag("default-pool-id", "*string", false);
const TIMEOUT_CLIENT: Field = flag("timeout-client", "int", false);
const UPDATE_TIMEOUT_CLIENT: Field = flag("timeout-client", "*int", false);
const TIMEOUT_MEMBER: Field = flag("timeout-member", "int", false);
const UPDATE_TIMEOUT_MEMBER: Field = flag("timeout-member", "*int", false);
const TIMEOUT_CONNECTION: Field = flag("timeout-connection", "int", false);
const UPDATE_TIMEOUT_CONNECTION: Field = flag("timeout-connection", "*int", false);
const DEFAULT_CERTIFICATE_ID: Field = flag("default-certificate-id", "string", false);
const UPDATE_DEFAULT_CERTIFICATE_ID: Field = flag("default-certificate-id", "*string", false);
const CLIENT_CERTIFICATE_ID: Field = flag("client-certificate-id", "string", false);
const UPDATE_CLIENT_CERTIFICATE_ID: Field = flag("client-certificate-id", "*string", false);

pub(super) const CREATE_LISTENER: Operation = listener_op!(
    CreateListenerInput, create_listener, "create-listener", "CreateListener", "Create a load balancer listener",
    "greennode loadbalancer create-listener --load-balancer-id <load-balancer-id> --name <name> --protocol HTTP --port <port> --allowed-cidrs 10.0.0.0/24",
    &["--allowed-cidrs is a comma-separated list of IPv4 CIDR prefixes with no host bits set, such as 10.0.0.0/24,203.0.113.0/28; it is required, with no default, unlike VNG Cloud's own SDK, which sends 0.0.0.0/0. Any entry outside every private range (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10) needs --yes: it may open the ports this listener names to outside the account's own network, more so on a load balancer created with a Scheme other than Internal. --protocol HTTPS requires --default-certificate-id; any other protocol refuses --default-certificate-id, --client-certificate-id, and a --cli-input-json CertificateIDs alike, refusing the command the moment any single one of them is set. CertificateIDs comes only through --cli-input-json, per the design's nested fields, as does --cli-input-json's InsertHeaders. A 0 --timeout-client, --timeout-member, or --timeout-connection sends the server's own default (50, 50, and 5 seconds). An HTTP listener on a load balancer reachable from outside the account's own network serves cleartext: nothing encrypts traffic between the client and the load balancer. --no-wait returns submitted timeouts, pools, certificates, CIDRs, and headers without confirmation."], guard_create, [
        LOAD_BALANCER_ID => required_id!(sdk::CreateListenerInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        NAME_REQUIRED => required_id!(sdk::CreateListenerInput, name, NAME_REQUIRED, "Name"),
        PROTOCOL => required_id!(sdk::CreateListenerInput, protocol, PROTOCOL, "Protocol"),
        PORT => InputField { requirement: Requirement::Nonzero(|input: &sdk::CreateListenerInput| input.port != 0), ..int_field!(port, PORT, "Port") },
        DEFAULT_POOL_ID => string_field!(sdk::CreateListenerInput, default_pool_id, DEFAULT_POOL_ID, "DefaultPoolID", Requirement::Optional),
        TIMEOUT_CLIENT => int_field!(timeout_client, TIMEOUT_CLIENT, "TimeoutClient"),
        TIMEOUT_MEMBER => int_field!(timeout_member, TIMEOUT_MEMBER, "TimeoutMember"),
        TIMEOUT_CONNECTION => int_field!(timeout_connection, TIMEOUT_CONNECTION, "TimeoutConnection"),
        DEFAULT_CERTIFICATE_ID => string_field!(sdk::CreateListenerInput, default_certificate_id, DEFAULT_CERTIFICATE_ID, "DefaultCertificateID", Requirement::Optional),
        CLIENT_CERTIFICATE_ID => string_field!(sdk::CreateListenerInput, client_certificate_id, CLIENT_CERTIFICATE_ID, "ClientCertificateID", Requirement::Optional),
        NO_WAIT => optional_bool!(no_wait, NO_WAIT, "NoWait"),
        CIDRS_REQUIRED => cidr_field!(CIDRS_REQUIRED, std::convert::identity),
    ], [
        flag("CertificateIDs", "[]string", false) => json_list!(certificate_ids, "CertificateIDs", decode_strings, std::convert::identity, JsonShape::Any),
        flag("InsertHeaders", "[]loadbalancer.ListenerInsertHeader", false) => json_list!(insert_headers, "InsertHeaders", headers, std::convert::identity, JsonShape::ObjectArray(&HEADER_FIELDS)),
    ]
);

pub(super) const UPDATE_LISTENER: Operation = listener_op!(
    UpdateListenerInput, update_listener, "update-listener", "UpdateListener", "Update a load balancer listener",
    "greennode loadbalancer update-listener --load-balancer-id <load-balancer-id> --listener-id <listener-id> --timeout-client <timeout-client>",
    &["At least one field must be set, checked before any request (InvalidUsage). Reads the listener, applies every set field, and sends the full body with the read values for the rest. --allowed-cidrs takes the same comma-separated value create-listener's does; leaving it unset keeps the listener's own value, and a set one needs --yes for an entry outside every private range (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10) the same way. An explicitly empty --allowed-cidrs reaches the SDK as a non-nil, empty list, which it refuses (InvalidUsage) rather than send, since an empty list would open or close the listener to everyone depending on the server's own interpretation. The merged certificate fields are checked against the listener's own, unchangeable Protocol exactly as create-listener checks them; CertificateIDs comes only through --cli-input-json. --no-wait returns submitted timeouts, pools, certificates, CIDRs, and headers without confirmation."], guard_update, [
        LOAD_BALANCER_ID => required_id!(sdk::UpdateListenerInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        LISTENER_ID => required_id!(sdk::UpdateListenerInput, listener_id, LISTENER_ID, "ListenerID"),
        UPDATE_DEFAULT_POOL_ID => option_field!(default_pool_id, UPDATE_DEFAULT_POOL_ID, "DefaultPoolID", String, |value: Value| value.as_str().map(str::to_owned)),
        UPDATE_TIMEOUT_CLIENT => option_field!(timeout_client, UPDATE_TIMEOUT_CLIENT, "TimeoutClient", i64, |value: Value| value.as_i64()),
        UPDATE_TIMEOUT_MEMBER => option_field!(timeout_member, UPDATE_TIMEOUT_MEMBER, "TimeoutMember", i64, |value: Value| value.as_i64()),
        UPDATE_TIMEOUT_CONNECTION => option_field!(timeout_connection, UPDATE_TIMEOUT_CONNECTION, "TimeoutConnection", i64, |value: Value| value.as_i64()),
        UPDATE_DEFAULT_CERTIFICATE_ID => option_field!(default_certificate_id, UPDATE_DEFAULT_CERTIFICATE_ID, "DefaultCertificateID", String, |value: Value| value.as_str().map(str::to_owned)),
        UPDATE_CLIENT_CERTIFICATE_ID => option_field!(client_certificate_id, UPDATE_CLIENT_CERTIFICATE_ID, "ClientCertificateID", String, |value: Value| value.as_str().map(str::to_owned)),
        NO_WAIT => optional_bool!(no_wait, NO_WAIT, "NoWait"),
        CIDRS => cidr_field!(CIDRS, Some),
    ], [
        flag("CertificateIDs", "*[]string", false) => json_list!(certificate_ids, "CertificateIDs", decode_strings, Some, JsonShape::Any),
        flag("InsertHeaders", "*[]loadbalancer.ListenerInsertHeader", false) => json_list!(insert_headers, "InsertHeaders", headers, Some, JsonShape::ObjectArray(&HEADER_FIELDS)),
    ]
);
