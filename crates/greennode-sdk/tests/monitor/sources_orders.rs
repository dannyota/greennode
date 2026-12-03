use greennode_sdk::monitor::{
    CreateLogAlarmInput, CreateLogProjectInput, CreateNotificationQuotaInput,
    CreateSyntheticQuotaInput,
};
use greennode_sdk::testing::flow_check_scope;
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};
use serde_json::json;

use super::sources::{LATE, rotating};
use super::{Response, Server, response};

const NOTIF_EMAIL: &str = include_str!("../fixtures/monitor/notification_quota_email.json");
const NOTIF_ABSENT: &str = include_str!("../fixtures/monitor/notification_quote_absent.json");
const NOTIF_PACKAGES: &str = include_str!("../fixtures/monitor/notification_quote_packages.json");

const SYNTH_ABSENT: &str = include_str!("../fixtures/monitor/synthetic_quote_absent.json");
const SYNTH_ACTIVE: &str = include_str!("../fixtures/monitor/synthetic_quote_renewal.json");
const SYNTH_DETAIL: &str = include_str!("../fixtures/monitor/quota_quota_detail.json");
const SYNTH_CLASSES: &str = include_str!("../fixtures/monitor/quota_classes.json");
const SYNTH_UNITS: &str = include_str!("../fixtures/monitor/quota_class_packages.json");
const SYNTH_SETTINGS: &str = include_str!("../fixtures/monitor/quota_settings.json");

const LOG_EMPTY: &str =
    r#"{"content":[],"currentPage":0,"pageSize":100,"totalPages":0,"totalElements":0}"#;
const LOG_CLASSES: &str = include_str!("../fixtures/monitor/remaining_log_classes.json");
const LOG_QUOTE: &str = include_str!("../fixtures/monitor/remaining_log_quote.json");
const LOG_ACTIVE: &str = r#"{"content":[{"id":"project-1","name":"Logs","status":"ACTIVE"}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}"#;
const ALARM_PAGE: &str = r#"{"lstData":[],"page":1,"pageSize":10000,"totalItem":0,"totalPage":0}"#;
const ALARM_PROJECT: &str = include_str!("../fixtures/monitor/remaining_log_project.json");
const ALARM_ACTIVE: &str = include_str!("../fixtures/monitor/log_alarm_guard.json");
const FREE: &str = r#"{"optimumPrice":0}"#;

fn synthetic_catalog() -> Vec<Response> {
    [SYNTH_CLASSES, SYNTH_UNITS, "[]", SYNTH_SETTINGS]
        .map(|body| response("200 OK", body))
        .into()
}

#[tokio::test]
async fn create_notification_quota_rechecks_order_ack_before_settlement() {
    let (ctx, _) = RequestContext::new();
    for ack in [
        json!({"orderId": "ord-1", "paymentUrl": "", "trace": LATE}).to_string(),
        json!({"orderId": "", "paymentUrl": "", "trace": LATE}).to_string(),
    ] {
        for no_wait in [false, true] {
            let server = Server::start(vec![
                response("404 Not Found", NOTIF_ABSENT),
                response("200 OK", NOTIF_PACKAGES),
                response("200 OK", FREE),
                response("404 Not Found", NOTIF_ABSENT),
                response("200 OK", &ack),
                response("200 OK", NOTIF_EMAIL),
            ]);
            let client = rotating(&server, 5, LATE);
            let mut input = CreateNotificationQuotaInput::new("Email");
            input.no_wait = no_wait;
            if no_wait {
                let accepted = flow_check_scope(
                    "notification_order_ack_accepted",
                    &[],
                    None,
                    client.create_notification_quota(&ctx, input.clone()),
                )
                .await
                .unwrap();
                assert!(accepted.quota.is_none());
                assert_eq!(server.requests(), 5);
            }
            let failure = flow_check_scope(
                "notification_order_ack_rechecked_before_poll",
                &[],
                None,
                client.create_notification_quota(&ctx, input),
            )
            .await
            .unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(failure.error().has_class(ErrorClass::NotSettled));
            assert_eq!(server.requests(), 5);
        }
    }
}

