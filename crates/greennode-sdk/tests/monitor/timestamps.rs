use super::{client, response};
use greennode_sdk::monitor::{
    GetCheckAlarmInput, GetCheckInput, GetDashboardInput, GetLogProjectInput,
    GetNotificationQuotaInput, GetQuotaStatusInput, GetSyntheticQuotaInput, ListChannelsInput,
    ListCheckAlarmHistoryInput, ListCheckResponseTimesInput, ListLocationsInput,
    RenewSyntheticQuotaInput,
};
use greennode_sdk::testing::Server;
use greennode_sdk::{ErrorClass, Failure, RequestContext, WriteDispatch};
use serde_json::{Value, json};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("../fixtures/monitor/", $name, ".json"))
    };
}

const CARRY: &str = "2000-01-01T00:00:00-00:60";
const NORMALIZED: &str = "2000-01-01T00:00:00-01:00";
const SPACE: &str = "2000-01-01 00:00:00Z";
const QUOTA: &str = fixture!("quota_synthetic");
const QUOTA_DETAIL: &str = fixture!("quota_quota_detail");
const SNAPSHOT: &str = fixture!("check_alarm_snapshot");
const DEFINITION: &str = fixture!("check_alarm_definition");
const HISTORY: &str = fixture!("remaining_history");
const TIMING_SNAPSHOT: &str = fixture!("response_time_check");
const QUOTA_STRUCTURE: &str = "quota response had invalid structure";
const ALARM_DECODE: &str = "check alarm request failed; response withheld";
const ALARM_STRUCTURE: &str = "check alarm response rejected; body withheld";
const QUOTA_FIELDS: [(&str, &str); 4] = [
    ("startTime", "StartTime"),
    ("endTime", "EndTime"),
    ("createdAt", "CreatedAt"),
    ("updatedAt", "UpdatedAt"),
];

fn fixture_with(raw: &str, values: &[(&str, &str)]) -> String {
    let mut json: Value = serde_json::from_str(raw).unwrap();
    for (field, value) in values {
        let (parent, key) = field.rsplit_once('/').unwrap();
        json.pointer_mut(parent).unwrap()[key] = Value::String((*value).into());
    }
    json.to_string()
}

fn expected_failure<T>(result: Result<T, Failure<T>>, case: &str) -> Failure<T> {
    let Err(failure) = result else {
        panic!("accepted {case}");
    };
    failure
}

fn assert_response_error<T>(
    result: Result<T, Failure<T>>,
    operation: &str,
    message: &str,
    case: &str,
) {
    let failure = expected_failure(result, &format!("{operation} {case}"));
    assert_eq!(
        failure.error().class(),
        ErrorClass::Api,
        "{operation} {case}"
    );
    let api = failure.error().api_error().expect("service error envelope");
    assert!(
        api.operation() == operation
            && api.status() == Some(200)
            && api.code() == "InvalidResponse"
            && api.message() == message,
        "{operation} {case} envelope"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotAWrite);
    assert!(failure.partial().is_none());
}

fn history_input() -> ListCheckAlarmHistoryInput {
    let mut input = ListCheckAlarmHistoryInput::new("chk-1");
    input.start = "2000-01-01T00:00:00Z".into();
    input.end = "2000-01-05T00:00:00Z".into();
    input
}

fn timing_input() -> ListCheckResponseTimesInput {
    let mut input = ListCheckResponseTimesInput::new("chk-1");
    input.start = "2000-01-04T00:00:00Z".into();
    input.end = "2000-01-05T00:00:00Z".into();
    input
}

#[tokio::test]
async fn response_times_ignore_dropped_fields_in_flow_check() {
    use greennode_sdk::testing::flow_check_scope;
    let groups = json!([{"name":"syntt.http.response_time","dimensions":{"location_id":"loc-1"},"statistics":[{"key":"2000-01-04T01:00:00Z","value":"1"}],"ignored":"independent-check"}]);
    let server = Server::start(vec![
        response("200 OK", TIMING_SNAPSHOT),
        response("200 OK", &groups.to_string()),
        response("200 OK", r#"{"id":"independent-check"}"#),
    ]);
    let ctx = RequestContext::new().0;
    let client = client(&server);
    let result = flow_check_scope(
        "monitor response times projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client
                .list_check_response_times(&ctx, timing_input())
                .await
                .unwrap();
            client
                .get_check(&ctx, GetCheckInput::new("independent-check"))
                .await
        }),
    )
    .await;
    assert_eq!(server.requests(), 3);
    assert!(result.is_ok());
}

