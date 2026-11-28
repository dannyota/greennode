use super::{invoke, response};
use greennode_sdk::testing::Server;
use std::process::ExitCode;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../greennode-sdk/tests/fixtures/monitor/",
            $name,
            ".json"
        ))
    };
}
macro_rules! golden {
    ($name:literal) => {
        [
            include_str!(concat!("../fixtures/monitor/", $name, ".json.golden")),
            include_str!(concat!("../fixtures/monitor/", $name, ".table.golden")),
            include_str!(concat!("../fixtures/monitor/", $name, ".text.golden")),
        ]
    };
}
#[test]
fn invalid_history_range_exits_two_without_request() {
    let server = Server::start(vec![]);
    let (status, _, _) = invoke(
        &[
            "list-check-alarm-history",
            "--check-id",
            "chk-1",
            "--start",
            "2000-01-01 00:00:00Z",
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(server.requests(), 0);
}

#[test]
fn invalid_history_location_exits_two_without_request() {
    let server = Server::start(vec![response(fixture!("check_alarm_snapshot"))]);
    let (status, _, _) = invoke(
        &[
            "list-check-alarm-history",
            "--check-id",
            "chk-1",
            "--location-id",
            "loc_1",
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(server.requests(), 0);
}

#[test]
fn synthetic_usage_descriptions_keep_typed_values() {
    let usage = fixture!("remaining_synthetic_usage").replace(
        "\"api\": {\n      \"name\"",
        "\"authorization\": {\n      \"name\"",
    );
    let server = Server::start(vec![response(&usage)]);
    let (status, stdout, _) = invoke(&["get-synthetic-quota-usage", "--output", "json"], &server);
    assert_eq!(status, ExitCode::SUCCESS);
    let value: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(
        value["Usage"]["Descriptions"]["authorization"]["Name"],
        "API"
    );
}

#[test]
fn check_request_maps_keep_typed_values() {
    let check = fixture!("remaining_check")
        .replace("\"X-Value\": \"one\"", "\"Authorization\": \"safe-value\"");
    let server = Server::start(vec![response(&check)]);
    let (status, stdout, _) = invoke(
        &["get-check", "--check-id", "chk-1", "--output", "json"],
        &server,
    );
    assert_eq!(status, ExitCode::SUCCESS);
    let value: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(
        value["Check"]["Config"]["Request"]["Headers"]["Authorization"],
        "safe-value"
    );
}

#[test]
fn remaining_reads_match_go() {
    let mut mismatches = Vec::new();
    for (operation, flags, bodies, goldens) in [
        (
            "list-check-alarm-history",
            &[
                "--check-id",
                "chk-1",
                "--start",
                "2000-01-01T07:00:00+07:00",
                "--end",
                "2000-01-05T00:00:00Z",
            ][..],
            &[
                fixture!("check_alarm_snapshot"),
                fixture!("check_alarm_definition"),
                fixture!("remaining_history"),
            ][..],
            golden!("list-check-alarm-history"),
        ),
        (
            "get-alarm",
            &["--alarm-id", "alarm-1"][..],
            &[fixture!("remaining_alarm")][..],
            golden!("get-alarm"),
        ),
        (
            "list-alarms",
            &["--kind", "Log"][..],
            &[fixture!("remaining_alarms")][..],
            golden!("list-alarms"),
        ),
        (
            "get-channel",
            &["--channel-id", "channel-1"][..],
            &[fixture!("remaining_channels")][..],
            golden!("get-channel"),
        ),
        (
            "list-channels",
            &[][..],
            &[fixture!("remaining_channels")][..],
            golden!("list-channels"),
        ),
        (
            "list-channel-types",
            &[][..],
            &[fixture!("remaining_channel_types")][..],
            golden!("list-channel-types"),
        ),
        (
            "get-check",
            &["--check-id", "chk-1"][..],
            &[fixture!("remaining_check")][..],
            golden!("get-check"),
        ),
        (
            "list-checks",
            &[][..],
            &[fixture!("remaining_checks")][..],
            golden!("list-checks"),
        ),
        (
            "list-locations",
            &[][..],
            &[fixture!("remaining_locations")][..],
            golden!("list-locations"),
        ),
        (
            "get-log-project",
            &["--log-project-id", "project-1"][..],
            &[fixture!("remaining_log_project")][..],
            golden!("get-log-project"),
        ),
        (
            "list-log-projects",
            &[][..],
            &[fixture!("remaining_log_projects")][..],
            golden!("list-log-projects"),
        ),
        (
            "list-log-project-classes",
            &[][..],
            &[fixture!("remaining_log_classes")][..],
            golden!("list-log-project-classes"),
        ),
        (
            "quote-create-log-project",
            &["--name", "Logs"][..],
            &[
                fixture!("remaining_log_classes"),
                fixture!("remaining_log_quote"),
            ][..],
            golden!("quote-create-log-project"),
        ),
        (
            "get-quota-usage",
            &[][..],
            &[fixture!("remaining_quota_usage")][..],
            golden!("get-quota-usage"),
        ),
        (
            "get-synthetic-quota",
            &[][..],
            &[fixture!("quota_synthetic"), fixture!("quota_quota_detail")][..],
            golden!("get-synthetic-quota"),
        ),
        (
            "get-synthetic-quota-usage",
            &[][..],
            &[fixture!("remaining_synthetic_usage")][..],
            golden!("get-synthetic-quota-usage"),
        ),
        (
            "list-notification-packages",
            &["--kind", "Email"][..],
            &[fixture!("notification_quote_packages")][..],
            golden!("list-notification-packages"),
        ),
    ] {
        for (format, golden) in ["json", "table", "text"].into_iter().zip(goldens) {
            let server = Server::start(bodies.iter().map(|body| response(body)).collect());
            let mut args = vec![operation, "--output", format];
            args.extend(flags);
            let (status, stdout, stderr) = invoke(&args, &server);
            assert_eq!(status, ExitCode::SUCCESS, "{operation}/{format}");
            assert!(stderr.is_empty(), "{operation}/{format}");
            if stdout != golden.as_bytes() {
                mismatches.push((operation, format));
            }
            assert_eq!(server.requests(), bodies.len());
            let routes: Vec<_> = server
                .heads()
                .iter()
                .map(|head| {
                    let head = std::str::from_utf8(head).unwrap();
                    let mut segments = head.split_whitespace();
                    let method = segments.next().unwrap();
                    let path = segments.next().unwrap().split('?').next().unwrap();
                    format!("{method} {path}")
                })
                .collect();
            assert!(
                routes == routes_for(operation),
                "{operation}/{format} request routes"
            );
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

fn routes_for(operation: &str) -> &'static [&'static str] {
    match operation {
        "list-check-alarm-history" => &[
            "GET /vmonitor-uptime-manager/v1/uptimes/chk-1",
            "GET /vmonitor-api/api/v1/alarms/synthetic/metrics/mona/alarm-1",
            "GET /vmonitor-api/api/v1/alarms/synthetic/metrics/mona/sub-1/histories",
        ],
        "get-alarm" => &["GET /vmonitor-api/api/v1/alarms/alarm-1"],
        "list-alarms" => &["GET /vmonitor-api/api/v1/alarms/list"],
        "get-channel" => &["GET /notification-gateway/api/v1/notification/list/typeSearch"],
        "list-channels" => &["GET /notification-gateway/api/v1/notification/list/typeSearch"],
        "list-channel-types" => &["GET /notification-gateway/api/v1/type/list"],
        "get-check" => &["GET /vmonitor-uptime-manager/v1/uptimes/chk-1"],
        "list-checks" => &["GET /vmonitor-uptime-manager/v1/uptimes"],
        "list-locations" => &["GET /vmonitor-uptime-manager/v1/locations"],
        "get-log-project" => &["GET /log-api/v1/projects/project-1"],
        "list-log-projects" => &["GET /log-api/v1/projects"],
        "list-log-project-classes" => &["GET /billing-api/v2/log/quota-class"],
        "quote-create-log-project" => &[
            "GET /billing-api/v2/log/quota-class",
            "POST /billing-api/v2/log/prices/created-price",
        ],
        "get-quota-usage" => &["GET /billing-api/v1/quotas/usages"],
        "get-synthetic-quota" => &[
            "GET /billing-api/v1/synthetic/quota",
            "GET /billing-api/v2/synthetic/quota-1/quota-detail",
        ],
        "get-synthetic-quota-usage" => &["GET /billing-api/v1/synthetic/quota/usages"],
        "list-notification-packages" => &["GET /billing-api/v1/email/packages"],
        _ => panic!("unknown Monitor command"),
    }
}

#[test]
fn monitor_list_and_quote_decode_envelopes() {
    let history_args = &[
        "--check-id",
        "chk-1",
        "--start",
        "2000-01-01T00:00:00Z",
        "--end",
        "2000-01-05T00:00:00Z",
    ][..];
    for (command, op, args, prefix, wrong, null_error) in [
        ("list-checks", "ListChecks", &[][..], &[][..], "{}", None),
        (
            "list-locations",
            "ListLocations",
            &[][..],
            &[][..],
            "{}",
            None,
        ),
        (
            "list-channel-types",
            "ListChannelTypes",
            &[][..],
            &[][..],
            r#"{"lstData":42}"#,
            None,
        ),
        (
            "list-channels",
            "ListChannels",
            &[][..],
            &[][..],
            r#"{"lstData":42}"#,
            None,
        ),
        (
            "list-log-project-classes",
            "ListLogProjectClasses",
            &[][..],
            &[][..],
            "{}",
            None,
        ),
        (
            "list-log-projects",
            "ListLogProjects",
            &[][..],
            &[][..],
            r#"{"content":42}"#,
            Some(("InvalidResponse", "name search was incomplete or ambiguous")),
        ),
        (
            "list-alarms",
            "ListAlarms",
            &["--kind", "Log"][..],
            &[][..],
            r#"{"lstData":42}"#,
            Some(("InvalidResponse", "name search was incomplete or ambiguous")),
        ),
        (
            "list-notification-packages",
            "ListNotificationPackages",
            &["--kind", "Email"][..],
            &[][..],
            "{}",
            Some(("InvalidResponse", "quota response had invalid structure")),
        ),
        (
            "list-check-alarm-history",
            "ListCheckAlarmHistory",
            history_args,
            &[
                fixture!("check_alarm_snapshot"),
                fixture!("check_alarm_definition"),
            ][..],
            r#"{"data":42}"#,
            Some((
                "InvalidResponse",
                "check alarm response rejected; body withheld",
            )),
        ),
        (
            "quote-create-log-project",
            "QuoteCreateLogProject",
            &["--name", "Logs"][..],
            &[fixture!("remaining_log_classes")][..],
            r#"{"originalPrice":"bad"}"#,
            Some(("RequestFailed", "quote response had no price")),
        ),
    ] {
        let operation = format!("monitor.{op}");
        let decode = format!("{operation}: request failed: response failed to decode");
        for (index, body) in ["{", "null", wrong].into_iter().enumerate() {
            let server =
                Server::start(prefix.iter().copied().chain([body]).map(response).collect());
            let args: Vec<_> = std::iter::once(command)
                .chain(args.iter().copied())
                .collect();
            let (exit, stdout, stderr) = invoke(&args, &server);
            let expectation = match (command, index) {
                (_, 1) => null_error.map(|(code, message)| (code, message, Some(200))),
                ("list-check-alarm-history", 0 | 2) => Some((
                    "InvalidResponse",
                    "check alarm request failed; response withheld",
                    Some(200),
                )),
                ("list-notification-packages", 0) => {
                    Some(("InvalidResponse", "quota response withheld", Some(200)))
                }
                ("list-notification-packages", 2) => Some((
                    "InvalidResponse",
                    "quota response had invalid structure",
                    Some(200),
                )),
                _ => Some(("RequestFailed", decode.as_str(), None)),
            };
            if let Some((code, message, status)) = expectation {
                let mut expected =
                    serde_json::json!({"code":code,"message":message,"operation":operation});
                if let Some(status) = status {
                    expected["status"] = status.into();
                }
                let actual = serde_json::from_slice::<serde_json::Value>(&stderr);
                assert!(
                    exit == ExitCode::from(1)
                        && stdout.is_empty()
                        && actual.is_ok_and(|error| error == serde_json::json!({"error":expected})),
                    "{command} response {index}"
                );
            } else {
                assert!(
                    exit == ExitCode::SUCCESS && !stdout.is_empty() && stderr.is_empty(),
                    "{command} null response"
                );
            }
        }
    }
}
