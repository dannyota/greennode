use std::{fs::OpenOptions, io::Read};

use greennode_sdk::storage::*;
use greennode_sdk::{Config, RequestContext};

use super::*;
use crate::cli::dispatch::{ExecutionResult, FutureResult, LocalError};
use crate::cli::input::{self, JsonSetter, NestedField};

macro_rules! bucket_notes {
    ($($detail:literal),* $(,)?) => {
        &[concat!(
            "`--project-id` is the global flag and takes a vStorage project ID from list-projects, not the account's vServer project: the environment variable and the profile setting do not fill it. Give it as --project-id or as ProjectID in --cli-input-json; the command exits 2 without either. `Region` is a vStorage region name or UUID from `storage list-regions`, set only through `--cli-input-json`. Empty maps the global `--region`: `hcm-3` to `HCM04` and `han-1` to `HAN02`."
            $(, " ", $detail)*
        )]
    };
}

const BUCKET: Field = field("bucket", "string", true);
const ENCRYPTION: Field = field("encryption", "bool", false);
const NO_WAIT: Field = field("no-wait", "bool", false);
const ENABLED: Field = field("enabled", "*bool", true);
const POLICY: Field = field("policy", "string", true);
const RULES: Field = field("Rules", "[]storage.CORSRule", true);

macro_rules! project_field {
    () => {
        InputField {
            json_name: "ProjectID",
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.project_id = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Nonzero(|input| !input.project_id.is_empty()),
        }
    };
}

macro_rules! bucket_field {
    ($name:literal, $field:ident) => {
        InputField {
            json_name: $name,
            flag: Some(BUCKET),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.$field = value.as_str().ok_or(())?.to_owned();
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.$field = flags.get_one::<String>(BUCKET.name).ok_or(())?.clone();
                Ok(())
            }),
            requirement: Requirement::Nonzero(|input| !input.$field.is_empty()),
        }
    };
}

macro_rules! bool_field {
    ($name:literal, $flag:ident, $field:ident) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.$field = value.as_bool().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.$field = *flags.get_one::<bool>($flag.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Optional,
        }
    };
}

macro_rules! enabled_field {
    () => {
        InputField {
            json_name: "Enabled",
            flag: Some(ENABLED),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input, value| {
                input.enabled = Some(value.as_bool().ok_or(())?);
                Ok(())
            }),
            set_flag: Some(|input, flags| {
                input.enabled = Some(*flags.get_one::<bool>(ENABLED.name).ok_or(())?);
                Ok(())
            }),
            requirement: Requirement::Nonzero(|input| input.enabled.is_some()),
        }
    };
}

macro_rules! input {
    ($name:ident, $ty:ty $(, $field:expr)*) => {
        const $name: InputDescriptor<$ty> = InputDescriptor {
            project_binding: Some(("ProjectID", |input, project| input.project_id = project.into())),
            ..descriptor(<$ty>::default, &[region!(), project_field!() $(, $field)*])
        };
    };
}

