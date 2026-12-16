use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};

use serde_json::{Value, value::RawValue};

use super::*;
use crate::cli::dispatch::LocalError;
use crate::cli::input::{
    JsonChecks, JsonObject, JsonSetter, JsonShape, NestedField, decode_list, decode_struct,
    document_text, raw_members, validate_unique_keys,
};
use crate::cli::render::decode_string;

const DOCUMENT_FILE: Field = flag("document-file", "string", false);
const MISSING_STATEMENTS: &str = "create-policy needs Statements: pass --document-file <path> or set Statements with --cli-input-json";
const DOCUMENT_SIZE: u64 = 64 * 1024;
const DOCUMENT_ERROR: &str =
    "--document-file must name a readable file containing a valid policy JSON document";

struct PolicyInput<T> {
    sdk: T,
    document_file: String,
}

impl<T> PolicyInput<T> {
    fn new(sdk: T) -> Self {
        Self {
            sdk,
            document_file: String::new(),
        }
    }
}

const fn document_file<T>() -> InputField<PolicyInput<T>> {
    InputField {
        json_name: "",
        flag: Some(DOCUMENT_FILE),
        secret: false,
        nullable: false,
        set_json: JsonSetter::Value(|_, _| Err(())),
        set_flag: Some(|input, matches| {
            input.document_file = matches
                .get_one::<String>(DOCUMENT_FILE.name)
                .ok_or(())?
                .clone();
            Ok(())
        }),
        requirement: Requirement::Optional,
    }
}

macro_rules! policy_field {
    ($input:ident, $member:ident, $flag:ident, $name:literal, $wrap:path, $requirement:expr) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: JsonSetter::Value(|input: &mut PolicyInput<sdk::$input>, value| {
                let Value::String(value) = value else {
                    return Err(());
                };
                input.sdk.$member = $wrap(value);
                Ok(())
            }),
            set_flag: Some(|input, matches| {
                input.sdk.$member = $wrap(matches.get_one::<String>($flag.name).ok_or(())?.clone());
                Ok(())
            }),
            requirement: $requirement,
        }
    };
}

macro_rules! statements_field {
    ($input:ident, $wrap:path) => {
        InputField {
            json_name: "Statements",
            flag: None,
            secret: false,
            nullable: false,
            set_json: JsonSetter::Structured(
                JsonShape::ObjectArray(&STATEMENT_FIELDS),
                |input: &mut PolicyInput<sdk::$input>, raw| {
                    input.sdk.statements = $wrap(statements(raw)?);
                    Ok(())
                },
            ),
            set_flag: None,
            requirement: Requirement::Optional,
        }
    };
}

const CREATE_INPUT: InputDescriptor<PolicyInput<sdk::CreatePolicyInput>> = InputDescriptor {
    defaults: || PolicyInput::new(sdk::CreatePolicyInput::new("", Vec::new())),
    fields: &[
        policy_field!(
            CreatePolicyInput,
            name,
            REQUIRED_NAME,
            "Name",
            std::convert::identity,
            Requirement::Nonzero(|input| !input.sdk.name.is_empty())
        ),
        policy_field!(
            CreatePolicyInput,
            description,
            DESCRIPTION,
            "Description",
            std::convert::identity,
            Requirement::Optional
        ),
        statements_field!(CreatePolicyInput, std::convert::identity),
        document_file(),
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_input_source),
    guard: Some(|input, _| {
        if input.document_file.is_empty() && input.sdk.statements.is_empty() {
            return Err(InputError(MISSING_STATEMENTS));
        }
        Ok(())
    }),
};

const UPDATE_INPUT: InputDescriptor<PolicyInput<sdk::UpdatePolicyInput>> = InputDescriptor {
    defaults: || PolicyInput::new(sdk::UpdatePolicyInput::new("")),
    fields: &[
        policy_field!(
            UpdatePolicyInput,
            policy_id,
            POLICY_ID,
            "PolicyID",
            std::convert::identity,
            Requirement::Nonzero(|input| !input.sdk.policy_id.is_empty())
        ),
        policy_field!(
            UpdatePolicyInput,
            name,
            OPTIONAL_NAME,
            "Name",
            Some,
            Requirement::Optional
        ),
        policy_field!(
            UpdatePolicyInput,
            description,
            OPTIONAL_DESCRIPTION,
            "Description",
            Some,
            Requirement::Optional
        ),
        statements_field!(UpdatePolicyInput, Some),
        document_file(),
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_input_source),
    guard: None,
};