#[tokio::test]
async fn synthetic_quota_rejects_space_in_each_timestamp_before_detail_request() {
    let (ctx, _) = RequestContext::new();
    for (wire, _) in QUOTA_FIELDS {
        let body = fixture_with(QUOTA, &[(&format!("/{wire}"), SPACE)]);
        let server = Server::start(vec![
            response("200 OK", &body),
            response("200 OK", QUOTA_DETAIL),
        ]);
        let result = client(&server)
            .get_synthetic_quota(&ctx, GetSyntheticQuotaInput)
            .await;
        assert_eq!(server.requests(), 1, "{wire} stopped the detail request");
        assert_response_error(result, "monitor.GetSyntheticQuota", QUOTA_STRUCTURE, wire);
    }
}

#[tokio::test]
async fn synthetic_quota_accepts_offset_carry_in_each_timestamp_and_reads_detail() {
    let (ctx, _) = RequestContext::new();
    for (wire, output) in QUOTA_FIELDS {
        let body = fixture_with(QUOTA, &[(&format!("/{wire}"), CARRY)]);
        let server = Server::start(vec![
            response("200 OK", &body),
            response("200 OK", QUOTA_DETAIL),
        ]);
        let result = client(&server)
            .get_synthetic_quota(&ctx, GetSyntheticQuotaInput)
            .await;
        assert_eq!(server.requests(), 2, "{wire} permitted the detail request");
        let json = serde_json::to_value(result.expect("valid quota timestamp")).unwrap();
        assert!(json["Quota"][output] == NORMALIZED, "Quota.{output}");
    }
}

#[tokio::test]
async fn notification_quota_and_quota_status_share_wire_timestamp_rules() {
    let (ctx, _) = RequestContext::new();
    let notification = fixture!("notification_quota_email");
    for (text, valid) in [(SPACE, false), (CARRY, true)] {
        let body = fixture_with(notification, &[("/updatedAt", text)]);
        let server = Server::start(vec![response("200 OK", &body)]);
        let quota = client(&server)
            .get_notification_quota(&ctx, GetNotificationQuotaInput::new("Email"))
            .await;
        assert_eq!(server.requests(), 1);
        if valid {
            let json = serde_json::to_value(quota.expect("valid notification timestamp")).unwrap();
            assert!(
                json["Quota"]["UpdatedAt"] == NORMALIZED,
                "notification quota UpdatedAt"
            );
        } else {
            assert_response_error(
                quota,
                "monitor.GetNotificationQuota",
                QUOTA_STRUCTURE,
                "updatedAt",
            );
        }
        let server = Server::start(vec![
            response("200 OK", &body),
            response("200 OK", fixture!("notification_quote_packages")),
        ]);
        let status = client(&server)
            .get_quota_status(
                &ctx,
                GetQuotaStatusInput {
                    kind: "email".into(),
                },
            )
            .await;
        if valid {
            assert_eq!(server.requests(), 2);
            let json = serde_json::to_value(status.expect("valid quota status timestamp")).unwrap();
            assert!(
                json["Items"][0]["Quota"]["UpdatedAt"] == "2000-01-01T01:00:00Z",
                "quota status UpdatedAt"
            );
        } else {
            assert_eq!(server.requests(), 1);
            let failure = expected_failure(status, "invalid quota status timestamp");
            let json = serde_json::to_value(failure.partial().expect("unavailable row")).unwrap();
            assert!(
                json["Items"][0]["Error"]["Code"] == "InvalidResponse"
                    && json["Items"][0]["Error"]["Operation"] == "monitor.GetQuotaStatus"
                    && json["Items"][0]["Error"]["Status"] == 200,
                "quota status error row"
            );
        }
    }
}

#[tokio::test]
async fn alarm_definition_uses_typed_timestamp_rules_for_all_four_fields() {
    let (ctx, _) = RequestContext::new();
    for (wire, output) in [
        ("/data/status/status_updated_at", "/Alarm/StatusUpdatedAt"),
        (
            "/data/alarms/0/state_updated_timestamp",
            "/Alarm/Locations/0/StateUpdatedAt",
        ),
        (
            "/data/alarms/0/updated_timestamp",
            "/Alarm/Locations/0/UpdatedAt",
        ),
        (
            "/data/alarms/0/created_timestamp",
            "/Alarm/Locations/0/CreatedAt",
        ),
    ] {
        for (text, valid) in [(SPACE, false), (CARRY, true)] {
            let definition = fixture_with(DEFINITION, &[(wire, text)]);
            let server = Server::start(vec![
                response("200 OK", SNAPSHOT),
                response("200 OK", &definition),
            ]);
            let alarm = client(&server)
                .get_check_alarm(&ctx, GetCheckAlarmInput::new("chk-1"))
                .await;
            assert_eq!(server.requests(), 2);
            if valid {
                let json = serde_json::to_value(alarm.expect("valid alarm timestamp")).unwrap();
                assert!(
                    json.pointer(output)
                        .is_some_and(|value| value == NORMALIZED),
                    "{output}"
                );
            } else {
                assert_response_error(alarm, "monitor.GetCheckAlarm", ALARM_DECODE, wire);
            }
        }
    }
}

