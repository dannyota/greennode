use std::sync::atomic::AtomicUsize;

use greennode_sdk::WriteDispatch;
use greennode_sdk::monitor::{
    CreateLogProjectInput, CreateNotificationQuotaInput, GetChannelInput,
    ListCheckAlarmHistoryInput, RenewSyntheticQuotaInput, UpdateChannelInput,
};
use greennode_sdk::testing::{flow_check_scope, with_write_loopback};
use serde_json::{Value, json};

use super::*;

pub(super) const LATE: &str = "fixture-late-monitor-bearer";
const CHANNELS: &str = include_str!("../fixtures/monitor/remaining_channels.json");
const SNAPSHOT: &str = include_str!("../fixtures/monitor/check_alarm_snapshot.json");
const DEFINITION: &str = include_str!("../fixtures/monitor/check_alarm_definition.json");
const HISTORY: &str = include_str!("../fixtures/monitor/remaining_history.json");

struct Rotate {
    attempts: AtomicUsize,
    after: usize,
    late: &'static str,
}

impl CredentialsProvider for Rotate {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let value = if self.attempts.fetch_add(1, Ordering::SeqCst) >= self.after {
                self.late
            } else {
                "fixture-initial-monitor-bearer"
            };
            Ok(Token::new(Secret::new(value), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

pub(super) fn rotating(server: &Server, after: usize, late: &'static str) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(Rotate {
            attempts: AtomicUsize::new(0),
            after,
            late,
        }));
    let options =
        greennode_sdk::testing::with_clock(options, greennode_sdk::testing::retry_clock());
    Client::new(&Config::new(with_write_loopback(Product::Monitor, options, server)).unwrap())
}

pub(super) fn with_extra(body: &str, extra: &str) -> String {
    let mut value: Value = serde_json::from_str(body).unwrap();
    let object = if value.is_array() {
        &mut value[0]
    } else {
        &mut value
    };
    object["ignored_fixture_field"] = json!(extra);
    value.to_string()
}

fn channel_page(page: usize, total: usize, extra: &str) -> Response {
    response(
        "200 OK",
        &json!({"lstData":[{"id": format!("other-{page}")}],"page":page,
            "totalItem":total,"ignored_fixture_field":extra})
        .to_string(),
    )
}

#[tokio::test]
async fn channel_lookup_rechecks_earlier_page_before_continuing() {
    let (ctx, _) = RequestContext::new();
    for write in [false, true] {
        let server = Server::start(vec![
            channel_page(1, 3, LATE),
            channel_page(2, 3, "ordinary"),
            response("200 OK", CHANNELS),
            response("200 OK", ""),
        ]);
        let client = rotating(&server, 2, LATE);
        let failure = if write {
            let mut input = UpdateChannelInput::new("channel-1");
            input.name = Some("Changed".into());
            let failure = client.update_channel(&ctx, input).await.unwrap_err();
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
            failure.into_parts().0
        } else {
            client
                .get_channel(&ctx, GetChannelInput::new("channel-1"))
                .await
                .unwrap_err()
                .into_parts()
                .0
        };
        assert_eq!(server.requests(), 2);
        assert!(!failure.has_identity(ErrorClass::NotFound));
    }
}