const JSON_CHECKS: Option<JsonChecks> = Some(JsonChecks {
    custom_keys: false,
    validate: check_input_json,
    read_error: std::convert::identity,
    normalize: None,
});

pub(super) const CREATE: Operation = Operation {
    name: "create-policy",
    sdk_operation: "iam.CreatePolicy",
    short_help: "Create a customer IAM policy",
    example: Some("greennode iam create-policy --name <name> --document-file policy.json"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Write,
    flags: &[REQUIRED_NAME, DESCRIPTION],
    json_fields: &[flag("Statements", "[]iam.Statement", true)],
    extra_flags: &[DOCUMENT_FILE],
    notes: &[
        "Reads the caller and IAM actions. Refuses before the create, with error code PrivilegedChange when the statements grant an IAM write action; see the IAM design's guard rules. Never retried after a failure that may have already reached the server: list policies by --name before creating it again rather than repeating this command.",
        "Statements has no flag of its own; set it with --document-file <path>, a JSON object in the console's own form, or --cli-input-json (Statements, its exact Go field name). --document-file wins when both are given. The file must be a regular file of at most 64 KiB, opened without following a FIFO or other special file, and is decoded with unknown fields refused: an AWS-style document (top-level Version and Statement, or a statement's own Action and Resource) exits 2 before any request instead of reaching the server as an empty policy. Keys match without regard to case, so get-policy's own Go field names (Statements, Effect, Actions, Resources) decode the same way as the console's lower-case ones. Repeated array and object fields are refused in nested structs in --cli-input-json and in policy documents supplied via --document-file. Example, granting a read-only vServer action:",
        "```json\n{\"statements\": [{\"effect\": \"allow\", \"actions\": [\"vserver:ListServers\"], \"resources\": [\"*\"]}]}\n```",
    ],
    handler: Some(Handler::new(
        &CREATE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_custom(
                invocation,
                operation,
                matches,
                &CREATE_INPUT,
                |ctx, config, input| {
                    Box::pin(async move {
                        let mut sdk = input.sdk.clone();
                        if let Some(statements) = load_document(&input.document_file).await? {
                            if statements.is_empty() {
                                return Err(LocalError::usage(MISSING_STATEMENTS).into());
                            }
                            sdk.statements = statements;
                        }
                        dispatch::project_result(
                            sdk::Client::new(config).create_policy(ctx, sdk).await,
                            std::convert::identity,
                        )
                    })
                },
                dispatch::OutputView::default(),
                JSON_CHECKS,
            ))
        },
    )),
};

