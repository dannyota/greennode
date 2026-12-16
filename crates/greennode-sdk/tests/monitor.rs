#![cfg(feature = "test-support")]

#[path = "monitor/quota.rs"]
mod quota;

#[path = "monitor/notification.rs"]
mod notification;

#[path = "monitor/channel_writes.rs"]
mod channel_writes;

#[path = "monitor/check_writes.rs"]
mod check_writes;

#[path = "monitor/check_reserved.rs"]
mod check_reserved;

#[path = "monitor/log_alarm_writes.rs"]
mod log_alarm_writes;

#[path = "monitor/log_project_writes.rs"]
mod log_project_writes;

#[path = "monitor/quota_writes.rs"]
mod quota_writes;

#[path = "monitor/synthetic_writes.rs"]
mod synthetic_writes;

#[path = "monitor/next_reads.rs"]
mod next_reads;

#[path = "monitor/remaining.rs"]
mod remaining;

#[path = "monitor/timestamps.rs"]
mod timestamps;

#[path = "monitor/synthetic_quotes.rs"]
mod synthetic_quotes;

#[path = "monitor/sources.rs"]
mod sources;

#[path = "monitor/sources_orders.rs"]
mod sources_orders;

#[path = "monitor/sources_writes.rs"]
mod sources_writes;

use greennode_sdk::monitor::{
    Client, GetDashboardInput, ListCheckResponseTimesInput, ListDashboardsInput,
};
use greennode_sdk::testing::{Product, Response, Server, with_product_loopback};
use greennode_sdk::{
    Config, ConfigOptions, CredentialsProvider, Error, ErrorClass, RequestContext, Secret, Token,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const CHECK: &str =
    r#"{"id":"chk-1","subtype":"HTTP","history_alarm":"alarm-1","locations":["loc-1"]}"#;
const TIMES: &str = include_str!("fixtures/monitor/ListCheckResponseTimes.json");
const DASHBOARD: &str = include_str!("fixtures/monitor/get_dashboard_system.json");

fn response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn client(server: &Server) -> Client {
    client_with_token(server, "toy-monitor-token")
}

fn client_with_token(server: &Server, token: &str) -> Client {
    client_with_clock(server, token, greennode_sdk::testing::retry_clock())
}

fn client_with_clock(server: &Server, token: &str, clock: Arc<dyn greennode_sdk::Clock>) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(token));
    let options = greennode_sdk::testing::with_clock(options, clock);
    Client::new(&Config::new(with_product_loopback(Product::Monitor, options, server)).unwrap())
}

fn client_with_cdn_key(server: &Server, token: &str, key: &str) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new(token))
        .with_cdn_api_key(Secret::new(key));
    Client::new(&Config::new(with_product_loopback(Product::Monitor, options, server)).unwrap())
}

fn client_at(server: &Server, token: &str, now: time::OffsetDateTime) -> Client {
    client_with_clock(server, token, Arc::new(greennode_sdk::TestClock::new(now)))
}

fn target(head: &[u8]) -> url::Url {
    let target = std::str::from_utf8(head)
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    url::Url::parse(&format!("https://example.test{target}")).unwrap()
}

struct Refresh(AtomicBool);