#[tokio::test]
async fn history_transition_decodes_go_timestamp_layout() {
    let (ctx, _) = RequestContext::new();
    for (text, valid) in [(SPACE, false), (CARRY, true)] {
        let history = fixture_with(HISTORY, &[("/data/0/timestamp", text)]);
        let server = Server::start(vec![
            response("200 OK", SNAPSHOT),
            response("200 OK", DEFINITION),
            response("200 OK", &history),
        ]);
        let result = client(&server)
            .list_check_alarm_history(&ctx, history_input())
            .await;
        assert_eq!(server.requests(), 3);
        if valid {
            let json = serde_json::to_value(result.expect("valid transition timestamp")).unwrap();
            assert!(
                json["Items"][0]["Timestamp"] == NORMALIZED,
                "history Timestamp"
            );
        } else {
            assert_response_error(
                result,
                "monitor.ListCheckAlarmHistory",
                ALARM_DECODE,
                "timestamp",
            );
        }
    }
}

#[tokio::test]
async fn history_window_uses_go_timestamp_layout_for_both_input_bounds() {
    let (ctx, _) = RequestContext::new();
    for (field, date) in [("Start", "2000-01-01"), ("End", "2000-01-05")] {
        for (suffix, valid) in [(" 00:00:00Z", false), ("T00:00:00-00:60", true)] {
            let mut input = history_input();
            let value = format!("{date}{suffix}");
            if field == "Start" {
                input.start = value;
            } else {
                input.end = value;
            }
            let server = Server::start(vec![
                response("200 OK", SNAPSHOT),
                response("200 OK", DEFINITION),
                response("200 OK", HISTORY),
            ]);
            let result = client(&server).list_check_alarm_history(&ctx, input).await;
            if valid {
                let json = serde_json::to_value(result.expect("valid history window")).unwrap();
                assert!(
                    json[field] == format!("{date}T00:00:00-01:00"),
                    "history {field}"
                );
                assert_eq!(server.requests(), 3);
            } else {
                assert_eq!(
                    expected_failure(result, "invalid history window")
                        .error()
                        .class(),
                    ErrorClass::InvalidInput
                );
                assert_eq!(server.requests(), 0);
            }
        }
    }
}

#[tokio::test]
async fn timing_window_enforces_go_prefilter_for_both_input_bounds() {
    let (ctx, _) = RequestContext::new();
    for (field, time) in [("Start", "00:00:00"), ("End", "22:00:00")] {
        for (separator, offset, valid) in [
            (" ", "Z", false),
            ("T", "-00:60", false),
            ("t", "-01:00", true),
        ] {
            let mut input = timing_input();
            let value = format!("2000-01-04{separator}{time}{offset}");
            if field == "Start" {
                input.start = value;
            } else {
                input.end = value;
            }
            let server = Server::start(vec![
                response("200 OK", TIMING_SNAPSHOT),
                response("200 OK", "[]"),
            ]);
            let result = client(&server).list_check_response_times(&ctx, input).await;
            assert_eq!(
                server.requests(),
                if valid { 2 } else { 0 },
                "timing {field}"
            );
            if valid {
                let json = serde_json::to_value(result.expect("valid timing window")).unwrap();
                let utc = if field == "Start" {
                    "2000-01-04T01:00:00Z"
                } else {
                    "2000-01-04T23:00:00Z"
                };
                assert!(json[field] == utc, "timing {field}");
            } else {
                assert_eq!(
                    expected_failure(result, "invalid timing window")
                        .error()
                        .class(),
                    ErrorClass::InvalidInput
                );
            }
        }
    }
}