pub(super) const UPDATE: Operation = Operation {
    name: "update-policy",
    sdk_operation: "iam.UpdatePolicy",
    short_help: "Replace a customer IAM policy",
    example: Some(
        "greennode iam update-policy --policy-id <policy-id> --document-file policy.json --yes",
    ),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::DestructiveWrite,
    flags: &[POLICY_ID, OPTIONAL_NAME, OPTIONAL_DESCRIPTION],
    json_fields: &[flag("Statements", "*[]iam.Statement", false)],
    extra_flags: &[DOCUMENT_FILE],
    notes: &[
        "Reads the caller, policy, IAM actions, and attachments. Refuses before the update, with error code ManagedPolicy when the policy is managed, SelfChange when it affects the caller's own rights, and PrivilegedChange when its current or proposed statements grant an IAM write action, or it is attached to a protected principal or group; see the IAM design's guard rules. Sends a full PUT, filling any field left unset (Name, Description, Statements) from the policy's own current state first, so leaving out --document-file keeps the current statements rather than clearing them. The snapshot must explicitly identify the policy and carry its name and description. Sends once; an uncertain replacement returns NotSettled with the policy ID. Read and reconcile before another write.",
        "Statements has no flag of its own; set it with --document-file <path>, a JSON object in the console's own form, or --cli-input-json (Statements, its exact Go field name). --document-file wins when both are given. The file must be a regular file of at most 64 KiB, opened without following a FIFO or other special file, and is decoded with unknown fields refused: an AWS-style document (top-level Version and Statement, or a statement's own Action and Resource) exits 2 before any request instead of reaching the server as an empty policy. Keys match without regard to case, so get-policy's own Go field names (Statements, Effect, Actions, Resources) decode the same way as the console's lower-case ones. Repeated array and object fields are refused in nested structs in --cli-input-json and in policy documents supplied via --document-file. Example, granting a read-only vServer action:",
        "```json\n{\"statements\": [{\"effect\": \"allow\", \"actions\": [\"vserver:ListServers\"], \"resources\": [\"*\"]}]}\n```",
    ],
    handler: Some(Handler::new(
        &UPDATE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management_custom(
                invocation,
                operation,
                matches,
                &UPDATE_INPUT,
                |ctx, config, input| {
                    Box::pin(async move {
                        let mut sdk = input.sdk.clone();
                        if let Some(statements) = load_document(&input.document_file).await? {
                            sdk.statements = Some(statements);
                        }
                        dispatch::project_result(
                            sdk::Client::new(config).update_policy(ctx, sdk).await,
                            std::convert::identity,
                        )
                    })
                },
                dispatch::OutputView::default(),
                JSON_CHECKS,
            ))
        },
    )),
};

async fn load_document(path: &str) -> Result<Option<Vec<sdk::Statement>>, LocalError> {
    if path.is_empty() {
        return Ok(None);
    }
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || read_document(&path))
        .await
        .map_err(|_| LocalError::usage(DOCUMENT_ERROR))?
        .map(Some)
}

