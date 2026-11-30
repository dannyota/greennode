use super::*;
use greennode_sdk::monitor as sdk;

const NAME: InputField<Input> = field!("name", "Name", name, required);
const DESCRIPTION: InputField<Input> =
    field!("description", "Description", description, "string", String);
const CLASS: InputField<Input> = field!("class", "Class", class, "string", String);
const RETENTION_DAYS: InputField<Input> = field!(
    "retention-days",
    "RetentionDays",
    retention_days,
    "int",
    i64
);
const GB_PER_DAY: InputField<Input> = field!("gb-per-day", "GBPerDay", gb_per_day, "int", i64);
const LOG_PROJECT_ID: InputField<Input> =
    field!("log-project-id", "LogProjectID", log_project_id, required);
const PURGE: InputField<Input> = field!("purge", "Purge", purge, "bool", bool);
const NO_WAIT: InputField<Input> = field!("no-wait", "NoWait", no_wait, "bool", bool);
const CREATE_INPUT: InputDescriptor<Input> = descriptor(&[
    NAME,
    DESCRIPTION,
    CLASS,
    RETENTION_DAYS,
    GB_PER_DAY,
    CAP,
    NO_WAIT,
]);
const DELETE_INPUT: InputDescriptor<Input> = descriptor(&[LOG_PROJECT_ID, PURGE, NO_WAIT]);

pub(super) const CREATE: Operation = Operation {
    name: "create-log-project",
    sdk_operation: "monitor.CreateLogProject",
    short_help: "Order a log project",
    example: Some("greennode monitor create-log-project --name <name>"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::Write,
    flags: &[
        flag(&NAME),
        flag(&DESCRIPTION),
        flag(&CLASS),
        flag(&RETENTION_DAYS),
        flag(&GB_PER_DAY),
        flag(&CAP),
        flag(&NO_WAIT),
    ],
    json_fields: &[],
    extra_flags: &[],
    notes: &[
        "Orders nothing above --max-price, default 0: a bare create-log-project --name <name> only orders a free class and retention option. --max-price NaN, Inf, or negative exits 2 (InvalidUsage) before any request. The quote and the order build from one class-list read and the same order body, so the order always prices what was just quoted; a quote with a missing, null, negative, nonfinite, duplicate, or case-aliased price refuses the order. The name search must finish every page with consistent counts and identities within 1000 pages; incomplete evidence refuses the order, and an exact duplicate exits 2 (InvalidUsage). The order is sent once, including on redirects, 401, 429, and 5xx; list log projects by name before ordering again rather than repeating this command. The Basic class allows 3 orders or recoveries a month; the next one gets 409 Conflict. Without --no-wait, waits up to 120 seconds for the new project to reach ACTIVE, then prints it; a timeout, or any other failure during that wait, is NotSettled, and the write must not be repeated. The deadline bounds reads and sleeps, and a late read cannot confirm success. --no-wait returns at once with only OrderID set, from the order response's own orderId: that response carries no project fields, so LogProject stays at its zero value.",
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
                        let mut value = sdk::CreateLogProjectInput::new(&input.name);
                        value.description.clone_from(&input.description);
                        value.class.clone_from(&input.class);
                        value.retention_days = input.retention_days;
                        value.gb_per_day = input.gb_per_day;
                        value.max_price = input.max_price.unwrap_or_default();
                        value.no_wait = input.no_wait;
                        dispatch::project_result(
                            sdk::Client::new(config)
                                .create_log_project(ctx, value)
                                .await,
                            std::convert::identity,
                        )
                    })
                },
                OutputView::default(),
                None,
            ))
        },
    )),
};

pub(super) const DELETE: Operation = Operation {
    name: "delete-log-project",
    sdk_operation: "monitor.DeleteLogProject",
    short_help: "Trash or purge a log project",
    example: Some("greennode monitor delete-log-project --log-project-id <log-project-id> --yes"),
    presence_required_fields: &[],
    inherited_bindings: &[],
    kind: Kind::DestructiveWrite,
    flags: &[flag(&LOG_PROJECT_ID), flag(&PURGE), flag(&NO_WAIT)],
    json_fields: &[],
    extra_flags: &[],
    notes: &[
        "Moves the project to trash, stopping its billing; its logs are lost. --purge also deletes it from trash, as a second request in the same call, sent even when the first delete 404s, since the project most likely already sits in trash from an earlier call; when the purge 404s too, the command returns NotFound, the same as a plain delete of a project that never existed. Without --no-wait, reads the project first as a baseline, then waits up to 60 seconds after the delete (and purge) for a read to show the change; a timeout, or any other failure during that wait, is NotSettled, and the write must not be repeated. With --purge, when that baseline read itself 404s, the command skips the wait and returns once the delete and the purge each either succeed or 404. --purge in one call has not run live; a purge sent right after a delete returned 409 Conflict once.",
        "Unverified live: the delete and purge responses' own shape and status have never been captured, so this command discards the response body and treats either 200 or 204 as success.",
    ],
    handler: Some(Handler::new(
        &DELETE_INPUT,
        |operation, matches, invocation| {
            Box::pin(dispatch::management(
                invocation,
                operation,
                matches,
                &DELETE_INPUT,
                |ctx, config, input| {
                    Box::pin(async move {
                        let mut value = sdk::DeleteLogProjectInput::new(&input.log_project_id);
                        value.purge = input.purge;
                        value.no_wait = input.no_wait;
                        dispatch::project_result(
                            sdk::Client::new(config)
                                .delete_log_project(ctx, value)
                                .await,
                            std::convert::identity,
                        )
                    })
                },
            ))
        },
    )),
};