#[tokio::test]
async fn channel_source_refusal_precedes_subordinate_otp_validation() {
    let email = CHANNELS.replace("Webhook", "Email");
    let server = Server::start(vec![
        response("200 OK", &with_extra(&email, LATE)),
        response("200 OK", r#"{"code":"fixture-operation-code"}"#),
        response("200 OK", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateChannelInput::new("channel-1");
    input.address = Some("new@example.test".into());
    input.otp_ref = "fixture-reference".into();
    input.otp = Secret::new("123456");
    let failure = rotating(&server, 1, LATE)
        .update_channel(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn public_channel_lookup_can_use_all_page_receipt_slots() {
    let server = Server::start(
        (1..1000)
            .map(|page| channel_page(page, 1000, ""))
            .chain([response("200 OK", CHANNELS)])
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let output = client(&server)
        .get_channel(&ctx, GetChannelInput::new("channel-1"))
        .await
        .unwrap();
    assert_eq!(output.channel.id, "channel-1");
    assert_eq!(server.requests(), 1000);
}

#[tokio::test]
async fn unfinished_channel_walk_at_page_limit_does_not_report_absence() {
    let server = Server::start(
        (1..=1000)
            .map(|page| channel_page(page, 1001, ""))
            .collect(),
    );
    let (ctx, _) = RequestContext::new();
    let result = client(&server)
        .get_channel(&ctx, GetChannelInput::new("channel-1"))
        .await;
    assert_eq!(server.requests(), 1000);
    assert!(
        !result
            .unwrap_err()
            .error()
            .has_identity(ErrorClass::NotFound)
    );
}

#[tokio::test]
async fn monitor_history_rechecks_snapshot_and_definition() {
    let (ctx, _) = RequestContext::new();
    for (snapshot, definition, after) in [(true, false, 1), (true, false, 2), (false, true, 2)] {
        let snapshot = with_extra(SNAPSHOT, if snapshot { LATE } else { "ordinary" });
        let definition = with_extra(DEFINITION, if definition { LATE } else { "ordinary" });
        let server = Server::start(vec![
            response("200 OK", &snapshot),
            response("200 OK", &definition),
            response("200 OK", HISTORY),
        ]);
        let mut input = ListCheckAlarmHistoryInput::new("chk-1");
        input.start = "2000-01-01T00:00:00Z".into();
        input.end = "2000-01-05T00:00:00Z".into();
        let client = rotating(&server, after, LATE);
        let result = flow_check_scope(
            "monitor_history_sources",
            &[],
            None,
            client.list_check_alarm_history(&ctx, input),
        )
        .await;
        assert_eq!(server.requests(), after);
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn response_times_rechecks_alarm_source() {
    let server = Server::start(vec![
        response("200 OK", &with_extra(CHECK, LATE)),
        response("200 OK", TIMES),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = rotating(&server, 1, LATE);
    let result = flow_check_scope(
        "monitor_statistics_sources",
        &[],
        None,
        client.list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1")),
    )
    .await;
    assert_eq!(server.requests(), 1);
    assert!(result.is_err());
}

#[tokio::test]
async fn monitor_quota_rechecks_source_before_detail_and_quote() {
    let fixtures = [
        include_str!("../fixtures/monitor/synthetic_quote_renewal.json"),
        include_str!("../fixtures/monitor/quota_quota_detail.json"),
        include_str!("../fixtures/monitor/quota_classes.json"),
        include_str!("../fixtures/monitor/quota_class_packages.json"),
        "[]",
        include_str!("../fixtures/monitor/quota_settings.json"),
        include_str!("../fixtures/monitor/synthetic_quote_price.json"),
    ];
    let (ctx, _) = RequestContext::new();
    for (source, after) in [
        (0, 1),
        (0, 6),
        (1, 2),
        (1, 6),
        (2, 3),
        (2, 6),
        (3, 6),
        (5, 6),
    ] {
        let server = Server::start(
            fixtures
                .iter()
                .enumerate()
                .map(|(index, fixture)| {
                    if index == source {
                        response("200 OK", &with_extra(fixture, LATE))
                    } else {
                        response("200 OK", fixture)
                    }
                })
                .collect(),
        );
        let client = rotating(&server, after, LATE);
        let result = client
            .quote_renew_synthetic_quota(
                &ctx,
                RenewSyntheticQuotaInput::new("2099-02-01T00:00:00Z"),
            )
            .await;
        assert_eq!(server.requests(), after, "source {source}");
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn notification_quote_rechecks_absence_and_package_sources() {
    let (ctx, _) = RequestContext::new();
    for (token, after) in [
        ("Not found email quota", 1),
        ("Not found email quota", 2),
        (LATE, 2),
    ] {
        let server = Server::start(vec![
            response(
                "404 Not Found",
                include_str!("../fixtures/monitor/notification_quote_absent.json"),
            ),
            response(
                "200 OK",
                &with_extra(
                    include_str!("../fixtures/monitor/notification_quote_packages.json"),
                    LATE,
                ),
            ),
            response(
                "200 OK",
                include_str!("../fixtures/monitor/notification_quote_paid.json"),
            ),
        ]);
        let result = rotating(&server, after, token)
            .quote_create_notification_quota(&ctx, CreateNotificationQuotaInput::new("Email"))
            .await;
        assert_eq!(server.requests(), after);
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn log_quote_rechecks_class_quantity_source() {
    let classes = with_extra(
        include_str!("../fixtures/monitor/remaining_log_classes.json"),
        LATE,
    );
    let server = Server::start(vec![
        response("200 OK", &classes),
        response(
            "200 OK",
            include_str!("../fixtures/monitor/remaining_log_quote.json"),
        ),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = rotating(&server, 1, LATE);
    let result = flow_check_scope(
        "monitor_log_quote_sources",
        &[],
        None,
        client.quote_create_log_project(&ctx, CreateLogProjectInput::new("Logs")),
    )
    .await;
    assert_eq!(server.requests(), 1);
    assert!(result.is_err());
}