fn read_document(path: &str) -> Result<Vec<sdk::Statement>, LocalError> {
    let file = open_document(path).map_err(|_| LocalError::usage(DOCUMENT_ERROR))?;
    let metadata = file
        .metadata()
        .map_err(|_| LocalError::usage(DOCUMENT_ERROR))?;
    if !metadata.is_file() {
        return Err(LocalError::usage(
            "--document-file must name a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(DOCUMENT_SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LocalError::usage(DOCUMENT_ERROR))?;
    if bytes.len() as u64 > DOCUMENT_SIZE {
        return Err(LocalError::usage(
            "--document-file file exceeds 65536 bytes",
        ));
    }
    let invalid = |_| LocalError::usage(DOCUMENT_ERROR);
    let text = document_text(&bytes);
    if greennode_sdk::json_intake::has_reserved_key(text.as_bytes()) {
        return Err(invalid(()));
    }
    let raw: Option<&RawValue> = serde_json::from_str(&text).map_err(|_| invalid(()))?;
    raw.map_or_else(
        || Ok(Vec::new()),
        |raw| {
            validate_unique_keys(raw, |key| DOCUMENT_FIELDS.member(key))
                .map_err(|_| invalid(()))?;
            policy_document(raw).map_err(invalid)
        },
    )
}

const DOCUMENT_FIELDS: [NestedField<Vec<sdk::Statement>>; 1] =
    [NestedField::nullable("statements", |target, raw| {
        *target = statements(raw)?;
        Ok(())
    })
    .with_shape(JsonShape::ObjectArray(&STATEMENT_FIELDS))];

fn policy_document(raw: &RawValue) -> Result<Vec<sdk::Statement>, ()> {
    decode_struct(raw, Vec::new(), &DOCUMENT_FIELDS)
}

#[cfg(unix)]
fn open_document(path: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    Ok(open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    )?
    .into())
}

#[cfg(not(unix))]
fn open_document(path: &str) -> io::Result<File> {
    File::open(path)
}

fn check_input_json(bytes: &[u8]) -> Result<(), InputError> {
    let invalid = InputError("--cli-input-json: invalid policy input");
    let fields: Option<BTreeMap<String, &RawValue>> =
        serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if let Some(raw) = fields.as_ref().and_then(|fields| fields.get("Statements")) {
        statements(raw).map_err(|_| InputError("--cli-input-json: invalid policy statements"))?;
    }
    Ok(())
}

fn statements(raw: &RawValue) -> Result<Vec<sdk::Statement>, ()> {
    decode_list(raw, statement)
}

const STATEMENT_FIELDS: [NestedField<sdk::Statement>; 4] = [
    NestedField::scalar("effect", |statement, raw| {
        statement.effect = string(raw)?;
        Ok(())
    }),
    NestedField::nullable("actions", |statement, raw| {
        statement.actions = strings(raw)?;
        Ok(())
    }),
    NestedField::nullable("resources", |statement, raw| {
        statement.resources = strings(raw)?;
        Ok(())
    }),
    NestedField::nullable("condition", |statement, raw| {
        statement.condition = if raw.get() == "null" {
            None
        } else {
            Some(condition(raw)?)
        };
        Ok(())
    }),
];

fn statement(raw: &RawValue) -> Result<sdk::Statement, ()> {
    decode_struct(raw, sdk::Statement::default(), &STATEMENT_FIELDS)
}

fn condition(raw: &RawValue) -> Result<BTreeMap<String, Value>, ()> {
    raw_members(raw)?
        .into_iter()
        .map(|(key, raw)| {
            if !matches!(raw.get().as_bytes().first(), Some(b'{' | b'n')) {
                return Err(());
            }
            Ok((key, condition_value(raw, 0)?))
        })
        .collect()
}

fn strings(raw: &RawValue) -> Result<Vec<String>, ()> {
    decode_list(raw, string)
}

fn string(raw: &RawValue) -> Result<String, ()> {
    if raw.get() == "null" {
        Ok(String::new())
    } else {
        decode_string(raw.get()).map_err(|_| ())
    }
}

fn condition_value(raw: &RawValue, depth: u8) -> Result<Value, ()> {
    if depth == 128 {
        return Err(());
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => raw_members(raw)?
            .into_iter()
            .map(|(key, raw)| Ok((key, condition_value(raw, depth + 1)?)))
            .collect::<Result<_, ()>>()
            .map(Value::Object),
        Some(b'[') => {
            let rows: Vec<&RawValue> = serde_json::from_str(raw.get()).map_err(|_| ())?;
            rows.into_iter()
                .map(|raw| condition_value(raw, depth + 1))
                .collect::<Result<_, _>>()
                .map(Value::Array)
        }
        Some(b'"') => string(raw).map(Value::String),
        Some(b'-' | b'0'..=b'9') => serde_json::from_str::<f64>(raw.get())
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or(()),
        _ => serde_json::from_str(raw.get()).map_err(|_| ()),
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn document_rejects_reserved_keys_in_condition() {
        let path = std::env::temp_dir().join(format!(
            "greennode-policy-reserved-{}",
            getrandom::u64().unwrap()
        ));
        std::fs::write(
            &path,
            r#"{"statements":[{"condition":{"test":{"a":1,"$serde_json::private::RawValue":2}}}]}"#,
        )
        .unwrap();
        assert!(read_document(path.to_str().unwrap()).is_err());
        std::fs::write(
            &path,
            r#"{"statements":[{"condition":{"test":{"a":"$serde_json::private::RawValue","$serde_json::private::RawValue-extra":1}}}]}"#,
        )
        .unwrap();
        assert!(read_document(path.to_str().unwrap()).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn policy_fields_use_go_simple_fold() {
        let document = serde_json::from_str(r#"{"ſtatementſ":[]}"#).unwrap();
        assert!(policy_document(document).is_ok());
        let raw = serde_json::from_str(r#"{"actionſ":[],"reſourceſ":[]}"#).unwrap();
        assert!(statement(raw).is_ok());
        let unknown = serde_json::from_str(r#"{"actionß":[]}"#).unwrap();
        assert!(statement(unknown).is_err());
    }
}
