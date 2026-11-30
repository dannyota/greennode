use std::path::Path;

use clap::ArgMatches;
use greennode_sdk::{Config, Error, ErrorClass, Failure, RequestContext, storage::*};
use serde::Serialize;
use serde_json::value::RawValue;

use super::field;
use crate::cli::{
    Invocation,
    dispatch::{self, Format, LocalError, OutputError, OutputView},
    errors,
    input::InputDescriptor,
    object_files,
    op::{Field, Handler, Kind, Operation, SelectedOperation},
    query, render,
};

mod flags;
mod help;
mod rules;
pub(super) use rules::RULES;
mod transfer;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    List,
    Head,
    Get,
    Put,
    Copy,
    Delete,
}

impl Action {
    fn write(self) -> bool {
        matches!(self, Self::Put | Self::Copy | Self::Delete)
    }
    fn transfer(self) -> bool {
        matches!(self, Self::Get | Self::Put)
    }
    fn completed(self) -> &'static str {
        match self {
            Self::List => "list-objects",
            Self::Head => "head-object",
            Self::Get => "download",
            Self::Put => "upload",
            Self::Copy => "copy",
            Self::Delete => "delete",
        }
    }
}

const INPUT: InputDescriptor<()> = InputDescriptor {
    defaults: || (),
    fields: &[],
    allow_json: false,
    allow_query: true,
    project_binding: None,
    pre_guard: None,
    guard: None,
};
const BUCKET: Field = field("bucket", "string", true);
const KEY: Field = field("key", "string", true);
const REGION: Field = field("s3-region", "string", true);
const CREDENTIALS: Field = field("s3-credentials-file", "string", true);
const TIMEOUT: Field = field("transfer-timeout", "duration", false);
const REPLACE: Field = field("replace", "bool", false);

macro_rules! operation {
    ($constant:ident, $action:ident, $name:literal, $sdk:literal, $help:literal, $kind:ident, $fields:expr, $notes:path, $example:literal, $completed:literal, $repeat:literal) => {
        pub(super) const $constant: Operation = Operation {
            name: $name,
            sdk_operation: $sdk,
            short_help: $help,
            kind: Kind::$kind,
            example: Some(concat!(
                "greennode storage ",
                $name,
                " --s3-region HCM04 --s3-credentials-file ./storage.credentials ",
                $example
            )),
            presence_required_fields: &[],
            inherited_bindings: &[],
            flags: &[],
            json_fields: &[],
            extra_flags: $fields,
            notes: &[$notes],
            handler: Some(
                Handler::new(&INPUT, |operation, matches, invocation| {
                    Box::pin(run(
                        Action::$action,
                        operation,
                        matches,
                        invocation,
                        new_client,
                    ))
                })
                .with_stdout_failure(
                    concat!(
                        r#"{"error":{"code":"RequestFailed","message":""#,
                        $completed,
                        " completed; metadata output failed; do not retry the ",
                        $repeat,
                        "\"}}\n"
                    )
                    .as_bytes(),
                ),
            ),
        };
    };
}

operation!(
    LIST,
    List,
    "list-objects",
    "storage.ListObjects",
    "List one bounded page of object metadata",
    Read,
    &[
        BUCKET,
        field("continuation-token", "string", false),
        field("delimiter", "string", false),
        field("max-keys", "int", false),
        field("prefix", "string", false),
        CREDENTIALS,
        REGION,
        TIMEOUT
    ],
    help::LIST,
    "--bucket app-files --prefix archives/ --delimiter / --max-keys 100",
    "list-objects",
    "operation"
);
operation!(
    HEAD,
    Head,
    "head-object",
    "storage.HeadObject",
    "Inspect one object's metadata without downloading content",
    Read,
    &[BUCKET, KEY, CREDENTIALS, REGION, TIMEOUT],
    help::HEAD,
    "--bucket app-files --key archives/bundle.bin",
    "head-object",
    "operation"
);
operation!(
    GET,
    Get,
    "get-object",
    "storage.GetObject",
    "Download one object to a local file",
    ReadLocalReplacement,
    &[
        BUCKET,
        field("destination", "string", true),
        KEY,
        field("max-download-bytes", "int64", false),
        REPLACE,
        CREDENTIALS,
        REGION,
        TIMEOUT
    ],
    help::GET,
    "--bucket app-files --key archives/bundle.bin --destination ./downloaded.bin",
    "download",
    "transfer"
);
operation!(
    PUT,
    Put,
    "put-object",
    "storage.PutObject",
    "Upload one completed file as an object",
    WriteReplacement,
    &[
        field("body", "string", true),
        BUCKET,
        KEY,
        REPLACE,
        CREDENTIALS,
        REGION,
        TIMEOUT
    ],
    help::PUT,
    "--bucket app-files --key archives/bundle.bin --body ./bundle.bin",
    "upload",
    "transfer"
);
operation!(
    COPY,
    Copy,
    "copy-object",
    "storage.CopyObject",
    "Copy one object server-side, retaining its source; requires --replace --yes",
    DestructiveWrite,
    &[
        BUCKET,
        KEY,
        field("replace", "bool", true),
        CREDENTIALS,
        REGION,
        field("source-bucket", "string", true),
        field("source-key", "string", true),
        TIMEOUT
    ],
    help::COPY,
    "--source-bucket app-files --source-key archives/bundle.bin --bucket app-backups --key archives/bundle.bin --replace --yes",
    "copy",
    "operation"
);
operation!(
    DELETE,
    Delete,
    "delete-object",
    "storage.DeleteObject",
    "Delete one current object name unconditionally; requires --yes",
    DestructiveWrite,
    &[BUCKET, KEY, CREDENTIALS, REGION, TIMEOUT],
    help::DELETE,
    "--bucket app-files --key archives/bundle.bin --yes",
    "delete",
    "operation"
);

