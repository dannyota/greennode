#[path = "monitor/quota.rs"]
mod quota;

#[path = "monitor/notification.rs"]
mod notification;

#[path = "monitor/decode.rs"]
mod decode;

#[path = "monitor/channel_writes.rs"]
mod channel_writes;

#[path = "monitor/check_writes.rs"]
mod check_writes;

#[path = "monitor/log_alarm_writes.rs"]
mod log_alarm_writes;

#[path = "monitor/log_project_writes.rs"]
mod log_project_writes;

#[path = "monitor/quota_writes.rs"]
mod quota_writes;

#[path = "monitor/next_reads.rs"]
mod next_reads;

#[path = "monitor/remaining.rs"]
mod remaining;

#[path = "monitor/synthetic_quotes.rs"]
mod synthetic_quotes;

#[path = "monitor/synthetic_writes.rs"]
mod synthetic_writes;

use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

use greennode::cli::{Invocation, run_invocation};
use greennode_sdk::testing::{Product, Response, Server, with_product_loopback};
use greennode_sdk::{ConfigOptions, ConfigSource, RequestContext, Secret, SystemClock};

const TOKEN: &str = "toy-monitor-token";

struct Source;

impl ConfigSource for Source {
    fn var_os(&self, name: &OsStr) -> Option<OsString> {
        (name == "GREENNODE_REGION").then(|| "hcm-3".into())
    }
}

fn invoke(args: &[&str], server: &Server) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let (context, _) = RequestContext::new();
    invoke_with(args, server, &context)
}

fn invoke_with(
    args: &[&str],
    server: &Server,
    context: &RequestContext,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(invoke_async(args, server, context))
}

async fn invoke_async(
    args: &[&str],
    server: &Server,
    context: &RequestContext,
) -> (ExitCode, Vec<u8>, Vec<u8>) {
    let (mut stdin, mut stdout, mut stderr) = (std::io::empty(), Vec::new(), Vec::new());
    let options = ConfigOptions::default().with_static_token(Secret::new(TOKEN));
    let status = run_invocation(Invocation {
        args: ["greennode", "--read-only", "monitor"]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect(),
        source: &Source,
        config_options: with_product_loopback(Product::Monitor, options, server),
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        stdin_terminal: false,
        stdout_terminal: false,
        stderr_terminal: false,
        clock: std::sync::Arc::new(SystemClock),
        context,
    })
    .await;
    for stream in [&stdout, &stderr] {
        assert!(!String::from_utf8_lossy(stream).contains(TOKEN));
    }
    (status, stdout, stderr)
}

#[tokio::test]
async fn credential_exhaustion_keeps_quota_status_classification() {
    let server = Server::start(vec![]);
    let (context, _) = RequestContext::new();
    let (exit, stdout, stderr) = greennode_sdk::testing::credential_limit_fixture(
        0,
        invoke_async(&["quota-status"], &server, &context),
    )
    .await;
    assert_eq!(server.requests(), 0);
    assert!(stdout.is_empty());
    assert_eq!(exit, ExitCode::from(1));
    assert_eq!(
        stderr,
        include_bytes!("fixtures/monitor/quota-status-partial.json.stderr.golden")
    );
}

macro_rules! body {
    ($file:literal) => {
        include_str!(concat!(
            "../../greennode-sdk/tests/fixtures/monitor/",
            $file,
            ".json"
        ))
    };
}

#[test]
fn channel_lookup_refuses_reflection_outside_the_output_fields() {
    let clean = body!("remaining_channels");
    let mut page: serde_json::Value = serde_json::from_str(clean).unwrap();
    page["ignored"] = serde_json::json!(TOKEN);
    let server = Server::start(vec![response(&page.to_string())]);
    let (exit, stdout, stderr) = invoke(&["get-channel", "--channel-id", "channel-1"], &server);
    assert_eq!(server.requests(), 1);
    assert_eq!(exit, ExitCode::from(1));
    assert!(stdout.is_empty());
    assert!(!stderr.is_empty());
}

macro_rules! case {
    ($operation:literal, $flags:expr, $responses:expr) => {
        (
            $operation,
            $flags,
            $responses,
            [
                include_str!(concat!("fixtures/monitor/", $operation, ".json.golden")),
                include_str!(concat!("fixtures/monitor/", $operation, ".table.golden")),
                include_str!(concat!("fixtures/monitor/", $operation, ".text.golden")),
            ],
        )
    };
}

fn response(body: &str) -> Response {
    response_with_status("200 OK", body)
}

fn response_with_status(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn monitor_reads_match_go_goldens_in_every_format() {
    for (operation, flags, responses, goldens) in [
        case!(
            "get-dashboard",
            &["--dashboard-id", "dash-1"][..],
            &[body!("get_dashboard_system")][..]
        ),
        case!(
            "list-dashboards",
            &["--system"][..],
            &[body!("list_dashboards_system")][..]
        ),
        case!(
            "list-check-response-times",
            &[
                "--check-id",
                "chk-1",
                "--start",
                "2000-01-01T00:00:00Z",
                "--end",
                "2000-01-02T00:00:00Z"
            ][..],
            &[
                body!("response_time_check"),
                body!("ListCheckResponseTimes")
            ][..]
        ),
    ] {
        for (format, golden) in ["json", "table", "text"].into_iter().zip(goldens) {
            let server = Server::start(responses.iter().map(|data| response(data)).collect());
            let mut args = vec![operation, "--output", format];
            args.extend(flags);
            let (status, stdout, stderr) = invoke(&args, &server);
            assert_eq!(status, ExitCode::SUCCESS, "{operation}/{format}");
            assert!(stderr.is_empty(), "{operation}/{format}");
            assert_eq!(stdout, golden.as_bytes(), "{operation}/{format}");
            assert_eq!(server.requests(), responses.len());
        }
    }
}

#[test]
fn dashboard_rejects_reflected_name_before_query_output() {
    let reflected = body!("get_dashboard_system").replace("Synthetic", "toy%2Dmonitor%2Dtoken");
    let server = Server::start(vec![response(&reflected)]);
    let (status, output, stderr) = invoke(
        &[
            "get-dashboard",
            "--dashboard-id",
            "dash-1",
            "--query",
            "Dashboard.Name",
        ],
        &server,
    );
    assert_ne!(status, ExitCode::SUCCESS);
    assert!(output.is_empty());
    assert!(String::from_utf8_lossy(&stderr).contains("InvalidResponse"));
}
