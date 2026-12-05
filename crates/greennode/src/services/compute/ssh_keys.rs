use std::cell::OnceCell;
use std::path::Path;
use std::sync::Arc;

use greennode_sdk::{Config, RequestContext, Secret};
use serde::Serialize;

use super::server_commands::{execute, server_operation};
use super::*;
use crate::cli::{render, secret_file};

const KEY_NAME: Field = flag("name", "string", true);
const PUBLIC_KEY: Field = flag("public-key", "string", true);
const SECRET_FILE: Field = secret_file::FLAG;

#[derive(Default)]
struct CreateArgs {
    name: String,
    secret_file: String,
    destination: OnceCell<Arc<secret_file::Destination>>,
}

const CREATE_INPUT: InputDescriptor<CreateArgs> = InputDescriptor {
    defaults: CreateArgs::default,
    fields: &[
        required_id!(CreateArgs, name, KEY_NAME, "Name"),
        InputField {
            json_name: "",
            flag: Some(SECRET_FILE),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|_, _| Err(())),
            set_flag: Some(|input, matches| {
                input.secret_file = matches
                    .get_one::<String>(SECRET_FILE.name)
                    .ok_or(())?
                    .clone();
                Ok(())
            }),
            requirement: Requirement::Optional,
        },
    ],
    allow_json: true,
    allow_query: true,
    project_binding: None,
    pre_guard: Some(check_input_source),
    guard: Some(check_destination),
};

fn check_destination(input: &CreateArgs, _: &ArgMatches) -> Result<(), InputError> {
    let destination = secret_file::Destination::check(Path::new(&input.secret_file))?;
    input
        .destination
        .set(Arc::new(destination))
        .map_err(|_| InputError("--secret-file destination was already checked"))
}

pub(super) const CREATE: Operation = Operation {
    name: "create-ssh-key",
    sdk_operation: "compute.CreateSSHKey",
    short_help: "Create ssh key",
    example: None,
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Write,
    flags: &[KEY_NAME],
    json_fields: &[],
    extra_flags: &[SECRET_FILE],
    notes: &[
        "Prefer import-ssh-key instead: it never has GreenNode see the private key at all. Needs --secret-file <path>: GreenNode generates the key pair here and returns the private key once, and this command writes it only to that file, at mode 0600, never to stdout, stderr, --debug, or an error message; the printed PrivateKey field always reads \"[redacted]\", and a SecretFile field names the path. --secret-file must not already exist, symlink included, checked before any request. If writing it fails after the create, the new key is deleted through the SDK and the command exits 1 with error code SecretFileFailed; if that delete also fails, the message names the key only by its ID. The key counts as deleted only when the delete succeeds or the service answers its 400 \"Cannot get ssh key with id <id>\" for that exact ID; a 404, a redirect or any other failure is reported as a failed delete, and no second delete is sent.",
    ],
    handler: Some(Handler::new(
        &CREATE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management(
                invocation,
                operation,
                matches,
                &CREATE_INPUT,
                create_ssh_key,
            ))
        },
    )),
};

#[derive(Serialize)]
struct SavedKey<'a> {
    #[serde(rename = "SSHKey")]
    ssh_key: &'a sdk::SshKey,
    #[serde(rename = "PrivateKey")]
    private_key: &'a Secret,
    #[serde(rename = "SecretFile")]
    secret_file: &'a str,
}

fn create_ssh_key<'a>(
    ctx: &'a RequestContext,
    config: &'a Config,
    input: &'a CreateArgs,
) -> dispatch::FutureResult<'a, dispatch::ExecutionResult> {
    Box::pin(async move {
        let destination =
            Arc::clone(input.destination.get().ok_or_else(|| {
                secret_file::failure("--secret-file destination was unavailable")
            })?);
        let client = sdk::Client::new(config);
        let result = client
            .create_ssh_key(
                ctx,
                sdk::CreateSshKeyInput {
                    name: input.name.clone(),
                },
            )
            .await;
        let mut output = match result {
            Ok(output) => output,
            Err(failure) => return dispatch::project_result(Err(failure), std::convert::identity),
        };
        let secret = output.private_key().clone();
        let saved = tokio::task::spawn_blocking(move || destination.write(&secret)).await;
        if !matches!(saved, Ok(Ok(()))) {
            let deleted = output.discard_after_delivery_failure().await;
            let id = output.redact_reflections(&output.ssh_key.id);
            let message = if deleted {
                format!("could not write --secret-file; the new ssh key {id} was deleted")
            } else {
                format!("ssh key {id} exists and could not be deleted; delete it manually")
            };
            let mut error = secret_file::failure("could not write --secret-file");
            error.message = output.redact_reflections(&message).to_owned().into();
            return Err(error.into());
        }
        Ok(Some(render::project(&SavedKey {
            ssh_key: &output.ssh_key,
            private_key: output.private_key(),
            secret_file: output.redact_reflections(&input.secret_file),
        })))
    })
}

execute!(import_ssh_key, sdk::ImportSshKeyInput);
server_operation!(
    IMPORT,
    "import-ssh-key",
    "compute.ImportSSHKey",
    Write,
    "Import ssh key",
    &[
        "Preferred over create-ssh-key: PublicKey is made elsewhere, for example by\nssh-keygen, so the private key never reaches GreenNode at all. Refuses a\nPublicKey that spans more than one line, or that contains the text \"PRIVATE\nKEY\", before any request; neither error ever quotes the value. Only RSA public\nkeys are accepted: ed25519 and ECDSA keys are refused by the server with 400\n\"Invalid public key\"."
    ],
    sdk::ImportSshKeyInput,
    import_ssh_key,
    &[KEY_NAME, PUBLIC_KEY],
    &[],
    &[],
    [
        required_id!(sdk::ImportSshKeyInput, name, KEY_NAME, "Name"),
        required_id!(sdk::ImportSshKeyInput, public_key, PUBLIC_KEY, "PublicKey"),
    ]
);

execute!(delete_ssh_key, sdk::DeleteSshKeyInput);
server_operation!(
    DELETE,
    "delete-ssh-key",
    "compute.DeleteSSHKey",
    DestructiveWrite,
    "Delete ssh key",
    &[
        "Deleting a key a server still uses has not been checked live: whether the API refuses it, and what happens to the server if it does not, are both unknown."
    ],
    sdk::DeleteSshKeyInput,
    delete_ssh_key,
    &[SSH_KEY_ID],
    &[],
    &[],
    [required_id!(
        sdk::DeleteSshKeyInput,
        ssh_key_id,
        SSH_KEY_ID,
        "SSHKeyID"
    )]
);
