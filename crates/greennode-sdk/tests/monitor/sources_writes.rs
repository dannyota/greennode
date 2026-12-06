#[path = "sources_writes/classified.rs"]
mod classified;

use greennode_sdk::monitor::{
    CreateCheckInput, CreateLogAlarmInput, DeleteChannelInput, DeleteCheckInput,
    DeleteLogAlarmInput, DeleteLogProjectInput, PauseCheckInput, ResumeCheckInput,
    SendChannelOtpInput, UpdateCheckInput, UpdateLogAlarmInput,
};
use greennode_sdk::testing::flow_check_scope;
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};
use serde_json::json;

use super::sources::{LATE, rotating, with_extra};
use super::{Response, Server, response};

const CHECK: &str = include_str!("../fixtures/monitor/remaining_check.json");
const ALARM: &str = include_str!("../fixtures/monitor/log_alarm_guard.json");
const PROJECT: &str = include_str!("../fixtures/monitor/remaining_log_project.json");
const EMPTY_ALARM_PAGE: &str =
    r#"{"lstData":[],"page":1,"pageSize":10000,"totalItem":0,"totalPage":0}"#;

fn alarm_page(page: usize, total: usize, id: &str, name: &str, extra: &str) -> Response {
    response(
        "200 OK",
        &json!({
            "lstData": [{"id": id, "name": name}],
            "page": page,
            "pageSize": 1,
            "totalItem": total,
            "totalPage": total,
            "ignored_fixture_field": extra,
        })
        .to_string(),
    )
}