#[tokio::test]
async fn create_synthetic_quota_rechecks_order_ack_before_settlement() {
    let (ctx, _) = RequestContext::new();
    let created = SYNTH_ACTIVE.replace("2000-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
    for ack in [
        json!({"orderId": "synth-order", "paymentUrl": "", "trace": LATE}).to_string(),
        json!({"orderId": "", "paymentUrl": "", "trace": LATE}).to_string(),
        json!({"trace": LATE}).to_string(),
    ] {
        for no_wait in [false, true] {
            let mut replies = vec![response("404 Not Found", SYNTH_ABSENT)];
            replies.extend(synthetic_catalog());
            replies.push(response("200 OK", FREE));
            replies.extend(synthetic_catalog());
            replies.extend([
                response("404 Not Found", SYNTH_ABSENT),
                response("200 OK", &ack),
                response("200 OK", &created),
                response("200 OK", SYNTH_DETAIL),
            ]);
            let server = Server::start(replies);
            let client = rotating(&server, 12, LATE);
            let mut input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
            input.no_wait = no_wait;
            if no_wait {
                let accepted = flow_check_scope(
                    "synthetic_order_ack_accepted",
                    &[],
                    None,
                    client.create_synthetic_quota(&ctx, input.clone()),
                )
                .await
                .unwrap();
                assert_eq!(accepted.outcome.stage, "accepted");
                assert_eq!(server.requests(), 12);
            }
            let failure = flow_check_scope(
                "synthetic_order_ack_rechecked_before_poll",
                &[],
                None,
                client.create_synthetic_quota(&ctx, input),
            )
            .await
            .unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(failure.error().has_class(ErrorClass::NotSettled));
            assert_eq!(server.requests(), 12);
        }
    }
}

#[tokio::test]
async fn create_log_project_rechecks_empty_order_id_ack_before_settlement() {
    let (ctx, _) = RequestContext::new();
    for ack in [
        json!({"orderId": "", "trace": LATE}).to_string(),
        json!({"trace": LATE}).to_string(),
    ] {
        let server = Server::start(vec![
            response("200 OK", LOG_EMPTY),
            response("200 OK", LOG_CLASSES),
            response("200 OK", LOG_QUOTE),
            response("201 Created", &ack),
            response("200 OK", LOG_ACTIVE),
        ]);
        let mut input = CreateLogProjectInput::new("Logs");
        input.max_price = 5.0;
        let failure = flow_check_scope(
            "create_log_project_empty_order_id_ack_source",
            &[],
            None,
            rotating(&server, 4, LATE).create_log_project(&ctx, input),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 4);
    }
}

#[tokio::test]
async fn create_synthetic_quota_rechecks_null_order_ack_before_settlement() {
    let (ctx, _) = RequestContext::new();
    let created = SYNTH_ACTIVE.replace("2000-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
    for no_wait in [false, true] {
        let mut replies = vec![response("404 Not Found", SYNTH_ABSENT)];
        replies.extend(synthetic_catalog());
        replies.push(response("200 OK", FREE));
        replies.extend(synthetic_catalog());
        replies.extend([
            response("404 Not Found", SYNTH_ABSENT),
            response("200 OK", "null"),
            response("200 OK", &created),
            response("200 OK", SYNTH_DETAIL),
        ]);
        let server = Server::start(replies);
        let client = rotating(&server, 12, "null");
        let mut input = CreateSyntheticQuotaInput::new("class-1", "unit_1", 10);
        input.no_wait = no_wait;
        if no_wait {
            let accepted = flow_check_scope(
                "synthetic_null_order_ack_accepted",
                &[],
                None,
                client.create_synthetic_quota(&ctx, input.clone()),
            )
            .await
            .unwrap();
            assert_eq!(accepted.outcome.stage, "accepted");
            assert_eq!(server.requests(), 12);
        }
        let failure = flow_check_scope(
            "synthetic_null_order_ack_rechecked_before_poll",
            &[],
            None,
            client.create_synthetic_quota(&ctx, input),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert!(failure.error().has_class(ErrorClass::NotSettled));
        assert_eq!(server.requests(), 12);
    }
}

#[tokio::test]
async fn create_log_project_rechecks_null_order_ack_before_settlement() {
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![
        response("200 OK", LOG_EMPTY),
        response("200 OK", LOG_CLASSES),
        response("200 OK", LOG_QUOTE),
        response("201 Created", "null"),
        response("200 OK", LOG_ACTIVE),
    ]);
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    let failure = flow_check_scope(
        "create_log_project_null_order_ack_source",
        &[],
        None,
        rotating(&server, 4, "null").create_log_project(&ctx, input),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn create_log_alarm_rejects_non_json_ack_and_rechecks_null_ack() {
    let (ctx, _) = RequestContext::new();
    for bad in ["   ", "accepted", "{broken"] {
        let server = Server::start(vec![
            response("200 OK", ALARM_PAGE),
            response("200 OK", ALARM_PROJECT),
            response("201 Created", bad),
            response("200 OK", ALARM_ACTIVE),
        ]);
        let input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
        let failure = flow_check_scope(
            "create_log_alarm_rejects_non_json_ack",
            &[],
            None,
            rotating(&server, 99, LATE).create_log_alarm(&ctx, input),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), 3);
    }

    let server = Server::start(vec![
        response("200 OK", ALARM_PAGE),
        response("200 OK", ALARM_PROJECT),
        response("201 Created", "null"),
        response("200 OK", ALARM_ACTIVE),
    ]);
    let input = CreateLogAlarmInput::new("Read alarm", "project-1", 0.0);
    let failure = flow_check_scope(
        "create_log_alarm_null_ack_source",
        &[],
        None,
        rotating(&server, 3, "null").create_log_alarm(&ctx, input),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 3);
}
