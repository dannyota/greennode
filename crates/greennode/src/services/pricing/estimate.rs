mod output;
mod schema;

use crate::cli::Invocation;
use crate::cli::dispatch::{self, ExecutionFailure, ExecutionResult, FutureResult, OutputView};
use crate::cli::input::{InputDescriptor, InputError, InputField, JsonChecks, Requirement};
use crate::cli::op::{Field, Handler, Kind, Operation, SelectedOperation};
use clap::ArgMatches;
use greennode_sdk::pricing::{Client, EstimateInput};
use greennode_sdk::{Config, RequestContext};

const REQUESTS: Field = Field {
    name: "max-requests",
    go_type: "int",
    required: false,
};
const PARTIAL: Field = Field {
    name: "allow-partial",
    go_type: "bool",
    required: false,
};
const JSON_FIELDS: &[Field] = &[
    Field {
        name: "Servers",
        go_type: "[]pricing.EstimateServer",
        required: false,
    },
    Field {
        name: "Volumes",
        go_type: "[]pricing.EstimateVolume",
        required: false,
    },
    Field {
        name: "PublicIPs",
        go_type: "[]pricing.EstimatePublicIP",
        required: false,
    },
    Field {
        name: "Storage",
        go_type: "[]pricing.EstimateStorage",
        required: false,
    },
];

