use super::server_commands::{execute, operation_field, server_operation};
use super::*;
use crate::cli::errors::{Rule, RuleExit, RuleName, RuleOperation};

pub(super) const UNEXPECTED_STATUS: Rule = Rule {
    identity: "compute-unexpected-status",
    matches: |error| error.detail::<sdk::UnexpectedStatus>().is_some(),
    name: Some(RuleName {
        rank: 19,
        code: "UnexpectedStatus",
        operation: RuleOperation::Omit,
        include_api_status: false,
    }),
    exit: Some(RuleExit::Failure),
    message: None,
};

const NO_WAIT: Field = flag("no-wait", "bool", false);
const FLAVOR_ID: Field = flag("flavor-id", "string", true);
const MAX_PRICE: Field = flag("max-price", "float64", false);
const NEW_NAME: Field = flag("name", "string", true);

macro_rules! toggle {
    ($name:ident, $cli:literal, $go:literal, $kind:ident, $help:literal, $notes:expr, $input:ty, $method:ident) => {
        execute!($method, $input);
        server_operation!(
            $name,
            $cli,
            $go,
            $kind,
            $help,
            $notes,
            $input,
            $method,
            &[SERVER_ID, NO_WAIT],
            &[],
            &[],
            [
                required_id!($input, server_id, SERVER_ID, "ServerID"),
                operation_field!(
                    "NoWait",
                    NO_WAIT,
                    no_wait,
                    as_bool,
                    bool,
                    Requirement::Optional
                ),
            ]
        );
    };
}

toggle!(
    START,
    "start-server",
    "compute.StartServer",
    Write,
    "Start server",
    &[
        "Already ACTIVE: Changed is false and nothing is sent. Any status but STOPPED or ACTIVE refuses with error code UnexpectedStatus, nothing sent, so a start is never sent to a server mid-create.\n\nReads the server first and sends its own PUT at most once: a resend would act on a status read that only grows staler. A status the server itself proves it never acted on (a 4xx) is returned as is; any other failure after the send is NotSettled, and the recovery is to run this command again, since it always reads first. Without --no-wait, waits up to 5 minutes for the server to reach ACTIVE; ERROR during that wait is WriteFailed, and the bound running out is NotSettled either way, a rerun is safe.\n\nIf this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it."
    ],
    sdk::StartServerInput,
    start_server
);
toggle!(
    STOP,
    "stop-server",
    "compute.StopServer",
    DestructiveWrite,
    "Stop server",
    &[
        "Needs --yes: stopping a server cuts off what runs on it and loses what it holds only in memory, unlike start-server, which undoes it. Already STOPPED: Changed is false and nothing is sent. Any status but ACTIVE or STOPPED refuses with error code UnexpectedStatus, nothing sent.\n\nReads the server first and sends its own PUT at most once: a resend would act on a status read that only grows staler. A status the server itself proves it never acted on (a 4xx) is returned as is; any other failure after the send is NotSettled, and the recovery is to run this command again, since it always reads first. Without --no-wait, waits up to 5 minutes for the server to reach STOPPED; ERROR during that wait is WriteFailed, and the bound running out is NotSettled either way, a rerun is safe.\n\nIf this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it."
    ],
    sdk::StopServerInput,
    stop_server
);
toggle!(
    REBOOT,
    "reboot-server",
    "compute.RebootServer",
    DestructiveWrite,
    "Reboot server",
    &[
        "Needs --yes: a reboot interrupts what runs on the server. Needs the server ACTIVE first; any other status refuses with error code UnexpectedStatus, nothing sent. Without --no-wait, waits up to 5 minutes for a read showing ACTIVE at least 10 seconds after the reboot was sent, since an immediate read can still show the pre-reboot ACTIVE state before REBOOTING even appears; ERROR during that wait is WriteFailed. The bound running out is NotSettled; a rerun reads the server first, but ACTIVE is exactly what this command's own precondition needs, so a rerun that reads ACTIVE again reboots the server a second time rather than treating the first reboot as done, since neither read can tell a settled reboot from a server that never left ACTIVE.\n\nIf this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it.\n\nAfter an uncertain result, read with compute get-server and inspect the\nconsole. Do not repeat reboot to check whether the first reboot settled."
    ],
    sdk::RebootServerInput,
    reboot_server
);

execute!(rename_server, sdk::RenameServerInput);
server_operation!(
    RENAME,
    "rename-server",
    "compute.RenameServer",
    Write,
    "Rename server",
    &[
        "Free: no quote, no --max-price, and no wait, since the response carries the renamed server directly. Keeps the transport's normal PUT retries.\n\nIf this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it."
    ],
    sdk::RenameServerInput,
    rename_server,
    &[SERVER_ID, NEW_NAME],
    &[],
    &[],
    [
        required_id!(sdk::RenameServerInput, server_id, SERVER_ID, "ServerID"),
        required_id!(sdk::RenameServerInput, name, NEW_NAME, "Name"),
    ]
);

execute!(resize_server, sdk::ResizeServerInput);
server_operation!(
    RESIZE,
    "resize-server",
    "compute.ResizeServer",
    DestructiveWrite,
    "Resize server",
    &[
        "Needs --yes: a resize restarts the server and may charge more. --max-price caps a positive quoted adjustment in VND, default 0. A negative quote passes without --max-price; zero is refused as Unpriced. QuotedAdjustment retains the signed quote, not the final charge or a confirmed refund. A concurrent flavor, price, or discount change can turn a quoted credit into a charge even with --max-price 0: the API cannot enforce the cap on the final charge. Refuses invalid --max-price before any request. The same flavor is InvalidUsage; a server outside ACTIVE or STOPPED is UnexpectedStatus. Sends the resize once. After uncertainty or a failed wait, check get-server to reconcile before considering another write. Without --no-wait, waits up to 15 minutes, polling every 5 seconds, for the new flavor and ACTIVE or STOPPED. ERROR is WriteFailed; a timeout is NotSettled. Partial output retains the signed quote and last server. --no-wait returns the pre-resize server with the quote. The root disk grows through resize-volume on BootVolumeID.\n\nIf this resource is managed by OpenTofu or Terraform, a write made here drifts from that tracked state; keep such a resource's writes in the tool that manages it. Prices are VND totals that include VAT; the API gives no VAT breakdown."
    ],
    sdk::ResizeServerInput,
    resize_server,
    &[SERVER_ID, FLAVOR_ID, MAX_PRICE, NO_WAIT],
    &[],
    &[],
    [
        required_id!(sdk::ResizeServerInput, server_id, SERVER_ID, "ServerID"),
        required_id!(sdk::ResizeServerInput, flavor_id, FLAVOR_ID, "FlavorID"),
        operation_field!(
            "MaxPrice",
            MAX_PRICE,
            max_price,
            as_f64,
            f64,
            Requirement::Optional
        ),
        operation_field!(
            "NoWait",
            NO_WAIT,
            no_wait,
            as_bool,
            bool,
            Requirement::Optional
        ),
    ]
);
