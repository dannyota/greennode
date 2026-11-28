use super::{invoke, response, response_with_status};
use greennode_sdk::testing::{Response, Server};
use serde_json::json;
use std::process::ExitCode;

macro_rules! fixture {
    ($file:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../greennode-sdk/tests/fixtures/monitor/",
            $file,
            ".json"
        ))
    };
}

fn envelope(
    command: &str,
    flags: &[&str],
    replies: Vec<Response>,
    case: &str,
    expected: Option<serde_json::Value>,
) {
    let count = replies.len();
    let server = Server::start(replies);
    let args: Vec<_> = std::iter::once(command)
        .chain(flags.iter().copied())
        .collect();
    let (exit, stdout, stderr) = invoke(&args, &server);
    if let Some(expected) = expected {
        let actual = serde_json::from_slice::<serde_json::Value>(&stderr);
        assert!(
            exit == ExitCode::from(1)
                && stdout.is_empty()
                && actual.is_ok_and(|actual| actual == json!({"error":expected})),
            "{command} {case}"
        );
    } else {
        assert!(
            exit == ExitCode::SUCCESS && !stdout.is_empty() && stderr.is_empty(),
            "{command} {case}"
        );
    }
    assert_eq!(server.requests(), count, "{command} {case}");
}

fn error(operation: &str, code: &str, message: &str, status: Option<u16>) -> serde_json::Value {
    let mut value =
        json!({"operation":format!("monitor.{operation}"), "code":code, "message":message});
    if let Some(status) = status {
        value["status"] = status.into();
    }
    value
}

fn typed(operation: &str) -> serde_json::Value {
    error(
        operation,
        "RequestFailed",
        &format!("monitor.{operation}: request failed: response failed to decode"),
        None,
    )
}

fn structure(operation: &str, message: &str) -> serde_json::Value {
    error(operation, "InvalidResponse", message, Some(200))
}

const REJECTED: &str = "check alarm response rejected; body withheld";
const REQUEST_FAILED: &str = "check alarm request failed; response withheld";
const QUOTA_STRUCTURE: &str = "quota response had invalid structure";
const INCOMPLETE: &str = "name search was incomplete or ambiguous";
const WINDOW: &[&str] = &[
    "--check-id",
    "chk-1",
    "--start",
    "2000-01-01T00:00:00Z",
    "--end",
    "2000-01-05T00:00:00Z",
];

#[test]
fn check_alarm_typed_fields_fail_before_shape_validation() {
    let snapshot = fixture!("check_alarm_snapshot");
    let definition = fixture!("check_alarm_definition");
    let history = fixture!("remaining_history");
    for (leg, prefix, missing, nullable, invalid) in [
        (
            "snapshot",
            &[][..],
            r#"{"id":"chk-1","options":{}}"#,
            r#"{"id":"chk-1","history_alarm":"alarm-1","options":{"test_frequency":null}}"#,
            [
                r#"{"id":"chk-1","history_alarm":"alarm-1","options":{"test_frequency":0}}"#
                    .to_owned(),
                r#"{"id":"chk-1","options":{"test_frequency":0.5}}"#.to_owned(),
            ],
        ),
        (
            "definition",
            &[snapshot][..],
            "{}",
            r#"{"data":{"status":{"status_updated_at":null}}}"#,
            [
                definition.replace("2000-01-03T00:00:00Z", "bad-time"),
                definition.replace("2000-01-03T00:00:00Z", r"2000-01-03\u005400:00:00Z"),
            ],
        ),
        (
            "transition",
            &[snapshot, definition][..],
            r#"{"data":[{}]}"#,
            r#"{"data":[{"timestamp":null}]}"#,
            [
                history.replace("2000-01-04T00:00:00Z", "bad-time"),
                r#"{"data":[{"timestamp":42}]}"#.to_owned(),
            ],
        ),
    ] {
        for (case, body, message) in [
            ("missing", missing, REJECTED),
            ("null", nullable, REJECTED),
            ("invalid", &invalid[0], REQUEST_FAILED),
            ("second invalid", &invalid[1], REQUEST_FAILED),
        ] {
            envelope(
                "list-check-alarm-history",
                WINDOW,
                prefix.iter().copied().chain([body]).map(response).collect(),
                &format!("{leg} {case}"),
                Some(structure("ListCheckAlarmHistory", message)),
            );
        }
    }
}

