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
fn reserved_key_in_ignored_quote_field_fails_before_request() {
    let server = Server::start(vec![]);
    let (status, _, stderr) = invoke(
        &[
            "quote-create-log-project",
            "--name",
            "toy",
            "--cli-input-json",
            r#"{"MaxPrice":{"a":1,"$serde_json::private::RawValue":2}}"#,
        ],
        &server,
    );
    assert_eq!(status, ExitCode::from(2));
    let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(error["error"]["code"], "InvalidUsage");
    assert_eq!(server.requests(), 0);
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

#[test]
fn monitor_composite_decode_envelopes_follow_every_request_leg() {
    fn check(
        command: &str,
        args: &[&str],
        replies: &[&str],
        status: u8,
        expected: serde_json::Value,
        case: &str,
    ) {
        let server = Server::start(replies.iter().copied().map(response).collect());
        let args: Vec<_> = std::iter::once(command)
            .chain(args.iter().copied())
            .collect();
        let (exit, stdout, stderr) = invoke(&args, &server);
        let actual = serde_json::from_slice::<serde_json::Value>(&stderr);
        assert!(
            exit == ExitCode::from(status)
                && stdout.is_empty()
                && actual.is_ok_and(|error| error == serde_json::json!({"error":expected})),
            "{command} {case}"
        );
        assert_eq!(server.requests(), replies.len(), "{command} {case}");
    }
    let request_failed = "check alarm request failed; response withheld";
    let rejected = "check alarm response rejected; body withheld";
    let history = "list-check-alarm-history";
    let history_args = &[
        "--check-id",
        "chk-1",
        "--start",
        "2000-01-01T00:00:00Z",
        "--end",
        "2000-01-05T00:00:00Z",
    ];
    let snap = fixture!("check_alarm_snapshot");
    let definition = fixture!("check_alarm_definition");
    for (leg, prefix, nested, wrong) in [
        (
            "snapshot",
            &[][..],
            r#"{"id":"chk-1","history_alarm":"alarm-1","options":null}"#,
            r#"{"id":42}"#,
        ),
        (
            "definition",
            &[snap][..],
            r#"{"data":null}"#,
            r#"{"data":42}"#,
        ),
        (
            "history",
            &[snap, definition][..],
            r#"{"data":null}"#,
            r#"{"data":42}"#,
        ),
    ] {
        for (case, body, message) in [
            ("syntax", "{", request_failed),
            ("null", "null", rejected),
            ("nested null", nested, rejected),
            ("wrong shape", wrong, request_failed),
        ] {
            let replies: Vec<_> = prefix.iter().copied().chain([body]).collect();
            check(
                history,
                history_args,
                &replies,
                1,
                serde_json::json!({"code":"InvalidResponse","message":message,"status":200,"operation":"monitor.ListCheckAlarmHistory"}),
                &format!("{leg} {case}"),
            );
        }
    }
    let quota = "get-synthetic-quota";
    let quota_record = fixture!("quota_synthetic");
    for (leg, prefix, nested) in [
        ("quota", &[][..], r#"{"id":null}"#),
        ("detail", &[quota_record][..], r#"{"classId":null}"#),
    ] {
        for (case, body, message) in [
            ("syntax", "{", "quota response withheld"),
            ("null", "null", "quota response had invalid structure"),
            (
                "nested null",
                nested,
                "quota response had invalid structure",
            ),
            ("wrong shape", "[]", "quota response had invalid structure"),
        ] {
            let replies: Vec<_> = prefix.iter().copied().chain([body]).collect();
            check(
                quota,
                &[],
                &replies,
                1,
                serde_json::json!({"code":"InvalidResponse","message":message,"status":200,"operation":"monitor.GetSyntheticQuota"}),
                &format!("{leg} {case}"),
            );
        }
    }
    let first_page = fixture!("remaining_channels")
        .replace("channel-1", "different")
        .replace("\"totalItem\": 1", "\"totalItem\": 2");
    for (leg, prefix) in [
        ("first page", &[][..]),
        ("next page", &[first_page.as_str()][..]),
    ] {
        for (case, raw) in [("syntax", "{"), ("wrong shape", r#"{"lstData":42}"#)] {
            let replies: Vec<_> = prefix.iter().copied().chain([raw]).collect();
            check(
                "get-channel",
                &["--channel-id", "channel-1"],
                &replies,
                1,
                serde_json::json!({"code":"RequestFailed","message":"monitor.ListChannels: request failed: response failed to decode","operation":"monitor.ListChannels"}),
                &format!("{leg} {case}"),
            );
        }
        for (case, raw) in [("null", "null"), ("nested null", r#"{"lstData":null}"#)] {
            let replies: Vec<_> = prefix.iter().copied().chain([raw]).collect();
            check(
                "get-channel",
                &["--channel-id", "channel-1"],
                &replies,
                4,
                serde_json::json!({"code":"NotFound","message":"vngcloud: resource not found: channel channel-1"}),
                &format!("{leg} {case}"),
            );
        }
    }
    for (command, args, operation, raw) in [
        (
            "list-alarms",
            &["--kind", "Log"][..],
            "monitor.ListAlarms",
            r#"{"lstData":null,"page":1,"pageSize":10,"totalPage":0,"totalItem":0}"#,
        ),
        (
            "list-log-projects",
            &[][..],
            "monitor.ListLogProjects",
            r#"{"content":null,"currentPage":0,"pageSize":10,"totalPages":0,"totalElements":0}"#,
        ),
    ] {
        check(
            command,
            args,
            &[raw],
            1,
            serde_json::json!({"code":"InvalidResponse","message":"name search was incomplete or ambiguous","status":200,"operation":operation}),
            "null item collection",
        );
    }
    let quote = "quote-create-log-project";
    let args = &["--name", "Logs"];
    for (case, raw) in [("class syntax", "{"), ("class shape", "{}")] {
        check(
            quote,
            args,
            &[raw],
            1,
            serde_json::json!({"code":"RequestFailed","message":"monitor.QuoteCreateLogProject: request failed: response failed to decode","operation":"monitor.QuoteCreateLogProject"}),
            case,
        );
    }
    for raw in [
        "null",
        r#"[{"name":"Basic","status":"ACTIVE","config":null}]"#,
    ] {
        check(
            quote,
            args,
            &[raw],
            2,
            serde_json::json!({"code":"InvalidUsage","message":"vngcloud: invalid input: monitor.QuoteCreateLogProject requires Class an orderable class"}),
            "empty or null class config",
        );
    }
    check(
        quote,
        args,
        &[
            fixture!("remaining_log_classes"),
            r#"{"propertiesPrice":[{"name":null,"description":null}]}"#,
        ],
        1,
        serde_json::json!({"code":"RequestFailed","message":"quote response had no price","status":200,"operation":"monitor.QuoteCreateLogProject"}),
        "price nested null",
    );
}

#[test]
fn log_order_options_diagnostics_omit_the_rejected_values() {
    let multiple = fixture!("remaining_log_classes").replace(
        r#""packageId": "retention-1""#,
        r#""packageId": "retention-1"}, {"amount":30,"minSize":1,"packageId":"retention-2""#,
    );
    for (flags, class_fixture, expected, canary) in [
        (
            &["--class", "toy-rejected-class"][..],
            fixture!("remaining_log_classes"),
            "Class an orderable class",
            "toy-rejected-class",
        ),
        (
            &["--class", "Basic", "--retention-days", "123456"][..],
            fixture!("remaining_log_classes"),
            "RetentionDays an available retention option",
            "123456",
        ),
        (
            &["--class", "toy-multiple-class"][..],
            &*multiple.replace("Basic", "toy-multiple-class"),
            "RetentionDays an available retention option",
            "toy-multiple-class",
        ),
    ] {
        let server = Server::start(vec![response(class_fixture)]);
        let args = [
            &["quote-create-log-project", "--name", "toy-log"][..],
            flags,
        ]
        .concat();
        let (exit, stdout, stderr) = invoke(&args, &server);
        assert_eq!(exit, ExitCode::from(2));
        assert!(stdout.is_empty());
        assert!(!String::from_utf8_lossy(&stderr).contains(canary));
        let error: serde_json::Value = serde_json::from_slice(&stderr).unwrap();
        assert_eq!(error["error"]["code"], "InvalidUsage");
        assert_eq!(
            error["error"]["message"],
            format!("vngcloud: invalid input: monitor.QuoteCreateLogProject requires {expected}")
        );
        assert_eq!(server.requests(), 1);
    }
}