input!(LIST_INPUT, ListBucketsInput);
input!(GET_INPUT, GetBucketInput, bucket_field!("Bucket", bucket));
input!(
    CREATE_INPUT,
    CreateBucketInput,
    bucket_field!("Bucket", bucket),
    bool_field!("Encryption", ENCRYPTION, encryption)
);
input!(
    DELETE_INPUT,
    DeleteBucketInput,
    bucket_field!("Bucket", bucket),
    bool_field!("NoWait", NO_WAIT, no_wait)
);
input!(
    GET_CORS_INPUT,
    GetBucketCORSInput,
    bucket_field!("Bucket", bucket)
);
input!(
    PUT_CORS_INPUT,
    PutBucketCORSInput,
    bucket_field!("Bucket", bucket),
    InputField {
        json_name: "Rules",
        flag: None,
        secret: false,
        nullable: false,
        set_json: JsonSetter::Raw(|input, raw| {
            input.rules = input::decode_list(raw, decode_rule)?;
            Ok(())
        }),
        set_flag: None,
        requirement: Requirement::Presence,
    }
);
input!(
    DELETE_CORS_INPUT,
    DeleteBucketCORSInput,
    bucket_field!("Bucket", bucket)
);
input!(
    GET_ENCRYPTION_INPUT,
    GetBucketEncryptionInput,
    bucket_field!("BucketName", bucket_name)
);
const PUT_ENCRYPTION_INPUT: InputDescriptor<PutBucketEncryptionInput> = InputDescriptor {
    project_binding: Some(("ProjectID", |input, project| {
        input.project_id = project.into()
    })),
    guard: Some(|input, _| {
        if input.enabled.is_none() {
            return Err(InputError(
                "--enabled=true or --enabled=false is required; JSON Enabled must be non-null",
            ));
        }
        Ok(())
    }),
    ..descriptor(
        PutBucketEncryptionInput::default,
        &[
            region!(),
            project_field!(),
            bucket_field!("BucketName", bucket_name),
            enabled_field!(),
        ],
    )
};
input!(
    GET_VERSIONING_INPUT,
    GetBucketVersioningInput,
    bucket_field!("Bucket", bucket)
);
input!(
    PUT_VERSIONING_INPUT,
    PutBucketVersioningInput,
    bucket_field!("Bucket", bucket),
    enabled_field!()
);
input!(
    GET_POLICY_INPUT,
    GetBucketPolicyInput,
    bucket_field!("Bucket", bucket)
);
input!(
    DELETE_POLICY_INPUT,
    DeleteBucketPolicyInput,
    bucket_field!("Bucket", bucket)
);
input!(
    PUT_POLICY_INPUT,
    PutBucketPolicyInput,
    bucket_field!("Bucket", bucket),
    InputField {
        json_name: "Policy",
        flag: Some(POLICY),
        secret: false,
        nullable: false,
        set_json: JsonSetter::Value(|input, value| {
            input.policy = value.as_str().ok_or(())?.into();
            Ok(())
        }),
        set_flag: Some(|input, flags| {
            input.policy = flags.get_one::<String>(POLICY.name).ok_or(())?.clone();
            Ok(())
        }),
        requirement: Requirement::Nonzero(|input| !input.policy.is_empty()),
    }
);

fn decode_rule(raw: &serde_json::value::RawValue) -> Result<CORSRule, ()> {
    const FIELDS: &[NestedField<CORSRule>] = &[
        NestedField::collection("AllowedOrigins", |rule, raw| {
            rule.allowed_origins = optional_strings(raw)?;
            Ok(())
        }),
        NestedField::collection("AllowedMethods", |rule, raw| {
            rule.allowed_methods = optional_strings(raw)?;
            Ok(())
        }),
        NestedField::collection("AllowedHeaders", |rule, raw| {
            rule.allowed_headers = optional_strings(raw)?;
            Ok(())
        }),
        NestedField::scalar("MaxAgeSeconds", |rule, raw| {
            rule.max_age_seconds = input::decode_integer(raw)?;
            Ok(())
        }),
        NestedField::scalar("ExposeAllowedHeaders", |rule, raw| {
            rule.expose_allowed_headers = input::decode_member(raw)?;
            Ok(())
        }),
        NestedField::collection("ExposedHeaders", |rule, raw| {
            rule.exposed_headers = optional_strings(raw)?;
            Ok(())
        }),
    ];
    input::decode_struct(raw, CORSRule::default(), FIELDS)
}

fn optional_strings(raw: &serde_json::value::RawValue) -> Result<Option<Vec<String>>, ()> {
    (raw.get() != "null")
        .then(|| input::decode_strings(raw))
        .transpose()
}

macro_rules! operation {
    (@example) => { None };
    (@example $example:expr) => { $example };
    ($const:ident, $name:literal, $sdk:literal, $help:literal, $kind:ident, $input:ident, $method:ident, $flags:expr, $extra:expr, $json:expr, $notes:expr, $presence:expr $(, $example:expr)?) => {
        pub(super) const $const: Operation = Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            example: operation!(@example $($example)?),
            presence_required_fields: $presence,
            inherited_bindings: &[PROJECT],
            kind: Kind::$kind,
            flags: $flags,
            extra_flags: $extra,
            json_fields: $json,
            notes: $notes,
            handler: Some(Handler::new(&$input, |operation, matches, invocation| {
                Box::pin(dispatch::management(
                    invocation,
                    operation,
                    matches,
                    &$input,
                    |ctx, config, input| {
                        Box::pin(async move {
                            dispatch::project_result(
                                Client::new(config).$method(ctx, input.clone()).await,
                                std::convert::identity,
                            )
                        })
                    },
                ))
            })),
        };
    };
}