#[cfg(test)]
tokio::task_local! { static LOOPBACK_FIXTURE: greennode_sdk::testing::ObjectFixture; }

#[expect(clippy::result_large_err, reason = "Matches the SDK constructor")]
fn new_client(config: ObjectConfig) -> Result<ObjectClient, Error> {
    #[cfg(test)]
    if let Ok(result) = LOOPBACK_FIXTURE.try_with(|fixture| fixture.client(config.clone())) {
        return result;
    }
    ObjectClient::new(config)
}

async fn run(
    action: Action,
    selected: SelectedOperation,
    matches: &ArgMatches,
    invocation: &mut Invocation<'_>,
    client: impl FnOnce(ObjectConfig) -> Result<ObjectClient, Error>,
) -> u8 {
    match execute(action, selected, matches, invocation, client).await {
        Ok(()) => 0,
        Err(CommandError::Local(error) | CommandError::Context(error, _)) => {
            dispatch::local(invocation.stderr, error)
        }
        Err(CommandError::Sdk(error)) => {
            let mut classified = errors::classify(&error, selected.error_rules);
            if error.detail::<ObjectUnconfirmed>() == Some(&ObjectUnconfirmed::Put)
                && let Some(message) = error.joined_diagnostic()
            {
                classified.envelope.message = message.into();
            }
            errors::write_error(invocation.stderr, &classified.envelope);
            classified.exit
        }
    }
}

async fn execute(
    action: Action,
    selected: SelectedOperation,
    matches: &ArgMatches,
    invocation: &mut Invocation<'_>,
    client: impl FnOnce(ObjectConfig) -> Result<ObjectClient, Error>,
) -> Result<(), CommandError> {
    if action.transfer() {
        flags::pre_config(matches, invocation, action)?;
    }
    let values = flags::Values::parse(action, matches)?;
    let query = flags::text(matches, "query");
    let query = if query.is_empty() {
        None
    } else {
        Some(query::compile(query).map_err(|_| LocalError::usage("invalid --query"))?)
    };
    let format = flags::output(flags::text(matches, "output"))?;
    if !action.transfer() {
        flags::pre_config(matches, invocation, action)?;
    }
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err(LocalError::usage(if action.transfer() {
            "object file transfers require Linux or macOS"
        } else {
            "object credential files require Linux or macOS"
        })
        .into());
    }
    let mut options = invocation.config_options.clone();
    let profile = flags::text(matches, "profile");
    if !profile.is_empty() {
        options = options.with_profile(profile.to_owned());
    }
    let profile = Config::resolve_profile(invocation.context, &options, invocation.source)
        .await
        .map_err(CommandError::sdk)?;
    if profile.name() != "default" && !profile.section_present() {
        return Err(flags::config_error("named object profile is absent from config").into());
    }
    if flags::latch(
        profile.profile_setting("read_only").unwrap_or_default(),
        "read_only in object profile",
    )? && action.write()
    {
        return Err(flags::read_only(format!("read_only in profile {:?}", profile.name())).into());
    }
    let format = match format {
        Some(format) => format,
        None => flags::output(profile.profile_setting("output").unwrap_or_default())?
            .unwrap_or(Format::Json),
    };
    let deadline = invocation
        .clock
        .monotonic_now()
        .checked_add(values.timeout)
        .ok_or_else(|| flags::config_error("S3 transfer deadline is out of range"))?;
    let ctx = invocation.context.child_with_deadline(deadline);
    if let Some(end) = ctx.check(invocation.clock.as_ref()) {
        return Err(CommandError::sdk(end.into()));
    }
    let local = transfer::prepare(action, &values, invocation.source).await?;
    let credentials_path = values.credentials.to_owned();
    let credentials = tokio::task::spawn_blocking(move || {
        object_files::credentials(Path::new(&credentials_path))
    })
    .await
    .map_err(|_| failed("could not read S3 credentials file"))??;
    let client = client(ObjectConfig {
        region: values.region.to_owned(),
        credentials: credentials.clone(),
        timeout: values.timeout,
        clock: Some(invocation.clock.clone()),
    })
    .map_err(CommandError::sdk)?;
    let started = invocation.clock.monotonic_now();
    let mut progress = transfer::Progress::default();
    let output = request(
        &values,
        &credentials,
        &client,
        &ctx,
        invocation.clock.clone(),
        local,
        &mut progress,
    )
    .await;
    let status = output.as_ref().map_or_else(
        |error| error.status().unwrap_or(progress.status),
        |output| output.status,
    );
    let count = output
        .as_ref()
        .map_or(progress.count, |output| output.count);
    let result = output.and_then(|output| {
        render_metadata(action, invocation, format, query.as_ref(), &output.metadata)
    });
    if matches.get_one::<bool>("debug") == Some(&true) {
        let unit = if action.transfer() || action == Action::Delete {
            "bytes"
        } else {
            "count"
        };
        let code = result.as_ref().err().map_or("", CommandError::debug_code);
        let _ = writeln!(
            invocation.stderr,
            "operation={} elapsed={:?} status={status} {unit}={count} code={code}",
            selected.operation.sdk_operation,
            invocation
                .clock
                .monotonic_now()
                .saturating_duration_since(started)
        );
    }
    result
}

