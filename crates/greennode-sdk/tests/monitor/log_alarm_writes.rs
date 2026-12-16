use super::{channel_writes::client, response, target};
use greennode_sdk::monitor::{CreateLogAlarmInput, DeleteLogAlarmInput, UpdateLogAlarmInput};
use greennode_sdk::testing::Server;
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};

const PAGE: &str = r#"{"lstData":[],"page":1,"pageSize":10000,"totalItem":0,"totalPage":0}"#;
const PROJECT: &str = include_str!("../fixtures/monitor/remaining_log_project.json");
const ALARM: &str = include_str!("../fixtures/monitor/log_alarm_guard.json");

#[tokio::test]
async fn invalid_threshold_uses_baseline_diagnostic_before_requests() {
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    let input = CreateLogAlarmInput::new("Read alarm", "project-1", f64::NAN);
    let failure = client(&server)
        .create_log_alarm(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.CreateLogAlarm requires ThresholdValue a finite number"
        )
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn duplicate_log_alarm_uses_baseline_diagnostic() {
    let page = r#"{"lstData":[{"id":"alarm-1","name":"Read alarm"}],"page":1,"pageSize":10000,"totalItem":1,"totalPage":1}"#;
    let server = Server::start(vec![response("200 OK", page)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_log_alarm(
            &ctx,
            CreateLogAlarmInput::new("Read alarm", "project-1", 0.0),
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.CreateLogAlarm requires Name a name not already used by a log alarm"
        )
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn non_log_alarm_uses_baseline_diagnostic() {
    let metric = ALARM.replace("LOG", "METRIC");
    let server = Server::start(vec![response("200 OK", &metric)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some("vngcloud: invalid input: monitor.DeleteLogAlarm requires AlarmID a log alarm")
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn incomplete_log_alarm_guard_uses_baseline_diagnostics() {
    for (missing_detail, expected) in [
        (
            false,
            "vngcloud: invalid input: monitor.UpdateLogAlarm requires AlarmID an alarm whose read includes the fields needed for an update",
        ),
        (
            true,
            "vngcloud: invalid input: monitor.UpdateLogAlarm requires AlarmID an alarm whose read includes log alarm detail",
        ),
    ] {
        let mut alarm: serde_json::Value = serde_json::from_str(ALARM).unwrap();
        if missing_detail {
            alarm["data"]["alarmLog"] = serde_json::Value::Null;
        } else {
            alarm["data"]["alarmLog"]["logProjectName"] = "".into();
        }
        let server = Server::start(vec![response("200 OK", &alarm.to_string())]);
        let (ctx, _) = RequestContext::new();
        let mut input = UpdateLogAlarmInput::new("alarm-1");
        input.description = Some("Changed".into());
        let failure = client(&server)
            .update_log_alarm(&ctx, input)
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().detail::<String>().map(String::as_str),
            Some(expected)
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn guarded_log_alarm_lookup_passes_the_ordinary_receipt_limit() {
    let mut responses: Vec<_> = (1..=513)
        .map(|page| {
            response(
                "200 OK",
                &format!(r#"{{"lstData":[{{"id":"other-{page}","name":"Different"}}],"page":{page},"pageSize":10000,"totalItem":513,"totalPage":513}}"#),
            )
        })
        .collect();
    responses.extend([
        response("200 OK", PROJECT),
        response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
    ]);
    let server = Server::start(responses);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    input.no_wait = true;
    let result = client(&server).create_log_alarm(&ctx, input).await;
    assert_eq!(server.requests(), 515);
    assert!(result.is_ok_and(|out| out.alarm_id == "alarm-1"));
}

#[tokio::test]
async fn create_log_alarm_searches_exact_name_and_builds_console_defaults() {
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    input.no_wait = true;
    let output = client(&server).create_log_alarm(&ctx, input).await.unwrap();
    assert_eq!(output.alarm_id, "alarm-1");
    assert!(output.alarm.id.is_empty());
    let heads = server.heads();
    assert_eq!(target(&heads[0]).path(), "/vmonitor-api/api/v1/alarms/list");
    assert!(heads[2].starts_with(b"POST /vmonitor-api/api/v1/alarms/logs "));
    let bodies = server.bodies();
    let body: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
    assert!(body["thresholdValue"] == 0.0);
    assert!(body["reason"] == "query(*) >0");
    assert!(body["projectName"] == "Project");
    assert!(body["resendPeriod"] == 30);
    assert!(body["groupByField"].is_null());
}

#[tokio::test]
async fn update_log_alarm_preserves_the_opaque_search_query_and_resends_lowercase_condition() {
    let server = Server::start(vec![response("200 OK", ALARM), response("200 OK", "")]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    input.no_wait = true;
    let output = client(&server).update_log_alarm(&ctx, input).await.unwrap();
    assert!(output.alarm.id.is_empty());
    let bodies = server.bodies();
    let body: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert!(body["condition"] == "gt");
    assert!(body["logSearchQuery"] == "opaque-search");
    assert!(body["description"] == "Changed");
    assert!(body.get("resendEnabled").is_none());
    assert!(body["id"] == "log-1");
}

#[tokio::test]
async fn equivalent_caller_filters_refuse_canonical_byte_reflections() {
    use greennode_sdk::testing::{Product, with_write_loopback};
    use greennode_sdk::{
        Config, ConfigOptions, Secret,
        monitor::{AlarmFilter, Client},
    };

    for filter in [
        r#"{ "match" : "<sample>" }"#,
        r#"{"match":"\u003csample\u003e"}"#,
    ] {
        let server = Server::start(vec![
            response("200 OK", PAGE),
            response("200 OK", PROJECT),
            response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new(r#"match":"\u003csample"#));
        let client = Client::new(
            &Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap(),
        );
        let (ctx, _) = RequestContext::new();
        let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
        input.no_wait = true;
        input.query_string = "search".into();
        input.filter = AlarmFilter(Some(serde_json::from_str(filter).unwrap()));
        let Err(failure) = client.create_log_alarm(&ctx, input).await else {
            panic!("reflected filter was accepted");
        };
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 0);
    }
}

fn guard_with_opaque_filter() -> String {
    ALARM.replace(
        r#""condition": "error""#,
        r#""condition" : "<sample>\u0041""#,
    )
}

#[tokio::test]
async fn description_update_sends_the_prepared_guard_filter() {
    let alarm = guard_with_opaque_filter();
    let server = Server::start(vec![response("200 OK", &alarm), response("200 OK", "")]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    input.no_wait = true;
    assert!(
        client(&server).update_log_alarm(&ctx, input).await.is_ok(),
        "log alarm update failed"
    );
    assert_eq!(server.requests(), 2);
    let bodies = server.bodies();
    let wire = std::str::from_utf8(&bodies[1]).unwrap();
    assert!(
        wire.contains(r#""filter":{"condition":"\u003csample\u003e\u0041"}"#),
        "guard filter was not formatted as Go JSON"
    );
}

#[tokio::test]
async fn description_update_refuses_reflection_in_the_prepared_guard_filter() {
    use greennode_sdk::testing::{Product, with_write_loopback};
    use greennode_sdk::{Config, ConfigOptions, Secret, monitor::Client};

    let alarm = guard_with_opaque_filter();
    let server = Server::start(vec![response("200 OK", &alarm), response("200 OK", "")]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(r#"condition":"\u003csample"#));
    let client =
        Client::new(&Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap());
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    input.no_wait = true;
    let Err(failure) = client.update_log_alarm(&ctx, input).await else {
        panic!("prepared guard filter reflection was accepted")
    };
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_log_alarm_only_deletes_a_guarded_log_alarm() {
    let (ctx, _) = RequestContext::new();
    let metric = ALARM.replace("LOG", "METRIC");
    let server = Server::start(vec![response("200 OK", &metric)]);
    let failure = client(&server)
        .delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("204 No Content", ""),
    ]);
    client(&server)
        .delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1"))
        .await
        .unwrap();
    assert!(server.heads()[1].starts_with(b"DELETE /vmonitor-api/api/v1/alarms/logs/alarm-1 "));
}

#[tokio::test]
async fn name_search_never_writes_after_inconsistent_paging() {
    let inconsistent = PAGE.replace("\"totalPage\":0", "\"totalPage\":2");
    let server = Server::start(vec![response("200 OK", &inconsistent)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    input.no_wait = true;
    let failure = client(&server)
        .create_log_alarm(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn no_wait_alarm_create_tolerates_an_acknowledgement_without_identity_but_refuses_aliases() {
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    input.no_wait = true;
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response("201 Created", r#""accepted""#),
    ]);
    let result = client(&server)
        .create_log_alarm(&ctx, input.clone())
        .await
        .unwrap();
    assert!(result.alarm_id.is_empty());
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response("201 Created", r#"{"data":{"ID":"alarm-1"}}"#),
    ]);
    let error = client(&server)
        .create_log_alarm(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(error.error().api_error().unwrap().code(), "InvalidResponse");
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn a_failed_alarm_status_preserves_the_observed_result_and_dispatch() {
    let failed = ALARM.replace("ACTIVE", "ERROR");
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response("201 Created", r#"{"id":"alarm-1"}"#),
        response("200 OK", &failed),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_log_alarm(
            &ctx,
            CreateLogAlarmInput::new("Read alarm", "project-1", 0.0),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Failed);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    let output = failure.partial().unwrap();
    assert_eq!(output.alarm_id, "alarm-1");
    assert_eq!(output.alarm.status, "ERROR");
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn log_alarm_preserves_the_validated_raw_filter_object() {
    const FILTER: &str = r#"{"$serde_json::private::Number":"12"}"#;
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response("201 Created", "{}"),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    input.query_string = "search".into();
    input.filter = greennode_sdk::monitor::AlarmFilter(Some(
        serde_json::value::RawValue::from_string(FILTER.into()).unwrap(),
    ));
    input.no_wait = true;
    client(&server).create_log_alarm(&ctx, input).await.unwrap();
    let body: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
        serde_json::from_slice(&server.bodies()[2]).unwrap();
    assert!(body["filter"].get() == FILTER);
}

#[tokio::test]
async fn raw_log_search_query_is_excluded_from_debug() {
    let server = Server::start(vec![response("200 OK", ALARM)]);
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_alarm(&ctx, greennode_sdk::monitor::GetAlarmInput::new("alarm-1"))
        .await
        .unwrap();
    assert!(!format!("{output:?}").contains("raw_log_search_query"));
}

#[tokio::test]
async fn failed_alarm_settlement_withholds_a_retained_raw_query() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let mut pending: serde_json::Value = serde_json::from_str(ALARM).unwrap();
    pending["data"]["progressStatus"] = "CREATING".into();
    pending["data"]["alarmLog"]["logSearchQuery"] = "fixture-later-bearer".into();
    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("200 OK", ""),
        response("200 OK", &pending.to_string()),
        response("403 Forbidden", "{}"),
    ]);
    let source = std::sync::Arc::new(DispatchBearer::changing_at(3, "fixture-later-bearer"));
    let client = with_dispatch_bearer(&server, source);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    let failure = client.update_log_alarm(&ctx, input).await.unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn unfinished_credential_observation_withholds_alarm_partial() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let pending = ALARM.replace("ACTIVE", "CREATING");
    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("200 OK", ""),
        response("200 OK", &pending),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(3, "")),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    let failure = client.update_log_alarm(&ctx, input).await.unwrap_err();
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn later_bearer_revokes_the_alarm_acknowledgement_before_confirmation() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let server = Server::start(vec![
        response("200 OK", PAGE),
        response("200 OK", PROJECT),
        response(
            "201 Created",
            r#"{"data":{"id":"alarm-1"},"hint":"fixture-later-review"}"#,
        ),
        response("200 OK", ALARM),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(3, "fixture-later-review")),
    );
    let (ctx, _) = RequestContext::new();
    let input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    let failure = client.create_log_alarm(&ctx, input).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);
    assert!(failure.partial().is_none());
}

#[tokio::test]
async fn discarded_alarm_update_acknowledgement_refuses_reflected_bearer() {
    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("200 OK", r#"{"hint":"toy-management"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateLogAlarmInput::new("alarm-1");
    input.description = Some("Changed".into());
    input.no_wait = true;
    let failure = client(&server)
        .update_log_alarm(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn later_bearer_invalidates_an_earlier_name_search_page_before_duplicate_refusal() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let page = |number, id, name| {
        serde_json::json!({
            "lstData": [{"id": id, "name": name}],
            "page": number, "pageSize": 1, "totalItem": 2, "totalPage": 2,
        })
    };
    let mut first = page(1, "alarm-1", "Read alarm");
    first["hint"] = serde_json::json!("fixture-later-page");
    let second = page(2, "alarm-2", "Other alarm");
    let server = Server::start(vec![
        response("200 OK", &first.to_string()),
        response("200 OK", &second.to_string()),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(1, "fixture-later-page")),
    );
    let (ctx, _) = RequestContext::new();
    let input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    let failure = client.create_log_alarm(&ctx, input).await.unwrap_err();
    assert_eq!(
        failure.error().api_error().map(|api| api.code()),
        Some("InvalidResponse")
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn log_alarm_writes_reject_reserved_filter_key_before_requests() {
    use greennode_sdk::monitor::AlarmFilter;
    let server = Server::start(vec![]);
    let api = client(&server);
    let (ctx, _) = RequestContext::new();
    let filter = || {
        AlarmFilter(Some(
            serde_json::from_str(r#"{"ordinary":1,"$serde_json::private::RawValue":0}"#).unwrap(),
        ))
    };
    let mut create = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    create.query_string = "*".into();
    create.filter = filter();
    let failure = api.create_log_alarm(&ctx, create).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let mut update = UpdateLogAlarmInput::new("alarm-1");
    update.query_string = Some("*".into());
    update.filter = Some(filter());
    let failure = api.update_log_alarm(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"lstData":[{"id":"alarm-1","name":"Read alarm"}],"page":1,"pageSize":10000,"totalItem":1,"totalPage":1}"#,
    )]);
    let mut valid = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    valid.query_string = "*".into();
    valid.filter = AlarmFilter(Some(
        serde_json::from_str(r#"{"ordinary":"$serde_json::private::RawValue"}"#).unwrap(),
    ));
    let _ = client(&server).create_log_alarm(&ctx, valid).await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn reserved_inputs_precede_signin_and_discovery() {
    use greennode_sdk::monitor::{
        AlarmFilter, CreateCheckInput, CreateLogAlarmInput, UpdateCheckInput, UpdateLogAlarmInput,
    };
    use greennode_sdk::testing::Product;
    use greennode_sdk::testing::{
        with_product_loopback, with_service_account_loopback, with_write_loopback,
    };
    use greennode_sdk::{Config, ConfigOptions, Secret, ServiceAccountAuth};
    use greennode_sdk::{iam, pricing, storage};

    let server = Server::start(vec![]);
    let mut options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_service_account(ServiceAccountAuth::new(
            "toy-id".into(),
            Secret::new("toy-secret"),
        ));
    options = with_service_account_loopback(options, &server);
    for product in [
        Product::Iam,
        Product::Dashboard,
        Product::Monitor,
        Product::Storage,
    ] {
        options = with_write_loopback(product, options, &server);
    }
    for product in [Product::Portal, Product::Vserver] {
        options = with_product_loopback(product, options, &server);
    }
    let config = Config::new(options).unwrap();
    let (ctx, _) = RequestContext::new();
    let condition = serde_json::Value::Object(
        [
            ("!ordinary".into(), 1.into()),
            ("$serde_json::private::RawValue".into(), 0.into()),
        ]
        .into_iter()
        .collect(),
    );
    let mut statement = iam::Statement::default();
    statement.effect = "allow".into();
    statement.actions = vec!["iam:ListActions".into()];
    statement.resources = vec!["*".into()];
    statement.condition = Some([("equals".into(), condition.clone())].into_iter().collect());
    let iam = iam::Client::new(&config);
    let failure = iam
        .create_policy(
            &ctx,
            iam::CreatePolicyInput::new("reader", vec![statement.clone()]),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let mut update = iam::UpdatePolicyInput::new("policy");
    update.statements = Some(vec![statement]);
    let failure = iam.update_policy(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let monitor = greennode_sdk::monitor::Client::new(&config);
    let mut create = CreateCheckInput::new("check", "https://example.test", vec!["loc".into()]);
    create
        .headers
        .insert("$serde_json::private::RawValue".into(), "value".into());
    let failure = monitor.create_check(&ctx, create).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let mut update = UpdateCheckInput::new("check");
    update.query = Some(
        [("$serde_json::private::RawValue".into(), "value".into())]
            .into_iter()
            .collect(),
    );
    let failure = monitor.update_check(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let filter = || {
        AlarmFilter(Some(
            serde_json::from_str(r#"{"ordinary":0,"$serde_json::private::RawValue":1}"#).unwrap(),
        ))
    };
    let mut create = CreateLogAlarmInput::new("alarm", "project", 0.0);
    create.query_string = "*".into();
    create.filter = filter();
    let failure = monitor.create_log_alarm(&ctx, create).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let mut update = UpdateLogAlarmInput::new("alarm");
    update.query_string = Some("*".into());
    update.filter = Some(filter());
    let failure = monitor.update_log_alarm(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let mut quote = pricing::GetQuoteInput::new("snapshot");
    quote.resource_info = Some([("ignored".into(), condition)].into_iter().collect());
    let failure = pricing::Client::new(&config)
        .get_quote(&ctx, quote)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    let input = storage::PutBucketPolicyInput {
        bucket: "bucket".into(),
        project_id: "project".into(),
        policy: r#"{"ordinary":0,"$serde_json::private::RawValue":1}"#.into(),
        ..Default::default()
    };
    let failure = storage::Client::new(&config)
        .put_bucket_policy(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}