operation!(
    LIST,
    "list-buckets",
    "storage.ListBuckets",
    "List buckets",
    Read,
    LIST_INPUT,
    list_buckets,
    &[],
    &[],
    &[REGION],
    bucket_notes!(
        "The API returns every bucket in one call; a response with more fails instead of printing a partial list."
    ),
    &[]
);
operation!(
    GET,
    "get-bucket",
    "storage.GetBucket",
    "Get bucket details",
    Read,
    GET_INPUT,
    get_bucket,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(),
    &[]
);
operation!(
    CREATE,
    "create-bucket",
    "storage.CreateBucket",
    "Create a bucket",
    Write,
    CREATE_INPUT,
    create_bucket,
    &[BUCKET, ENCRYPTION],
    &[],
    &[REGION],
    bucket_notes!(
        "Sends the console body for a bucket without object lock, then reads the bucket back and prints it. Use lowercase letters, digits, and hyphens. Names that fail the SDK’s local path check are refused before any request. The server may reject other names with error code 112. If the create fails in a way that may have reached the server, the message says the bucket may exist: check with get-bucket before running it again. `--encryption` enables server-managed default encryption before success, also on an existing bucket. Omission or `--encryption=false` does not disable encryption. Encryption applies to uploads only; objects stored before enabling stay unencrypted, and objects written while enabled stay encrypted after disabling. Create and enable are not atomic; delay uploads until success. `BucketEncryptionIncomplete` (exit 1) means the bucket exists but setup failed: run get-bucket-encryption, then put-bucket-encryption --enabled=true if needed after fixing the cause. Do not upload backups until a read confirms true."
    ),
    &[]
);
operation!(
    DELETE,
    "delete-bucket",
    "storage.DeleteBucket",
    "Delete an empty bucket",
    DestructiveWrite,
    DELETE_INPUT,
    delete_bucket,
    &[BUCKET, NO_WAIT],
    &[],
    &[REGION],
    bucket_notes!(
        "Needs `--yes`: a deleted bucket cannot be restored. It reads the bucket first. A bucket with objects returns `BucketNotEmpty` (exit 1) before sending DELETE. Empty the bucket with an S3 client, then run it again. An absent or negative object count, negative usage, or positive usage with zero objects also returns `BucketNotEmpty`. Stop all writers first: the server deletes contents too. There is no force option. DELETE sends once without retries, auth resends, or redirects. An ambiguous result is NotSettled: read with get-bucket, never resend DELETE. A validated HTTP-200 refusal with envelope code 404 remains NotFound (exit 4). The server deletes asynchronously, so the command then reads the bucket every second for up to 30 seconds and returns when it is gone; `--no-wait` skips the wait and returns once the server accepts the delete. If the bucket is still readable when the wait ends, the error code is `NotSettled` (exit 1): the delete was accepted, so do not repeat it, and check with get-bucket later."
    ),
    &[]
);
operation!(
    GET_CORS,
    "get-bucket-cors",
    "storage.GetBucketCORS",
    "Get bucket CORS rules",
    Read,
    GET_CORS_INPUT,
    get_bucket_cors,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(
        "Prints `{\"Rules\": [...]}`, and an empty list for a bucket with no rules. Each rule has `AllowedOrigins` and `AllowedMethods` (`GET`, `PUT`, `POST`, `DELETE`, `HEAD`), and optionally `AllowedHeaders` and `MaxAgeSeconds`. `ExposedHeaders` is a response field. Set `ExposeAllowedHeaders` to `true` in an input rule to expose its `AllowedHeaders`. The list must be non-empty when exposure is enabled."
    ),
    &[]
);
operation!(
    PUT_CORS,
    "put-bucket-cors",
    "storage.PutBucketCORS",
    "Replace bucket CORS rules",
    Write,
    PUT_CORS_INPUT,
    put_bucket_cors,
    &[BUCKET],
    &[],
    &[REGION, RULES],
    bucket_notes!(
        "`Rules` come through `--cli-input-json`, inline or `file://<path>`, and replace every rule of the bucket. Each rule has `AllowedOrigins` and `AllowedMethods` (`GET`, `PUT`, `POST`, `DELETE`, `HEAD`), and optionally `AllowedHeaders` and `MaxAgeSeconds`. `ExposedHeaders` is a response field. Set `ExposeAllowedHeaders` to `true` in an input rule to expose its `AllowedHeaders`. The list must be non-empty when exposure is enabled. The rules are checked before any request: an empty list, a rule with no origin or no method, an origin with more than one `*`, an unknown method, or a negative `MaxAgeSeconds` exits 2. The server’s own refusals are error code `114` or `400` (exit 1) and keep the previous rules. After an ambiguous failure, read get-bucket-cors to check the current rules. It needs no `--yes`, since another put or a delete-bucket-cors undoes it. To remove every rule, run delete-bucket-cors."
    ),
    &[],
    Some(
        r#"greennode storage put-bucket-cors --project-id <project-id> --bucket <bucket> --cli-input-json '{"Rules":[{"AllowedOrigins":["https://app.example.com"],"AllowedMethods":["GET"]}]}'"#
    )
);
operation!(
    DELETE_CORS,
    "delete-bucket-cors",
    "storage.DeleteBucketCORS",
    "Delete bucket CORS rules",
    Write,
    DELETE_CORS_INPUT,
    delete_bucket_cors,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(
        "Removes every CORS rule; a bucket with none also succeeds, so a repeat delete succeeds. It needs no `--yes`, since put-bucket-cors restores rules. A browser's next preflight is refused."
    ),
    &[]
);
operation!(
    GET_POLICY,
    "get-bucket-policy",
    "storage.GetBucketPolicy",
    "Get a bucket policy",
    Read,
    GET_POLICY_INPUT,
    get_bucket_policy,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(
        "Prints `{\"Policy\": \"<document as a string>\"}`, and an empty string for a bucket with no policy. The server re-serializes the document, so compare decoded documents, not bytes. The policy template, which grants object work and nothing on the bucket's settings, is on the SDK page [Bucket policy](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/Storage-Bucket-Policy.md)."
    ),
    &[]
);
operation!(
    DELETE_POLICY,
    "delete-bucket-policy",
    "storage.DeleteBucketPolicy",
    "Delete a bucket policy",
    Write,
    DELETE_POLICY_INPUT,
    delete_bucket_policy,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(
        "Removes the bucket's policy; a bucket with no policy also succeeds, so a repeat delete succeeds. It needs no `--yes`, since put-bucket-policy restores a policy. After it, a key attached to a service account has no rights in the bucket. The data plane follows within about a second."
    ),
    &[]
);
operation!(
    GET_ENCRYPTION,
    "get-bucket-encryption",
    "storage.GetBucketEncryption",
    "Get bucket default encryption",
    Read,
    GET_ENCRYPTION_INPUT,
    get_bucket_encryption,
    &[],
    &[BUCKET],
    &[REGION, field("BucketName", "string", false)],
    bucket_notes!(
        "Reads server-managed default encryption and prints `Enabled`. `--bucket` names the bucket; JSON uses `BucketName`."
    ),
    &[]
);
operation!(
    PUT_ENCRYPTION,
    "put-bucket-encryption",
    "storage.PutBucketEncryption",
    "Set and confirm bucket default encryption",
    Write,
    PUT_ENCRYPTION_INPUT,
    put_bucket_encryption,
    &[ENABLED],
    &[BUCKET],
    &[REGION, field("BucketName", "string", true)],
    bucket_notes!(
        "Sets server-managed default encryption. Needs `--enabled=true` or `--enabled=false`; omitted or null JSON `Enabled` exits 2 before any request. `--bucket` names the bucket; JSON uses `BucketName`. Encryption applies to uploads only; objects stored before enabling stay unencrypted, and objects written while enabled stay encrypted after disabling. In `HCM04`, S3 copy of an encrypted object fails with 501 `NotImplemented`, so copy, move, and rename do not work for encrypted data there; `HAN02` is unverified. Confirms the state with one read. On `NotSettled` (exit 1), read get-bucket-encryption before writing again. Needs no `--yes` or prompt. A read-only profile refuses the write before any request."
    ),
    &["enabled"],
    Some(
        "greennode storage put-bucket-encryption --project-id <project-id> --bucket <bucket> --enabled=true"
    )
);
operation!(
    GET_VERSIONING,
    "get-bucket-versioning",
    "storage.GetBucketVersioning",
    "Get bucket versioning",
    Read,
    GET_VERSIONING_INPUT,
    get_bucket_versioning,
    &[BUCKET],
    &[],
    &[REGION],
    bucket_notes!(
        "Prints `Enabled` and `Status`, the server's `Off`, `Enabled`, or `Suspended`. A bucket reads `Off` only until the first put-bucket-versioning; versioning never returns to `Off` once enabled, and a suspended bucket reads `Suspended`."
    ),
    &[]
);
operation!(
    PUT_VERSIONING,
    "put-bucket-versioning",
    "storage.PutBucketVersioning",
    "Enable or suspend bucket versioning",
    Write,
    PUT_VERSIONING_INPUT,
    put_bucket_versioning,
    &[BUCKET, ENABLED],
    &[],
    &[REGION],
    bucket_notes!(
        "Needs `--enabled=true` or `--enabled=false`; without it the command exits 2 before any request, so it never suspends versioning by default. `false` means `Suspended`, not `Off`: the stored versions stay. While versioning is on, overwrites and deletes keep old versions, which use quota and make delete-bucket refuse the bucket. It needs no `--yes`. Another put can switch between `Enabled` and `Suspended`. The change shows on the next get-bucket-versioning."
    ),
    &["enabled"],
    Some(
        "greennode storage put-bucket-versioning --project-id <project-id> --bucket <bucket> --enabled=true"
    )
);