#[tokio::test]
async fn update_check_rechecks_preflight_and_empty_ack_sources() {
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![
        response("200 OK", &with_extra(CHECK, LATE)),
        response("200 OK", CHECK),
    ]);
    let mut input = UpdateCheckInput::new("chk-1");
    input.name = Some("Changed".into());
    let failure = flow_check_scope(
        "update_check_preflight_source",
        None,
        rotating(&server, 1, LATE).update_check(&ctx, input.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let after = CHECK.replace("\"Probe\"", "\"Changed\"");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", &json!({"name": LATE}).to_string()),
        response("200 OK", &after),
    ]);
    let failure = flow_check_scope(
        "update_check_empty_ack_source",
        None,
        rotating(&server, 2, LATE).update_check(&ctx, input),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn toggle_check_rechecks_preflight_and_poll_continuation_sources() {
    let (ctx, _) = RequestContext::new();
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    for pause in [true, false] {
        let initial = if pause { CHECK } else { &disabled };
        let target = if pause { &disabled } else { CHECK };

        let server = Server::start(vec![
            response("200 OK", &with_extra(initial, LATE)),
            response("200 OK", ""),
            response("200 OK", target),
        ]);
        let client = rotating(&server, 1, LATE);
        let dispatch = if pause {
            flow_check_scope(
                "pause_check_preflight_source",
                None,
                client.pause_check(&ctx, PauseCheckInput::new("chk-1")),
            )
            .await
            .unwrap_err()
            .write_dispatch()
        } else {
            flow_check_scope(
                "resume_check_preflight_source",
                None,
                client.resume_check(&ctx, ResumeCheckInput::new("chk-1")),
            )
            .await
            .unwrap_err()
            .write_dispatch()
        };
        assert_eq!(dispatch, WriteDispatch::NotSent);
        assert_eq!(server.requests(), 1);

        let server = Server::start(vec![
            response("200 OK", initial),
            response("200 OK", ""),
            response("200 OK", &with_extra(initial, LATE)),
            response("200 OK", target),
        ]);
        let client = rotating(&server, 3, LATE);
        let dispatch = if pause {
            flow_check_scope(
                "pause_check_poll_continuation_source",
                None,
                client.pause_check(&ctx, PauseCheckInput::new("chk-1")),
            )
            .await
            .unwrap_err()
            .write_dispatch()
        } else {
            flow_check_scope(
                "resume_check_poll_continuation_source",
                None,
                client.resume_check(&ctx, ResumeCheckInput::new("chk-1")),
            )
            .await
            .unwrap_err()
            .write_dispatch()
        };
        assert_eq!(dispatch, WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn create_log_alarm_rechecks_name_pages_project_and_settlement_sources() {
    let (ctx, _) = RequestContext::new();
    let mut no_wait = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    no_wait.no_wait = true;

    let server = Server::start(vec![
        alarm_page(1, 2, "other-1", "Other one", LATE),
        alarm_page(2, 2, "other-2", "Other two", "ordinary"),
    ]);
    let failure = flow_check_scope(
        "create_log_alarm_page_continuation",
        None,
        rotating(&server, 1, LATE).create_log_alarm(&ctx, no_wait.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![
        response("200 OK", &with_extra(EMPTY_ALARM_PAGE, LATE)),
        response("200 OK", PROJECT),
        response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
    ]);
    let failure = flow_check_scope(
        "create_log_alarm_name_page_gates_project",
        None,
        rotating(&server, 1, LATE).create_log_alarm(&ctx, no_wait.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    for (page_dirty, project_dirty) in [(true, false), (false, true)] {
        let page = with_extra(EMPTY_ALARM_PAGE, if page_dirty { LATE } else { "ordinary" });
        let project = with_extra(PROJECT, if project_dirty { LATE } else { "ordinary" });
        let server = Server::start(vec![
            response("200 OK", &page),
            response("200 OK", &project),
            response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
        ]);
        let failure = flow_check_scope(
            "create_log_alarm_write_sources",
            None,
            rotating(&server, 2, LATE).create_log_alarm(&ctx, no_wait.clone()),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 2);
    }

    let wait_input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    let server = Server::start(vec![
        response("200 OK", EMPTY_ALARM_PAGE),
        response("200 OK", PROJECT),
        response(
            "201 Created",
            &json!({"ignored_fixture_field": LATE}).to_string(),
        ),
        response("200 OK", EMPTY_ALARM_PAGE),
    ]);
    let failure = flow_check_scope(
        "create_log_alarm_empty_ack_gates_name_poll",
        None,
        rotating(&server, 3, LATE).create_log_alarm(&ctx, wait_input.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);

    let pending = with_extra(&ALARM.replace("ACTIVE", "CREATING"), LATE);
    let server = Server::start(vec![
        response("200 OK", EMPTY_ALARM_PAGE),
        response("200 OK", PROJECT),
        response("201 Created", r#"{"data":{"id":"alarm-1"}}"#),
        response("200 OK", &pending),
        response("200 OK", ALARM),
    ]);
    let failure = flow_check_scope(
        "create_log_alarm_poll_continuation",
        None,
        rotating(&server, 4, LATE).create_log_alarm(&ctx, wait_input),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn update_log_alarm_rechecks_alarm_project_and_settlement_sources() {
    let (ctx, _) = RequestContext::new();
    let project_two = PROJECT.replace("project-1", "project-2");

    let mut with_project = UpdateLogAlarmInput::new("alarm-1");
    with_project.log_project_id = Some("project-2".into());
    with_project.no_wait = true;

    let server = Server::start(vec![
        response("200 OK", &with_extra(ALARM, LATE)),
        response("200 OK", &project_two),
        response("200 OK", ""),
    ]);
    let failure = flow_check_scope(
        "update_log_alarm_preflight_gates_project",
        None,
        rotating(&server, 1, LATE).update_log_alarm(&ctx, with_project.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("200 OK", &with_extra(&project_two, LATE)),
        response("200 OK", ""),
    ]);
    let failure = flow_check_scope(
        "update_log_alarm_project_source",
        None,
        rotating(&server, 2, LATE).update_log_alarm(&ctx, with_project),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 2);

    let mut desc = UpdateLogAlarmInput::new("alarm-1");
    desc.description = Some("Changed".into());
    desc.no_wait = true;
    let server = Server::start(vec![
        response("200 OK", &with_extra(ALARM, LATE)),
        response("200 OK", ""),
    ]);
    let failure = flow_check_scope(
        "update_log_alarm_preflight_source",
        None,
        rotating(&server, 1, LATE).update_log_alarm(&ctx, desc),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let mut wait = UpdateLogAlarmInput::new("alarm-1");
    wait.description = Some("Changed".into());
    let pending = with_extra(&ALARM.replace("ACTIVE", "CREATING"), LATE);
    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("200 OK", ""),
        response("200 OK", &pending),
        response("200 OK", ALARM),
    ]);
    let failure = flow_check_scope(
        "update_log_alarm_poll_continuation",
        None,
        rotating(&server, 3, LATE).update_log_alarm(&ctx, wait),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn truncated_log_alarm_delete_stops_before_inventory() {
    let server = Server::start(vec![
        response("200 OK", ALARM),
        Response::RawClose(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 9\r\n\r\n{}".to_vec(),
        ),
    ]);
    let failure = rotating(&server, usize::MAX, LATE)
        .delete_log_alarm(
            &RequestContext::new().0,
            DeleteLogAlarmInput::new("alarm-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert_eq!(failure.error().api_error().unwrap().code(), "");
}

#[tokio::test]
async fn delete_log_alarm_rechecks_preflight_fallback_and_absence_walk_sources() {
    let (ctx, _) = RequestContext::new();

    let server = Server::start(vec![
        response("200 OK", &with_extra(ALARM, LATE)),
        response("204 No Content", ""),
    ]);
    let failure = flow_check_scope(
        "delete_log_alarm_preflight_source",
        None,
        rotating(&server, 1, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    for status in ["400 Bad Request", "500 Internal Server Error"] {
        let server = Server::start(vec![
            response("200 OK", ALARM),
            response(status, &json!({"trace": LATE}).to_string()),
            response("200 OK", EMPTY_ALARM_PAGE),
        ]);
        let failure = flow_check_scope(
            "delete_log_alarm_fallback_trigger_source",
            None,
            rotating(&server, 2, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(!failure.error().has_identity(ErrorClass::NotFound));
        assert_eq!(server.requests(), 2);
    }

    let server = Server::start(vec![
        response("200 OK", ALARM),
        response(
            "400 Bad Request",
            &json!({"trace": "fixture-initial-monitor-bearer"}).to_string(),
        ),
        response("200 OK", EMPTY_ALARM_PAGE),
    ]);
    let failure = flow_check_scope(
        "delete_log_alarm_unclean_trigger_skips_fallback",
        None,
        rotating(&server, 99, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(server.requests(), 2);

    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("400 Bad Request", "{}"),
        response("200 OK", EMPTY_ALARM_PAGE),
    ]);
    let failure = flow_check_scope(
        "delete_log_alarm_clean_fallback_returns_not_found",
        None,
        rotating(&server, 99, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(server.requests(), 3);

    let server = Server::start(vec![
        response("200 OK", &with_extra(ALARM, LATE)),
        response("400 Bad Request", "{}"),
        response("200 OK", EMPTY_ALARM_PAGE),
    ]);
    let failure = flow_check_scope(
        "delete_log_alarm_preflight_in_fallback_absence",
        None,
        rotating(&server, 2, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(server.requests(), 2);

    let server = Server::start(vec![
        response("200 OK", ALARM),
        response("400 Bad Request", "{}"),
        alarm_page(1, 2, "other-1", "Other one", LATE),
        alarm_page(2, 2, "other-2", "Other two", "ordinary"),
    ]);
    let failure = flow_check_scope(
        "delete_log_alarm_absence_walk_continuation",
        None,
        rotating(&server, 3, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert!(!failure.error().has_identity(ErrorClass::NotFound));
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn delete_log_alarm_fallback_is_limited_to_bad_request_and_server_errors() {
    let (ctx, _) = RequestContext::new();
    for (status, fallback) in [
        ("400 Bad Request", true),
        ("403 Forbidden", false),
        ("599 Server Error", true),
    ] {
        let server = Server::start(vec![
            response("200 OK", ALARM),
            response(status, "{}"),
            response("200 OK", EMPTY_ALARM_PAGE),
        ]);
        let failure = flow_check_scope(
            "delete_log_alarm_fallback_status_scope",
            None,
            rotating(&server, 99, LATE).delete_log_alarm(&ctx, DeleteLogAlarmInput::new("alarm-1")),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.error().has_identity(ErrorClass::NotFound), fallback);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), if fallback { 3 } else { 2 });
    }
}

#[tokio::test]
async fn delete_log_project_rechecks_preflight_absence_purge_and_settlement_sources() {
    let (ctx, _) = RequestContext::new();
    let trashed = PROJECT.replace("ACTIVE", "TRASHED");

    let server = Server::start(vec![
        response("200 OK", &with_extra(PROJECT, LATE)),
        response("204 No Content", ""),
        response("200 OK", &trashed),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_preflight_source",
        None,
        rotating(&server, 1, LATE)
            .delete_log_project(&ctx, DeleteLogProjectInput::new("project-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let mut purge = DeleteLogProjectInput::new("project-1");
    purge.purge = true;
    let server = Server::start(vec![
        response("404 Not Found", &json!({"trace": LATE}).to_string()),
        response("204 No Content", ""),
        response("204 No Content", ""),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_preflight_absence_source",
        None,
        rotating(&server, 1, LATE).delete_log_project(&ctx, purge.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![
        response("200 OK", &with_extra(PROJECT, LATE)),
        response("204 No Content", ""),
        response("200 OK", &trashed),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_preflight_in_settlement",
        None,
        rotating(&server, 2, LATE)
            .delete_log_project(&ctx, DeleteLogProjectInput::new("project-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);

    let server = Server::start(vec![
        response("200 OK", PROJECT),
        response("204 No Content", ""),
        response("200 OK", &with_extra(PROJECT, LATE)),
        response("200 OK", &trashed),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_poll_continuation",
        None,
        rotating(&server, 3, LATE)
            .delete_log_project(&ctx, DeleteLogProjectInput::new("project-1")),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);

    let server = Server::start(vec![
        response("200 OK", PROJECT),
        response("204 No Content", ""),
        response("404 Not Found", &json!({"trace": LATE}).to_string()),
        response("200 OK", &trashed),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_purge_absence_in_settlement",
        None,
        rotating(&server, 3, LATE).delete_log_project(&ctx, purge.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);

    let server = Server::start(vec![
        response("200 OK", PROJECT),
        response("404 Not Found", &json!({"trace": LATE}).to_string()),
        response("204 No Content", ""),
        response("200 OK", &trashed),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_delete_absence_in_settlement",
        None,
        rotating(&server, 3, LATE).delete_log_project(&ctx, purge.clone()),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);

    purge.no_wait = true;
    let server = Server::start(vec![
        response("404 Not Found", &json!({"trace": LATE}).to_string()),
        response("204 No Content", ""),
    ]);
    let failure = flow_check_scope(
        "delete_log_project_delete_absence_gates_purge",
        None,
        rotating(&server, 1, LATE).delete_log_project(&ctx, purge),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn migrated_monitor_writes_pass_flow_check_on_clean_paths() {
    let (ctx, _) = RequestContext::new();

    let server = Server::start(vec![response("201 Created", CHECK)]);
    let create = CreateCheckInput::new("Probe", "https://example.test/", vec!["loc-1".into()]);
    flow_check_scope(
        "monitor_create_check_clean",
        None,
        rotating(&server, 99, LATE).create_check(&ctx, create),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![response("204 No Content", "")]);
    flow_check_scope(
        "monitor_delete_check_clean",
        None,
        rotating(&server, 99, LATE).delete_check(&ctx, DeleteCheckInput::new("chk-1")),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![response("200 OK", "")]);
    flow_check_scope(
        "monitor_delete_channel_clean",
        None,
        rotating(&server, 99, LATE).delete_channel(&ctx, DeleteChannelInput::new("channel-1")),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 1);

    let server = Server::start(vec![response(
        "200 OK",
        r#"{"ref":"ref-1","expiredAt":946684800000}"#,
    )]);
    flow_check_scope(
        "monitor_send_channel_otp_clean",
        None,
        rotating(&server, 99, LATE).send_channel_otp(
            &ctx,
            SendChannelOtpInput::new("Email", "example@example.test"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(server.requests(), 1);
}
