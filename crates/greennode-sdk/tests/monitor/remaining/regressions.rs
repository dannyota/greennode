use super::super::client_with_token;
use super::{DEFINITION, HISTORY, SNAPSHOT, client, history_input, response};
use greennode_sdk::testing::Server;
use greennode_sdk::{ErrorClass, RequestContext};

#[tokio::test]
async fn history_scrubs_credential_key_markers() {
    let history = HISTORY.replace("ALARM", "Client_Secret marker-test");
    let server = Server::start(vec![
        response("200 OK", SNAPSHOT),
        response("200 OK", DEFINITION),
        response("200 OK", &history),
    ]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .list_check_alarm_history(&ctx, history_input())
        .await
        .unwrap();
    assert!(output.items[0].new_state == "[redacted]", "NewState");
    assert!(output.items[0].sub_alarms[0].state == "[redacted]", "State");
    assert!(output.items[0].old_state == "OK", "OldState");
}

#[tokio::test]
async fn quota_usage_scrubs_credential_key_markers() {
    use greennode_sdk::monitor::GetSyntheticQuotaUsageInput;
    let body = include_str!("../../fixtures/monitor/remaining_synthetic_usage.json")
        .replace("Used checks", "Client_Secret marker-test");
    let server = Server::start(vec![response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_synthetic_quota_usage(&ctx, GetSyntheticQuotaUsageInput)
        .await
        .unwrap();
    let json = serde_json::to_value(output).unwrap();
    assert!(
        !json.to_string().contains("marker-test"),
        "Usage.Descriptions contains a credential marker"
    );
    assert!(
        json.to_string().contains("[redacted]"),
        "Usage.Descriptions missing redaction"
    );
}

#[tokio::test]
async fn sdk_masks_serialized_channel_and_keeps_typed_access() {
    use greennode_sdk::monitor::GetChannelInput;
    let body = include_str!("../../fixtures/monitor/remaining_channels.json");
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![response("200 OK", body)]);
    let output = client(&server)
        .get_channel(&ctx, GetChannelInput::new("channel-1"))
        .await
        .unwrap();
    assert!(output.channel.address.starts_with("https://"));
    assert!(
        !output.channel.headers[0].value.is_empty()
            && output.channel.headers[0].value != "<redacted>"
    );
    let json = serde_json::to_value(output).unwrap();
    assert!(
        json["Channel"]["Address"] == "https://example.test/<redacted>",
        "Channel.Address"
    );
    assert!(
        json["Channel"]["Headers"][0]["Value"] == "<redacted>",
        "Channel.Headers.Value"
    );
}

#[tokio::test]
async fn channel_lookup_accepts_output_only_id_with_period() {
    use greennode_sdk::monitor::GetChannelInput;
    let body = include_str!("../../fixtures/monitor/remaining_channels.json")
        .replace("channel-1", "channel.1");
    let server = Server::start(vec![response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_channel(&ctx, GetChannelInput::new("channel.1"))
        .await
        .unwrap();
    assert!(output.channel.id == "channel.1", "Channel.ID");
}

#[tokio::test]
async fn check_alarm_rejects_underscore_in_response_location_id() {
    use greennode_sdk::monitor::GetCheckAlarmInput;
    let definition = DEFINITION.replace("loc-1", "loc_1");
    let server = Server::start(vec![
        response("200 OK", SNAPSHOT),
        response("200 OK", &definition),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .get_check_alarm(&ctx, GetCheckAlarmInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn history_rejects_underscore_in_transition_id() {
    let history = HISTORY.replace("transition-1", "transition_1");
    let server = Server::start(vec![
        response("200 OK", SNAPSHOT),
        response("200 OK", DEFINITION),
        response("200 OK", &history),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_check_alarm_history(&ctx, history_input())
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn log_quote_decodes_all_prices_before_checking_for_missing_price() {
    use greennode_sdk::monitor::CreateLogProjectInput;
    let classes = include_str!("../../fixtures/monitor/remaining_log_classes.json");
    let server = Server::start(vec![
        response("200 OK", classes),
        response("200 OK", r#"{"originalPrice":"bad"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .quote_create_log_project(&ctx, CreateLogProjectInput::new("Logs"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), None);
    assert_eq!(
        api.message(),
        "monitor.QuoteCreateLogProject: request failed: response failed to decode"
    );
}

#[tokio::test]
async fn log_quote_quantity_overflow_refuses_before_price_post() {
    use greennode_sdk::monitor::CreateLogProjectInput;
    let classes = include_str!("../../fixtures/monitor/remaining_log_classes.json");
    let server = Server::start(vec![response("200 OK", classes)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.gb_per_day = i64::MAX;
    let failure = client(&server)
        .quote_create_log_project(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.QuoteCreateLogProject GBPerDay and RetentionDays produce an overflowing quantity"
        )
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn null_alarm_list_reports_incomplete_search() {
    use greennode_sdk::monitor::ListAlarmsInput;
    let server = Server::start(vec![response("200 OK", "null")]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_alarms(&ctx, ListAlarmsInput::new("Log"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!(api.status(), Some(200));
    assert_eq!(api.code(), "InvalidResponse");
    assert_eq!(api.message(), "name search was incomplete or ambiguous");
}

#[tokio::test]
async fn alarm_filter_redacts_encoded_identifier_and_keeps_unbounded_number() {
    use greennode_sdk::monitor::GetAlarmInput;
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"data":{"id":"alarm-1","type":"log","alarmLog":{"filter":{"nested":{"id":"pre6a6b6cpost"},"value":1e400}}}}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let output = client_with_token(&server, "jkl")
        .get_alarm(&ctx, GetAlarmInput::new("alarm-1"))
        .await
        .expect("safe alarm filter");
    let raw = output.alarm.log.unwrap().filter.0.unwrap();
    assert!(
        raw.get() == r#"{"nested":{"id":"<redacted>"},"value":1e400}"#,
        "Log.Filter"
    );
}

#[tokio::test]
async fn alarm_page_refuses_when_small_filters_exhaust_shared_budget() {
    use greennode_sdk::monitor::ListAlarmsInput;
    let bearer = format!("{}Zaaaaaaaa", "a".repeat(254));
    let near = "a".repeat(155);
    let first = format!(r#"{{"id":"alarm-1","alarmLog":{{"filter":"{bearer}"}}}}"#);
    let row = format!(r#"{{"id":"alarm-2","alarmLog":{{"filter":"{near}{bearer}"}}}}"#);
    for (others, should_pass) in [(0, true), (12, false)] {
        let rows = std::iter::once(first.as_str())
            .chain(std::iter::repeat_n(row.as_str(), others))
            .collect::<Vec<_>>()
            .join(",");
        let body = format!(
            r#"{{"lstData":[{rows}],"page":1,"pageSize":20,"totalPage":1,"totalItem":{}}}"#,
            others + 1
        );
        let server = Server::start(vec![response("200 OK", &body)]);
        let (ctx, _) = RequestContext::new();
        let output = client_with_token(&server, &bearer)
            .list_alarms(&ctx, ListAlarmsInput::new("Log"))
            .await;
        assert!(
            output.is_ok() == should_pass,
            "ListAlarms budget result for {others} additional rows"
        );
    }
}

#[tokio::test]
async fn notification_packages_keep_opaque_package_ids() {
    use greennode_sdk::monitor::ListNotificationPackagesInput;
    let body = include_str!("../../fixtures/monitor/notification_quote_packages.json")
        .replace("emailfree", "opaque/package.1");
    let server = Server::start(vec![response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .list_notification_packages(&ctx, ListNotificationPackagesInput::new("Email"))
        .await
        .unwrap();
    assert!(output.items[0].id == "opaque/package.1", "Items[0].ID");
}

#[tokio::test]
async fn history_applies_credential_markers_to_transition_ids() {
    let history = HISTORY.replace("transition-1", "client-secret-transition");
    let server = Server::start(vec![
        response("200 OK", SNAPSHOT),
        response("200 OK", DEFINITION),
        response("200 OK", &history),
    ]);
    let (ctx, _) = RequestContext::new();
    let out = client(&server)
        .list_check_alarm_history(&ctx, history_input())
        .await
        .unwrap();
    assert!(out.items[0].id == "[redacted]", "Items[0].ID");
}

#[tokio::test]
async fn history_refuses_marker_in_provider_reference_before_followup() {
    let snapshot = SNAPSHOT.replace("alarm-1", "client-secret-alarm");
    let server = Server::start(vec![
        response("200 OK", &snapshot),
        response("200 OK", DEFINITION),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .list_check_alarm_history(&ctx, history_input())
        .await;
    assert!(result.is_err(), "marked reference");
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn usage_drops_reflected_original_description_key_before_marker_replacement() {
    use greennode_sdk::monitor::GetSyntheticQuotaUsageInput;
    let body = include_str!("../../fixtures/monitor/remaining_synthetic_usage.json")
        .replace("\"api\": {", "\"client-secret-canary-key\": {");
    let server = Server::start(vec![response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let output = client_with_token(&server, "canary-key")
        .get_synthetic_quota_usage(&ctx, GetSyntheticQuotaUsageInput)
        .await
        .unwrap();
    assert!(output.usage.descriptions.is_empty(), "Usage.Descriptions");
}

#[tokio::test]
async fn log_quote_sends_opaque_retention_package_id() {
    use greennode_sdk::monitor::CreateLogProjectInput;
    let classes = include_str!("../../fixtures/monitor/remaining_log_classes.json")
        .replace("retention-1", "retention.1");
    let server = Server::start(vec![
        response("200 OK", &classes),
        response("200 OK", r#"{"optimumPrice":1}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .quote_create_log_project(&ctx, CreateLogProjectInput::new("Logs"))
        .await;
    assert!(result.is_ok(), "QuoteCreateLogProject");
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[1]).unwrap();
    assert!(body["packageId"] == "retention.1", "packageId");
}

#[tokio::test]
async fn inventory_lists_share_projection_budget_across_rows() {
    use greennode_sdk::monitor::{ListChannelsInput, ListChecksInput, ListLogProjectsInput};
    let bearer = format!("{}Zaaaaaaaa", "a".repeat(254));
    let row = |name: &str| serde_json::json!({"id": "item-1", "name": name});
    let mut rows = vec![row(&bearer)];
    rows.extend(std::iter::repeat_n(
        row(&format!("{}{bearer}", "a".repeat(155))),
        12,
    ));
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![response(
        "200 OK",
        &serde_json::to_string(&rows).unwrap(),
    )]);
    assert!(
        client_with_token(&server, &bearer)
            .list_checks(&ctx, ListChecksInput)
            .await
            .is_err(),
        "ListChecks"
    );
    let channels =
        serde_json::json!({"lstData": rows, "page": 1, "pageSize":20,"totalPage":1,"totalItem":13});
    let server = Server::start(vec![response("200 OK", &channels.to_string())]);
    assert!(
        client_with_token(&server, &bearer)
            .list_channels(&ctx, ListChannelsInput::default())
            .await
            .is_err(),
        "ListChannels"
    );
    let projects = serde_json::json!({"content": rows, "currentPage":0,"pageSize":20,"totalPages":1,"totalElements":13});
    let server = Server::start(vec![response("200 OK", &projects.to_string())]);
    assert!(
        client_with_token(&server, &bearer)
            .list_log_projects(&ctx, ListLogProjectsInput::default())
            .await
            .is_err(),
        "ListLogProjects"
    );
}

#[tokio::test]
async fn log_quote_credits_a_clean_large_description_before_the_first_request() {
    use greennode_sdk::monitor::CreateLogProjectInput;
    let classes = include_str!("../../fixtures/monitor/remaining_log_classes.json");
    let server = Server::start(vec![
        response("200 OK", classes),
        response("200 OK", r#"{"optimumPrice":1}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.description = "d".repeat(64 << 10);
    let result = client(&server).quote_create_log_project(&ctx, input).await;
    assert!(result.is_ok(), "64 KiB description");
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn get_check_keeps_marker_named_header_and_accepts_grammar_valid_caller_id() {
    use greennode_sdk::monitor::GetCheckInput;
    let body = include_str!("../../fixtures/monitor/remaining_check.json")
        .replace("chk-1", "client-secret-demo")
        .replace("X-Value", "X-Client-Secret");
    let server = Server::start(vec![response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .get_check(&ctx, GetCheckInput::new("client-secret-demo"))
        .await
        .expect("valid caller ID");
    let output = serde_json::to_value(result).unwrap();
    assert!(output["Check"]["ID"] == "client-secret-demo", "Check.ID");
    assert!(
        output["Check"]["Config"]["Request"]["Headers"]["X-Client-Secret"] == "one",
        "Check.Config.Request.Headers"
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn log_quote_sends_retention_package_with_marker_when_go_leaves_it_opaque() {
    use greennode_sdk::monitor::CreateLogProjectInput;
    let classes = include_str!("../../fixtures/monitor/remaining_log_classes.json")
        .replace("retention-1", "client-secret-retention");
    let server = Server::start(vec![
        response("200 OK", &classes),
        response("200 OK", r#"{"optimumPrice":1}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .quote_create_log_project(&ctx, CreateLogProjectInput::new("Logs"))
        .await;
    assert!(result.is_ok(), "opaque retention package");
    assert_eq!(server.requests(), 2);
    let body: serde_json::Value = serde_json::from_slice(&server.bodies()[1]).unwrap();
    assert!(body["packageId"] == "client-secret-retention", "packageId");
}