pub(super) const PUT_POLICY: Operation = Operation {
    name: "put-bucket-policy",
    sdk_operation: "storage.PutBucketPolicy",
    short_help: "Replace a bucket policy",
    example: Some(
        "greennode storage put-bucket-policy --project-id <project-id> --bucket <bucket> --policy file://policy.json",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[PROJECT],
    kind: Kind::Write,
    flags: &[BUCKET, POLICY],
    extra_flags: &[],
    json_fields: &[REGION],
    notes: bucket_notes!(
        "`--policy` takes the document as JSON text or as `file://<path>`. A put replaces the whole policy. A document that is not a JSON object with a non-empty `Statement` array is refused with exit 2 before any request. The server refuses a document it cannot parse with error code `400` or `114` (exit 1). The server does not check principals: a policy that names no real principal is accepted and grants nothing, so copy `PrincipalARN` from ensure-service-account-principal and check access with the attached key. Needs `--yes` when an `Allow` statement's `Principal` contains `*` (the string, or the `AWS` string or list): that can let anyone on the internet use the bucket as the statement allows. A `Deny` statement with `*` needs no `--yes`. Other policies need no `--yes`, since a repeat put or a delete-bucket-policy undoes them. The data plane follows within about a second. The policy template, which grants object work and nothing on the bucket's settings, is on the SDK page [Bucket policy](https://github.com/dannyota/vngcloud/blob/v1.8.0/docs/wiki/Storage-Bucket-Policy.md)."
    ),
    handler: Some(Handler::new(
        &PUT_POLICY_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_with_merged_guard(
                invocation,
                operation,
                matches,
                &PUT_POLICY_INPUT,
                put_policy,
                policy_guard,
            ))
        },
    )),
};