#[tokio::test]
async fn timing_bucket_enforces_go_prefilter_before_projection() {
    let (ctx, _) = RequestContext::new();
    for (time, valid) in [
        ("2000-01-04 00:00:00Z", false),
        ("2000-01-04T00:00:00-00:60", false),
        ("2000-01-04t00:00:00-01:00", true),
    ] {
        let body = json!([{"name":"syntt.http.response_time","dimensions":{"location_id":"loc-1"},"statistics":[{"key":time,"value":"1"}]}]);
        let server = Server::start(vec![
            response("200 OK", TIMING_SNAPSHOT),
            response("200 OK", &body.to_string()),
        ]);
        let result = client(&server)
            .list_check_response_times(&ctx, timing_input())
            .await;
        assert_eq!(server.requests(), 2);
        if valid {
            let json = serde_json::to_value(result.expect("valid bucket timestamp")).unwrap();
            assert!(
                json["Items"][0]["Points"][0]["Timestamp"] == "2000-01-04T01:00:00Z",
                "bucket Timestamp"
            );
        } else {
            assert_response_error(
                result,
                "monitor.ListCheckResponseTimes",
                ALARM_STRUCTURE,
                "bucket timestamp",
            );
        }
    }
}

#[tokio::test]
async fn renewal_quote_validates_expected_end_time_before_reading() {
    let (ctx, _) = RequestContext::new();
    for (text, valid) in [
        ("2099-02-01 00:00:00Z", false),
        ("2099-01-31T23:00:00-00:60", true),
    ] {
        let server = Server::start(
            [
                fixture!("synthetic_quote_renewal"),
                QUOTA_DETAIL,
                fixture!("quota_classes"),
                fixture!("quota_class_packages"),
                "[]",
                fixture!("quota_settings"),
                fixture!("synthetic_quote_price"),
            ]
            .map(|body| response("200 OK", body))
            .into(),
        );
        let result = client(&server)
            .quote_renew_synthetic_quota(&ctx, RenewSyntheticQuotaInput::new(text))
            .await;
        assert_eq!(
            server.requests(),
            if valid { 7 } else { 0 },
            "ExpectedEndTime dispatch"
        );
        if valid {
            let json = serde_json::to_value(result.expect("valid renewal expiration")).unwrap();
            assert!(
                json["ExpectedEndTime"] == "2099-02-01T07:00:00+07:00",
                "renewal ExpectedEndTime"
            );
        } else {
            assert_eq!(
                expected_failure(result, "invalid renewal expiration")
                    .error()
                    .class(),
                ErrorClass::InvalidInput
            );
        }
    }
}

#[tokio::test]
async fn plain_text_timestamp_fields_keep_provider_spelling() {
    let (ctx, _) = RequestContext::new();
    for (created, updated) in [(SPACE, CARRY), (CARRY, SPACE)] {
        let body = fixture_with(
            fixture!("remaining_check"),
            &[("/created_at", created), ("/updated_at", updated)],
        );
        let server = Server::start(vec![response("200 OK", &body)]);
        let output = client(&server)
            .get_check(&ctx, GetCheckInput::new("chk-1"))
            .await
            .unwrap();
        assert!(
            output.check.created_at == created && output.check.updated_at == updated,
            "Check dates"
        );
        let body = fixture_with(
            fixture!("remaining_locations"),
            &[("/0/created_at", created), ("/0/updated_at", updated)],
        );
        let server = Server::start(vec![response("200 OK", &body)]);
        let output = client(&server)
            .list_locations(&ctx, ListLocationsInput)
            .await
            .unwrap();
        assert!(
            output.items[0].created_at == created && output.items[0].updated_at == updated,
            "Location dates"
        );
        let body = fixture_with(
            fixture!("get_dashboard_system"),
            &[("/createdAt", created), ("/updatedAt", updated)],
        );
        let server = Server::start(vec![response("200 OK", &body)]);
        let output = client(&server)
            .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
            .await
            .unwrap();
        assert!(
            output.dashboard.created_at == created && output.dashboard.updated_at == updated,
            "Dashboard dates"
        );
        let body = fixture_with(
            fixture!("remaining_channels"),
            &[
                ("/lstData/0/createdDate", created),
                ("/lstData/0/updatedDate", updated),
            ],
        );
        let server = Server::start(vec![response("200 OK", &body)]);
        let output = client(&server)
            .list_channels(&ctx, ListChannelsInput::default())
            .await
            .unwrap();
        assert!(
            output.items[0].created_date == created && output.items[0].updated_date == updated,
            "Channel dates"
        );
    }
    for text in [SPACE, CARRY] {
        let body = fixture_with(fixture!("remaining_log_project"), &[("/createdAt", text)]);
        let server = Server::start(vec![response("200 OK", &body)]);
        let output = client(&server)
            .get_log_project(&ctx, GetLogProjectInput::new("project-1"))
            .await
            .unwrap();
        assert!(output.log_project.created_at == text, "Log project date");
    }
}