macro_rules! json_group {
    ($name:literal, $field:ident) => {
        InputField {
            json_name: $name,
            flag: None,
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.$field = serde_json::from_value(value).map_err(|_| ())?;
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

const INPUT: InputDescriptor<EstimateInput> = InputDescriptor {
    defaults: EstimateInput::default,
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(|_, raw| match raw {
        None | Some("") => Err(invalid("setup")),
        Some(raw) if !raw.starts_with("file://") && raw.len() > 1 << 20 => {
            Err(InputError("--cli-input-json: estimate exceeds 1 MiB"))
        }
        _ => Ok(()),
    }),
    guard: Some(|input, _| input.validate().map_err(invalid)),
    fields: &[
        json_group!("Servers", servers),
        json_group!("Volumes", volumes),
        json_group!("PublicIPs", public_ips),
        json_group!("Storage", storage),
        InputField {
            json_name: "MaxRequests",
            flag: Some(REQUESTS),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.max_requests = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.max_requests = *matches.get_one::<i64>("max-requests").ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        },
        InputField {
            json_name: "AllowPartial",
            flag: Some(PARTIAL),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input, value| {
                input.allow_partial = value.as_bool().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.allow_partial = *matches.get_one::<bool>("allow-partial").ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        },
    ],
};

fn invalid(field: &str) -> InputError {
    InputError(match field {
        "MaxRequests" => "--cli-input-json: invalid estimate field at MaxRequests",
        "Key" => "--cli-input-json: invalid estimate field at Key",
        "Quantity" => "--cli-input-json: invalid estimate field at Quantity",
        "ZoneID"
        | "FlavorID"
        | "ImageID"
        | "RootDiskTypeID"
        | "disk size/type pair"
        | "DataDiskTypeID"
        | "DataDiskEncryptionTypeID"
        | "encryption" => "--cli-input-json: invalid estimate field at Servers[]",
        "Size" | "volume selectors" | "EncryptionTypeID" => {
            "--cli-input-json: invalid estimate field at Volumes[]"
        }
        "ServerKey association" => {
            "--cli-input-json: invalid estimate field at Volumes[].ServerKey"
        }
        "IP Type" => "--cli-input-json: invalid estimate field at PublicIPs[].Type",
        "IP Kind" => "--cli-input-json: invalid estimate field at PublicIPs[].Kind",
        "storage type or quota" => "--cli-input-json: invalid estimate field at Storage[]",
        _ => "--cli-input-json: invalid estimate field at setup",
    })
}

fn check_json(bytes: &[u8]) -> Result<(), InputError> {
    schema::validate(bytes)?;
    let setup: EstimateInput = serde_json::from_slice(bytes).map_err(|_| invalid("setup"))?;
    setup.validate().map_err(invalid)
}

fn read_error(error: InputError) -> InputError {
    InputError(match error.0 {
        "--cli-input-json: cannot open file" => "--cli-input-json: cannot open estimate file",
        "--cli-input-json: cannot inspect file" | "--cli-input-json: file must be regular" => {
            "--cli-input-json: estimate requires a regular file"
        }
        "--cli-input-json: cannot read file" => "--cli-input-json: cannot read estimate file",
        "--cli-input-json: file too large" => "--cli-input-json: estimate exceeds 1 MiB",
        other => other,
    })
}

pub(crate) const ESTIMATE_HELP: &str =
    "Estimate specified monthly setup costs without buying resources.

Supply a strict JSON setup with required Quantity on every row. Servers include
their root and bundled data disk; Volumes count additional disks independently.
Unverified IP kinds stay unknown. Known subtotal and nullable requested total
exclude usage and unsupported products. Inspect Coverage and RequestedComplete;
processing can succeed with unknown prices. Partial errors exit 1.

Prices are VND, with VAT as returned, for independent units in this account.
Quotes reserve no price or capacity and never represent a complete bill.
See the pricing CLI reference for the full JSON schema and examples.";

pub(super) const ESTIMATE: Operation = Operation {
    name: "estimate",
    sdk_operation: "pricing.Estimate",
    short_help: "Estimate specified monthly setup costs",
    example: Some(
        "greennode pricing estimate --cli-input-json file://setup.json --allow-partial --max-requests 100 --output table",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Read,
    flags: &[REQUESTS, PARTIAL],
    json_fields: JSON_FIELDS,
    extra_flags: &[],
    notes: &[
        "Prices specified recurring components without ordering resources. Read-only\nprofiles can run this command. Quotes reserve neither prices nor capacity.\nQuantities project independent monthly units, without bulk discounts or shared\nallowances. All sums use VND, with VAT as returned; no extra VAT or discount is\napplied. This is an account-scoped estimate, not a commitment or a complete bill.",
        "Supply one JSON object, inline or with --cli-input-json file://setup.json.\nBoth forms have a 1 MiB cap. Files must be regular files; FIFOs and directories\nrefuse before authentication. Duplicate, unknown, and case-mismatched fields at\nevery depth, trailing values, and nesting beyond 16 levels refuse with exit 2.\nJSON cannot supply credentials, endpoints, headers, or order options. Explicit\n--allow-partial and --max-requests override valid JSON controls.",
        "Each row needs a unique Key and Quantity from 1 to 1000. At most 1000 rows and\n10000 summed quantities are allowed. Servers need explicit zone, flavor, image,\nroot size, and root type IDs. Pricing requires unlicensed Ubuntu with a usable\nminimum root size; other images can remain unknown. Explicit catalog zones are\neligible for quotes regardless of their enabled flag. Use returned encryption type keys,\nnever encryption key material.\nDataDiskSize and DataDiskTypeID specify one bundled disk per server unit,\nalready included in its quote. Volumes are additional disks counted once;\ntheir Quantity is never multiplied by a server group's Quantity. ServerKey\nrecords intended association only, requiring the same zone and an encrypted\nserver root for an encrypted associated volume. No attachment occurs.",
        "PublicIPs Kind is public-vip, floating-ip, external-interface, or reservation.\nOnly public-vip accepts and requires Type: public, public-vm, or public-mkp.\nOther IP products remain unknown, without a free-IP deduction. Storage uses an\nexact returned Type, positive QuotaGB per package, and optional Region. Omitted\nRegion uses configured resolution, normally HCM04 for hcm-3 or HAN02 for han-1.",
        "Example setup.json; replace synthetic selectors with returned catalog IDs:",
        "```json\n{\n  \"Servers\": [{\"Key\": \"web\", \"Quantity\": 2, \"ZoneID\": \"zone-1\",\n    \"FlavorID\": \"flavor-1\", \"ImageID\": \"image-1\", \"RootDiskSize\": 20,\n    \"RootDiskTypeID\": \"type-1\", \"DataDiskSize\": 30,\n    \"DataDiskTypeID\": \"type-1\"}],\n  \"Volumes\": [{\"Key\": \"extra\", \"Quantity\": 3, \"ServerKey\": \"web\",\n    \"ZoneID\": \"zone-1\", \"VolumeTypeID\": \"type-1\", \"Size\": 10}],\n  \"PublicIPs\": [{\"Key\": \"ip\", \"Kind\": \"floating-ip\", \"Quantity\": 2}],\n  \"Storage\": [{\"Key\": \"objects\", \"Quantity\": 1, \"Type\": \"Gold\",\n    \"QuotaGB\": 30}]\n}\n```",
        "JSON prints the full output. Table/text show unit prices, extended amounts,\nquantities, and separate per-unit breakdowns labeled included in server quote.\nNil amounts display as unknown. Known monthly subtotal sums valid amounts;\nRequested monthly total (specified components only) stays unknown unless every\nrequested row is quoted and processing completes. Display rounds to two\ndecimals only. Inspect Total.RequestedComplete and Coverage in automation;\nMetadata.Complete describes processing, while Total.CostComplete is always\nfalse. Exit 0 includes deliberate unknown and inapplicable results.",
        "Bandwidth packages, vServer traffic, object egress/requests, software licenses,\nNAT, load balancers, backups, snapshots, PAYG, and negotiated discounts/credits\nremain unknown or excluded. Unspecified IP costs are excluded. Table/text and\nevery query, including JSON queries, print coverage and the estimate caveat on\nstderr so a query cannot hide those limits.",
        "Errors normally return no output. --allow-partial preserves surviving rows,\nprints partial output on stdout and a structured error on stderr, and uses\nexit 1 even with --query. Failed rows retain unknown amounts. Authentication,\nthrottling, cancellation, and runtime limits stop further work; invalid setup\ninput always refuses the whole call. Arithmetic overflow also uses exit 1.\nThe request budget defaults to 500, accepts 1..2000, and counts logical reads\nand quotes rather than units or authentication. One invocation shares a\nten-minute deadline and serial request pacing. Authentication and token-cache waits honor the caller’s deadline and cancellation.\nSee [Billing and Pricing](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/Billing-and-Pricing.md) for the SDK estimate.",
    ],
    handler: Some(Handler::new(&INPUT, execute)),
};

fn execute<'a>(
    selected: SelectedOperation,
    matches: &'a ArgMatches,
    invocation: &'a mut Invocation<'_>,
) -> FutureResult<'a, u8> {
    Box::pin(dispatch::management_custom(
        invocation,
        selected,
        matches,
        &INPUT,
        run,
        OutputView {
            custom: Some(output::render),
            ..OutputView::default()
        },
        Some(JsonChecks {
            custom_keys: true,
            validate: check_json,
            read_error,
            normalize: None,
        }),
    ))
}

fn run<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a EstimateInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config).estimate(ctx, input.clone()).await,
            |result| result,
        )
        .map_err(|mut failure| {
            if let ExecutionFailure::Sdk(failure) = &mut failure {
                failure.query_partial = true;
            }
            failure
        })
    })
}