fn put_policy<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a PutBucketPolicyInput,
) -> FutureResult<'a, ExecutionResult> {
    Box::pin(async move {
        dispatch::project_result(
            Client::new(config)
                .put_bucket_policy(ctx, input.clone())
                .await,
            std::convert::identity,
        )
    })
}

fn policy_guard(
    input: &mut PutBucketPolicyInput,
    flags: &clap::ArgMatches,
) -> Result<(), LocalError> {
    if let Some(path) = input.policy.strip_prefix("file://") {
        input.policy = load_policy(path)?;
    }
    let public = policy_has_public_principal(&input.policy).map_err(|error| {
        LocalError::usage(
            error
                .api_error()
                .map_or_else(|| error.to_string(), |api| api.message().to_owned()),
        )
    })?;
    if public && flags.get_one::<bool>("yes") != Some(&true) {
        return Err(LocalError::usage(
            "storage put-bucket-policy: an Allow statement has a principal with \"*\", which can let anyone on the internet use the bucket; pass --yes to confirm",
        ));
    }
    Ok(())
}

fn load_policy(path: &str) -> Result<String, LocalError> {
    const LIMIT: u64 = 64 * 1024;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|_| LocalError::usage("--policy: cannot open file"))?;
    if !file
        .metadata()
        .map_err(|_| LocalError::usage("--policy: cannot inspect file"))?
        .is_file()
    {
        return Err(LocalError::usage("--policy: file must be regular"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LocalError::usage("--policy: cannot read file"))?;
    if bytes.is_empty() || bytes.len() > LIMIT as usize {
        return Err(LocalError::usage(
            "--policy: file must contain 1 to 65536 bytes",
        ));
    }
    Ok(crate::cli::input::document_text(&bytes))
}