#[test]
fn response_times_validate_raw_json_after_transport_decoding() {
    let flags = &[
        "--check-id",
        "chk-1",
        "--start",
        "2000-01-04T00:00:00Z",
        "--end",
        "2000-01-05T00:00:00Z",
    ];
    let snapshot = fixture!("response_time_check");
    for (leg, prefix, invalid) in [
        ("snapshot", &[][..], r#"{"id":42}"#),
        (
            "statistics",
            &[snapshot][..],
            r#"[{"name":"syntt.http.response_time","dimensions":{"location_id":"loc-1"},"statistics":[{"key":"bad-time","value":"1"}]}]"#,
        ),
    ] {
        for (case, body, message) in [
            ("syntax", "{", REQUEST_FAILED),
            ("null", "null", REJECTED),
            ("missing", "{}", REJECTED),
            ("invalid", invalid, REJECTED),
        ] {
            envelope(
                "list-check-response-times",
                flags,
                prefix.iter().copied().chain([body]).map(response).collect(),
                &format!("{leg} {case}"),
                Some(structure("ListCheckResponseTimes", message)),
            );
        }
    }
}

#[test]
fn inventory_lists_check_typed_values_before_page_requirements() {
    for (command, operation, flags, missing, nullable, invalid, needs_page) in [
        (
            "list-checks",
            "ListChecks",
            &[][..],
            "[{}]",
            "null",
            r#"[{"options":{"test_frequency":1.5}}]"#,
            false,
        ),
        (
            "list-locations",
            "ListLocations",
            &[][..],
            "[{}]",
            "null",
            r#"[{"created_at":34}]"#,
            false,
        ),
        (
            "list-channel-types",
            "ListChannelTypes",
            &[][..],
            "{}",
            r#"{"lstData":null}"#,
            r#"{"lstData":[{"name":42}]}"#,
            false,
        ),
        (
            "list-channels",
            "ListChannels",
            &[][..],
            "{}",
            r#"{"lstData":null}"#,
            r#"{"lstData":[{"header":[]}]}"#,
            false,
        ),
        (
            "list-log-project-classes",
            "ListLogProjectClasses",
            &[][..],
            "[{}]",
            "null",
            r#"[{"config":{"retentions":42}}]"#,
            false,
        ),
        (
            "list-log-projects",
            "ListLogProjects",
            &[][..],
            "{}",
            r#"{"content":null}"#,
            r#"{"content":[{"name":42}]}"#,
            true,
        ),
        (
            "list-alarms",
            "ListAlarms",
            &["--kind", "Log"][..],
            "{}",
            r#"{"lstData":null}"#,
            r#"{"lstData":[{"alarmLog":{"logSearchQuery":[]}}]}"#,
            true,
        ),
    ] {
        for (case, body) in [("missing", missing), ("null", nullable)] {
            envelope(
                command,
                flags,
                vec![response(body)],
                case,
                needs_page.then(|| structure(operation, INCOMPLETE)),
            );
        }
        envelope(
            command,
            flags,
            vec![response(invalid)],
            "invalid typed value",
            Some(typed(operation)),
        );
    }
}

#[test]
fn dashboard_and_quota_lists_validate_fields_after_transport_decoding() {
    for (command, operation, flags, missing, nullable, invalid, message) in [
        (
            "list-dashboards",
            "ListDashboards",
            &[][..],
            "{}",
            r#"{"lstData":null}"#,
            r#"{"lstData":[],"page":"1"}"#,
            "vMonitor response withheld",
        ),
        (
            "list-synthetic-packages",
            "ListSyntheticPackages",
            &[][..],
            "[{}]",
            "null",
            r#"[{"id":"class-1","name":42}]"#,
            QUOTA_STRUCTURE,
        ),
        (
            "list-notification-packages",
            "ListNotificationPackages",
            &["--kind", "Email"][..],
            "[{}]",
            "null",
            r#"[{"id":"p","name":"P","amount":"1"}]"#,
            QUOTA_STRUCTURE,
        ),
    ] {
        for (case, body) in [
            ("missing", missing),
            ("null", nullable),
            ("invalid typed value", invalid),
        ] {
            envelope(
                command,
                flags,
                vec![response(body)],
                case,
                Some(structure(operation, message)),
            );
        }
    }
}

#[test]
fn quotes_check_typed_fields_before_required_price_and_quote_guards() {
    for (case, body, expected) in [
        (
            "missing",
            "{}",
            error(
                "QuoteCreateLogProject",
                "RequestFailed",
                "quote response had no price",
                Some(200),
            ),
        ),
        (
            "null",
            r#"{"optimumPrice":null}"#,
            error(
                "QuoteCreateLogProject",
                "RequestFailed",
                "quote response had no price",
                Some(200),
            ),
        ),
        (
            "invalid typed value",
            r#"{"optimumPrice":1e400}"#,
            typed("QuoteCreateLogProject"),
        ),
    ] {
        envelope(
            "quote-create-log-project",
            &["--name", "Logs"],
            vec![response(fixture!("remaining_log_classes")), response(body)],
            case,
            Some(expected),
        );
    }
    for (case, body) in [
        ("missing", "{}"),
        ("null", r#"{"optimumPrice":null}"#),
        ("invalid typed value", r#"{"optimumPrice":"1"}"#),
    ] {
        envelope(
            "quote-create-notification-quota",
            &["--kind", "Email"],
            vec![
                response_with_status("404 Not Found", fixture!("notification_quote_absent")),
                response(fixture!("notification_quote_packages")),
                response(body),
            ],
            case,
            Some(structure("QuoteCreateNotificationQuota", QUOTA_STRUCTURE)),
        );
        for (command, operation, flags, mut prefix) in [
            (
                "quote-create-synthetic-quota",
                "QuoteCreateSyntheticQuota",
                &[
                    "--class-id",
                    "class-1",
                    "--package-id",
                    "unit_1",
                    "--quantity",
                    "10",
                ][..],
                vec![response_with_status(
                    "404 Not Found",
                    fixture!("synthetic_quote_absent"),
                )],
            ),
            (
                "quote-renew-synthetic-quota",
                "QuoteRenewSyntheticQuota",
                &["--expected-end-time", "2099-02-01T00:00:00Z"][..],
                vec![
                    response(fixture!("synthetic_quote_renewal")),
                    response(fixture!("quota_quota_detail")),
                ],
            ),
        ] {
            prefix.extend(
                [
                    fixture!("quota_classes"),
                    fixture!("quota_class_packages"),
                    "[]",
                    fixture!("quota_settings"),
                    body,
                ]
                .map(response),
            );
            envelope(
                command,
                flags,
                prefix,
                case,
                Some(structure(operation, QUOTA_STRUCTURE)),
            );
        }
    }
}

#[test]
fn typed_wire_objects_refuse_positional_arrays_during_decoding() {
    envelope(
        "list-channels",
        &[],
        vec![response("[null,null,null,null,null]")],
        "page array",
        Some(typed("ListChannels")),
    );
    envelope(
        "list-check-alarm-history",
        WINDOW,
        vec![
            response(fixture!("check_alarm_snapshot")),
            response(r#"{"data":[null,null,null]}"#),
        ],
        "definition array",
        Some(structure("ListCheckAlarmHistory", REQUEST_FAILED)),
    );
}

#[test]
fn synthetic_quota_timestamp_envelope_and_detail_dispatch_match_go() {
    let command = "get-synthetic-quota";
    for (stamp, count) in [
        ("2000-01-01 00:00:00Z", 1),
        ("2000-01-01T00:00:00-00:60", 2),
    ] {
        let mut body: serde_json::Value =
            serde_json::from_str(fixture!("quota_synthetic")).unwrap();
        body["startTime"] = stamp.into();
        let server = Server::start(vec![
            response(&body.to_string()),
            response(fixture!("quota_quota_detail")),
        ]);
        let (exit, stdout, stderr) = invoke(&[command, "--output", "json"], &server);
        assert_eq!(server.requests(), count, "synthetic quota detail dispatch");
        if count == 1 {
            let expected = json!({"error":structure("GetSyntheticQuota", QUOTA_STRUCTURE)});
            let error = serde_json::from_slice::<serde_json::Value>(&stderr);
            assert!(
                exit == ExitCode::from(1)
                    && stdout.is_empty()
                    && error.is_ok_and(|error| error == expected),
                "invalid synthetic quota timestamp"
            );
        } else {
            assert!(
                exit == ExitCode::SUCCESS && stderr.is_empty(),
                "valid synthetic quota timestamp"
            );
            let data: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert!(
                data["Quota"]["StartTime"] == "2000-01-01T00:00:00-01:00",
                "synthetic quota start time"
            );
        }
    }
}