struct Output {
    metadata: Box<RawValue>,
    status: u16,
    count: i64,
}

impl Output {
    fn new(
        action: Action,
        value: impl Serialize,
        status: u16,
        count: i64,
    ) -> Result<Self, CommandError> {
        let metadata = serde_json::to_string(&value).map_err(|_| completed_error(action, false))?;
        let metadata = RawValue::from_string(flags::escape_json(&metadata))
            .map_err(|_| completed_error(action, false))?;
        Ok(Self {
            metadata,
            status,
            count,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Named<'a, T> {
    bucket: &'a str,
    key: &'a str,
    #[serde(flatten)]
    metadata: T,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Copied<'a> {
    source_bucket: &'a str,
    source_key: &'a str,
    #[serde(flatten)]
    destination: Named<'a, CopyObjectOutput>,
}

async fn request(
    v: &flags::Values<'_>,
    credentials: &ObjectCredentials,
    client: &ObjectClient,
    ctx: &RequestContext,
    clock: std::sync::Arc<dyn greennode_sdk::Clock>,
    local: transfer::Local,
    progress: &mut transfer::Progress,
) -> Result<Output, CommandError> {
    let action = v.action;
    let redact = |value: &str| flags::redact(value, credentials);
    let bucket = redact(v.bucket);
    let key = redact(v.key);
    let target = || (v.bucket.to_owned(), v.key.to_owned());
    match action {
        Action::List => {
            let response = client
                .list_objects(
                    ctx,
                    ListObjectsInput {
                        bucket: v.bucket.to_owned(),
                        prefix: v.prefix.to_owned(),
                        delimiter: v.delimiter.to_owned(),
                        continuation_token: v.token.to_owned(),
                        max_keys: v.max_keys,
                    },
                )
                .await?;
            let count = (response.items.len() + response.common_prefixes.len()) as i64;
            Output::new(action, response, 200, count)
        }
        Action::Head => {
            let (name, object) = target();
            let metadata = client
                .head_object(
                    ctx,
                    HeadObjectInput {
                        bucket: name,
                        key: object,
                    },
                )
                .await?;
            Output::new(
                action,
                Named {
                    bucket: &bucket,
                    key: &key,
                    metadata,
                },
                200,
                1,
            )
        }
        Action::Copy => {
            let (name, object) = target();
            let metadata = client
                .copy_object(
                    ctx,
                    CopyObjectInput {
                        bucket: name,
                        key: object,
                        source_bucket: v.source_bucket.to_owned(),
                        source_key: v.source_key.to_owned(),
                        replace: v.replace,
                    },
                )
                .await?;
            Output::new(
                action,
                Copied {
                    source_bucket: &redact(v.source_bucket),
                    source_key: &redact(v.source_key),
                    destination: Named {
                        bucket: &bucket,
                        key: &key,
                        metadata,
                    },
                },
                200,
                1,
            )
        }
        Action::Delete => {
            let (name, object) = target();
            let metadata = client
                .delete_object(
                    ctx,
                    DeleteObjectInput {
                        bucket: name,
                        key: object,
                    },
                )
                .await?;
            Output::new(
                action,
                Named {
                    bucket: &bucket,
                    key: &key,
                    metadata,
                },
                204,
                0,
            )
        }
        Action::Get | Action::Put => {
            let metadata = transfer::perform(client, ctx, clock, v, local, progress).await?;
            let count = metadata.content_length;
            let metadata = transfer::Metadata {
                destination: metadata.destination.map(|value| redact(&value)),
                ..metadata
            };
            Output::new(
                action,
                Named {
                    bucket: &bucket,
                    key: &key,
                    metadata,
                },
                200,
                count,
            )
        }
    }
}

fn render_metadata(
    action: Action,
    invocation: &mut Invocation<'_>,
    format: Format,
    query: Option<&query::CompiledQuery>,
    output: &RawValue,
) -> Result<(), CommandError> {
    let projected = render::project(output).map_err(|_| completed_error(action, false))?;
    dispatch::render_output(
        invocation.stdout,
        invocation.stderr,
        &projected,
        format,
        query,
        OutputView::default(),
    )
    .map_err(|error| render_failure(action, error))
}

fn render_failure(action: Action, error: OutputError) -> CommandError {
    completed_error(
        action,
        matches!(error, OutputError::Query)
            || action == Action::Put
                && matches!(error, OutputError::Render(render::Error::TableLimit)),
    )
}

fn completed_error(action: Action, query: bool) -> CommandError {
    let repeat = if action.transfer() {
        "transfer"
    } else {
        "operation"
    };
    let suffix = if query { ": metadata query failed" } else { "" };
    LocalError {
        code: if query {
            "QueryFailed"
        } else {
            "RequestFailed"
        },
        message: format!(
            "{} completed; metadata output failed; do not retry the {repeat}{suffix}",
            action.completed()
        )
        .into(),
        exit: 1,
    }
    .into()
}

fn failed(message: &'static str) -> LocalError {
    LocalError {
        code: "RequestFailed",
        message: message.into(),
        exit: 1,
    }
}

enum CommandError {
    Local(LocalError),
    Context(LocalError, greennode_sdk::ContextEnd),
    Sdk(Box<Error>),
}

impl CommandError {
    fn file(message: &'static str, error: object_files::FileFailure) -> Self {
        match error {
            object_files::FileFailure::Io => failed(message).into(),
            object_files::FileFailure::Published(message) => failed(message).into(),
            object_files::FileFailure::Context(end) => {
                let cause = match end {
                    greennode_sdk::ContextEnd::Cancelled => "context canceled",
                    greennode_sdk::ContextEnd::DeadlineExceeded => "context deadline exceeded",
                };
                let error = LocalError {
                    message: format!("{message}: {cause}").into(),
                    ..failed(message)
                };
                Self::Context(error, end)
            }
        }
    }
    fn sdk(error: Error) -> Self {
        Self::Sdk(Box::new(error))
    }
    fn status(&self) -> Option<u16> {
        if let Self::Sdk(error) = self {
            error.api_error().and_then(|api| api.status())
        } else {
            None
        }
    }
    fn debug_code(&self) -> &'static str {
        if let Self::Context(_, end) = self {
            return match end {
                greennode_sdk::ContextEnd::Cancelled => "Canceled",
                greennode_sdk::ContextEnd::DeadlineExceeded => "DeadlineExceeded",
            };
        }
        if let Self::Sdk(error) = self {
            match error.detail::<ObjectUnconfirmed>() {
                Some(ObjectUnconfirmed::Copy) => return "ObjectCopyUnconfirmed",
                Some(ObjectUnconfirmed::Delete) => return "ObjectDeleteUnconfirmed",
                Some(ObjectUnconfirmed::Put) => return "ObjectWriteUnconfirmed",
                _ => {}
            }
            if error.has_identity(ErrorClass::Cancelled) {
                return "Canceled";
            }
            if error.has_identity(ErrorClass::DeadlineExceeded) {
                return "DeadlineExceeded";
            }
        }
        "RequestFailed"
    }
}

impl From<LocalError> for CommandError {
    fn from(error: LocalError) -> Self {
        Self::Local(error)
    }
}
impl<T> From<Failure<T>> for CommandError {
    fn from(failure: Failure<T>) -> Self {
        Self::sdk(failure.into_parts().0)
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