impl CredentialsProvider for Refresh {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            Ok(Token::new(
                Secret::new(if self.0.load(Ordering::SeqCst) {
                    "abc"
                } else {
                    "toy-first"
                }),
                None,
            ))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async move {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test]
async fn statistics_does_not_send_refreshed_token_with_encoded_alarm() {
    let snapshot = CHECK.replace("alarm-1", "prefixYWJjsuffix");
    let server = Server::start(vec![
        response("200 OK", &snapshot),
        response("401 Unauthorized", ""),
        response("200 OK", "[]"),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_credentials_provider(Arc::new(Refresh(AtomicBool::new(false))));
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Monitor, options, &server)).unwrap(),
    );
    let (ctx, _) = RequestContext::new();
    assert!(
        client
            .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
            .await
            .is_err()
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn statistics_retry_hints_match_status() {
    for (status, retryable) in [
        ("500 Internal Server Error", false),
        ("503 Service Unavailable", true),
    ] {
        let mut responses = vec![response("200 OK", CHECK)];
        responses.extend((0..5).map(|_| response(status, "")));
        let server = Server::start(responses);
        let (ctx, _) = RequestContext::new();
        let failure = client(&server)
            .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
            .await
            .unwrap_err();
        assert_eq!(failure.error().api_error().unwrap().retryable(), retryable);
    }
}

#[tokio::test]
async fn monitor_rejects_unsafe_returned_identifiers_and_raw_reflections() {
    let page = include_str!("fixtures/monitor/list_dashboards_system.json");
    let cases = [
        (page.replace("dash-1", "dash_1"), "toy-token"),
        (page.replace("dash-1", "prefix-abc-suffix"), "abc"),
        (page.replace("Synthetic", "toy-token"), "toy-token"),
    ];
    for (body, token) in cases {
        let server = Server::start(vec![response("200 OK", &body)]);
        let (ctx, _) = RequestContext::new();
        let failure = client_with_token(&server, token)
            .list_dashboards(
                &ctx,
                ListDashboardsInput {
                    system: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
    }
    for snapshot in [
        CHECK.replace("loc-1", "loc_1"),
        CHECK.replace("alarm-1", "alarm_1"),
        CHECK.replace("alarm-1", "prefix-abc-suffix"),
    ] {
        let server = Server::start(vec![response("200 OK", &snapshot)]);
        let (ctx, _) = RequestContext::new();
        let failure = client_with_token(&server, "abc")
            .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
            .await
            .unwrap_err();
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "InvalidResponse"
        );
        assert_eq!(server.requests(), 1);
    }
    let server = Server::start(vec![response("200 OK", CHECK), response("200 OK", TIMES)]);
    let (ctx, _) = RequestContext::new();
    let mut input = ListCheckResponseTimesInput::new("chk-1");
    input.end = "2000-01-02T00:00:00Z".into();
    let failure = client_with_token(&server, "12.5")
        .list_check_response_times(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn dashboard_rejects_hex_encoded_credential_in_identifier() {
    let page =
        include_str!("fixtures/monitor/list_dashboards_system.json").replace("dash-1", "616263");
    let server = Server::start(vec![response("200 OK", &page)]);
    let (ctx, _) = RequestContext::new();
    let failure = client_with_token(&server, "abc")
        .list_dashboards(
            &ctx,
            ListDashboardsInput {
                system: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn response_times_limits_precede_bucket_validation() {
    let buckets = format!(
        "{},{{}}",
        vec![r#"{"key":"2000-01-01T00:00:00Z","value":"1"}"#; 100_000].join(",")
    );
    let body = format!(
        r#"[{{"name":"syntt.http.response_time","dimensions":{{"location_id":"loc-1"}},"statistics":[{buckets}]}}]"#
    );
    let server = Server::start(vec![response("200 OK", CHECK), response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "ResponseLimitExceeded"
    );
}

#[tokio::test]
async fn oversized_statistics_preserves_forbidden_status() {
    let body = "x".repeat((16 << 20) + 1);
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("403 Forbidden", &body),
    ]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().api_error().unwrap().code(), "Forbidden");
}

#[tokio::test]
async fn dashboard_reads_use_console_routes_and_omit_widgets() {
    let server = Server::start(vec![
        response(
            "200 OK",
            include_str!("fixtures/monitor/list_dashboards_system.json"),
        ),
        response(
            "200 OK",
            include_str!("fixtures/monitor/list_dashboards_custom_empty.json"),
        ),
        response("200 OK", DASHBOARD),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let page = client
        .list_dashboards(
            &ctx,
            ListDashboardsInput {
                system: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].id, "dash-1");
    assert!(
        client
            .list_dashboards(&ctx, ListDashboardsInput::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let detail = client
        .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
        .await
        .unwrap();
    let output = serde_json::to_value(detail).unwrap();
    assert_eq!(output["Dashboard"]["Name"], "Synthetic");
    assert!(output["Dashboard"].get("Widgets").is_none());
    let heads = server.heads();
    let list = target(&heads[0]);
    assert_eq!(list.path(), "/vmonitor-api/api/v1/dashboards");
    assert_eq!(
        list.query_pairs()
            .into_owned()
            .collect::<std::collections::BTreeMap<_, _>>(),
        [
            ("filter", "systemType:productVng"),
            ("page", "1"),
            ("searching-field", ""),
            ("searching-text", ""),
            ("size", "10")
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into()
    );
    assert_eq!(
        target(&heads[1])
            .query_pairs()
            .find(|(key, _)| key == "filter")
            .unwrap()
            .1,
        "system:false"
    );
    assert!(heads[2].starts_with(b"GET /vmonitor-api/api/v1/dashboards/dash-1 "));
}

#[tokio::test]
async fn dashboard_rejects_ambiguous_rows_and_withholds_service_errors() {
    let server = Server::start(vec![
        response("200 OK", r#"{"id":"dash-1","system":false,"System":true}"#),
        response("404 Not Found", r#"{"code":"summary","message":"echo"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let failure = client
        .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
    let failure = client
        .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::NotFound);
    let api = failure.error().api_error().unwrap();
    assert_eq!(
        (api.status(), api.code(), api.message()),
        (Some(404), "NotFound", "vMonitor response withheld")
    );
}

#[tokio::test]
async fn dashboard_refuses_a_configured_path_credential_before_sending() {
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    let client = client_with_token(&server, "toy-canary");
    let failure = client
        .get_dashboard(&ctx, GetDashboardInput::new("toy-canary"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn response_times_pin_the_check_location_and_millisecond_window() {
    let server = Server::start(vec![response("200 OK", CHECK), response("200 OK", TIMES)]);
    let (ctx, _) = RequestContext::new();
    let mut input = ListCheckResponseTimesInput::new("chk-1");
    input.start = "2000-01-01t00:00:00.0009z".into();
    input.end = "2000-01-02T00:00:00.0009Z".into();
    let output = client(&server)
        .list_check_response_times(&ctx, input)
        .await
        .unwrap();
    let json = serde_json::to_value(output).unwrap();
    assert_eq!(json["Items"][0]["Points"][0]["ValueMillis"], 12.5);
    assert_eq!(json["Start"], "2000-01-01T00:00:00Z");
    let heads = server.heads();
    assert!(heads[0].starts_with(b"GET /vmonitor-uptime-manager/v1/uptimes/chk-1 "));
    let metrics = target(&heads[1]);
    assert_eq!(metrics.path(), "/vmonitor-api/api/v1/statistics/synthetics");
    assert_eq!(
        metrics
            .query_pairs()
            .into_owned()
            .collect::<std::collections::BTreeMap<_, _>>(),
        [
            ("alarm", "alarm-1"),
            ("dimensions", "syntt_id:chk-1"),
            ("end_time", "946771200000"),
            ("group_by", "location_id"),
            ("name", "syntt.http.response_time"),
            ("start_time", "946684800000"),
            ("statistics", "avg")
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into()
    );
}

#[tokio::test]
async fn response_times_refuse_non_http_checks_before_requesting_statistics() {
    let snapshot = CHECK.replace("\"HTTP\"", "\"TCP\"");
    let server = Server::start(vec![response("200 OK", &snapshot)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn dashboard_redacts_reflected_booleans() {
    let server = Server::start(vec![response("200 OK", DASHBOARD)]);
    let (ctx, _) = RequestContext::new();
    let output = client_with_token(&server, "true")
        .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
        .await
        .unwrap();
    let json = serde_json::to_value(output).unwrap();
    assert_eq!(json["Dashboard"]["System"], "<redacted>");
    assert_eq!(json["Dashboard"]["Favorite"], "<redacted>");
}

#[tokio::test]
async fn response_times_reject_reflected_raw_numbers() {
    let body = TIMES.replace("12.5", "12.50");
    let server = Server::start(vec![response("200 OK", CHECK), response("200 OK", &body)]);
    let (ctx, _) = RequestContext::new();
    let mut input = ListCheckResponseTimesInput::new("chk-1");
    input.end = "2000-01-02T00:00:00Z".into();
    let failure = client_with_token(&server, "12.5")
        .list_check_response_times(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().unwrap().code(),
        "InvalidResponse"
    );
}

#[tokio::test]
async fn path_id_refusals_carry_go_messages_for_every_monitor_read() {
    use greennode_sdk::monitor::GetCheckAlarmInput;
    let (ctx, _) = RequestContext::new();
    let server = Server::start(vec![]);
    let client = client(&server);
    let pattern = |op: &str, field: &str| {
        format!("vngcloud: invalid input: {op} requires {field} to match ^[A-Za-z0-9-]+$")
    };
    let required =
        |op: &str, field: &str| format!("vngcloud: invalid input: {op} requires {field}");
    let text = |error: &Error| error.detail::<String>().cloned();

    let failure = client
        .get_check_alarm(&ctx, GetCheckAlarmInput::new("bad_id"))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(pattern("monitor.GetCheckAlarm", "CheckID"))
    );
    let failure = client
        .get_check_alarm(&ctx, GetCheckAlarmInput::new(""))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(required("monitor.GetCheckAlarm", "CheckID"))
    );
    let failure = client
        .list_check_response_times(&ctx, ListCheckResponseTimesInput::new("bad_id"))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(pattern("monitor.ListCheckResponseTimes", "CheckID"))
    );
    let failure = client
        .list_check_response_times(&ctx, ListCheckResponseTimesInput::new(""))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(required("monitor.ListCheckResponseTimes", "CheckID"))
    );
    let failure = client
        .get_dashboard(&ctx, GetDashboardInput::new("bad_id"))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(pattern("monitor.GetDashboard", "DashboardID"))
    );
    let failure = client
        .get_dashboard(&ctx, GetDashboardInput::new(""))
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some(pattern("monitor.GetDashboard", "DashboardID"))
    );
    let failure = client
        .list_dashboards(
            &ctx,
            ListDashboardsInput {
                size: 101,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        text(failure.error()),
        Some("vngcloud: invalid input: monitor.ListDashboards: invalid page or size".to_owned())
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn dashboard_body_failure_keeps_no_provider_message() {
    let server = Server::start(vec![Response::RawClose(
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n{}".to_vec(),
    )]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .get_dashboard(&ctx, GetDashboardInput::new("dash-1"))
        .await
        .unwrap_err();
    let api = failure.error().api_error().unwrap();
    assert_eq!((api.status(), api.code(), api.message()), (None, "", ""));
    assert_eq!(
        api.to_string(),
        "monitor.GetDashboard: request failed: network request failed"
    );
}
