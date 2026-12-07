use super::*;

const DISABLED: &str = include_str!("../fixtures/cdn/webaccelerator-detail-disabled.json");
const ACTIVE: &str = include_str!("../fixtures/cdn/webaccelerator-detail.json");
const DEPLOYING: &str = include_str!("../fixtures/cdn/webaccelerator-detail-deploying.json");
const TOGGLED: &str = include_str!("../fixtures/cdn/write-toggle.json");

fn reply(body: &str) -> Response {
    response(body, "application/json")
}

#[tokio::test]
async fn confirmation_and_settlement_retry_clean_server_errors() {
    for confirmation in [true, false] {
        let error = || with_status("500 Internal Server Error", "", "application/json");
        let replies = if confirmation {
            vec![reply(DISABLED), reply(TOGGLED), error(), reply(ACTIVE)]
        } else {
            vec![
                reply(DISABLED),
                reply(TOGGLED),
                reply(DEPLOYING),
                error(),
                reply(ACTIVE),
            ]
        };
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new(MANAGEMENT))
            .with_cdn_api_key(Secret::new(CDN_KEY))
            .with_endpoint_overrides(EndpointOverrides {
                cdn: Some(format!("{}/vcdn-api/", server.origin)),
                ..Default::default()
            });
        let clock = greennode_sdk::testing::clock_advancing_on_sleep(
            greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
            std::time::Duration::from_secs(if confirmation { 2 } else { 10 }),
        );
        let options = greennode_sdk::testing::with_clock(options, std::sync::Arc::new(clock));
        let config = Config::new(with_product_loopback(Product::Cdn, options, &server)).unwrap();
        let mut input = EnableWebAcceleratorInput::new("cdn-1");
        input.no_wait = confirmation;
        let result = Client::new(&config)
            .enable_web_accelerator(&RequestContext::new().0, input)
            .await;
        assert!(result.is_ok());
        assert_eq!(server.requests(), if confirmation { 4 } else { 5 });
    }
}

#[tokio::test]
async fn update_refuses_case_variant_nested_action_before_write() {
    for body in [
        r#"{"success":true,"data":{"cdnId":"cdn-1","status":1,"defaultRuleAction":[{"ActionName":"cache","value":"on"}]}}"#,
        r#"{"success":true,"data":{"cdnId":"cdn-1","status":1,"upstreams":[{"CdnUpstreamId":1}]}}"#,
    ] {
        let server = Server::start(vec![reply(body)]);
        let mut input = UpdateWebAcceleratorInput::new("cdn-1");
        input.remove_rule_actions = vec!["cache".into()];
        let result = client(&server, Some(CDN_KEY))
            .update_web_accelerator(&RequestContext::new().0, input)
            .await;
        assert_eq!(
            result.unwrap_err().error().api_error().unwrap().code(),
            "InvalidResponse"
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn update_accepts_unknown_origin_fields() {
    let body = r#"{"success":true,"data":{"cdnId":"cdn-1","status":1,"defaultRuleAction":[],"upstreams":[{"cdnUpstreamId":"origin-1","UpstreamType":"httpOrigin","OriginValue":"x","UseSsl":true}]}}"#;
    let server = Server::start(vec![reply(body)]);
    let mut input = UpdateWebAcceleratorInput::new("cdn-1");
    input.remove_rule_actions = vec!["missing".into()];
    let result = client(&server, Some(CDN_KEY))
        .update_web_accelerator(&RequestContext::new().0, input)
        .await;
    assert!(result.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn analytics_accept_null_report_and_series_values() {
    let report =
        r#"{"success":true,"data":[{"data":{"1791504000000":null,"1791590400000":4}},null]}"#;
    let server = Server::start(vec![reply(report)]);
    let cdn = client(&server, Some(CDN_KEY));
    let ctx = RequestContext::new().0;
    let output = cdn
        .get_traffic_report(
            &ctx,
            GetTrafficReportInput::new(vec!["cdn.example.test".into()], "2025-01-01", "2025-01-03"),
        )
        .await
        .unwrap();
    let output = serde_json::to_value(output).unwrap();
    assert_eq!(output["Items"][0]["Points"][0]["Value"], 0.0);
    assert_eq!(output["Items"][0]["Points"][1]["Value"], 4.0);
    assert_eq!(output["Items"][1]["Points"], serde_json::json!([]));
}

#[tokio::test]
async fn analytics_accept_null_series_rows() {
    let series = r#"{"success":true,"data":{"1791504000000":null,"1791590400000":{"cached":null,"uncached":2}}}"#;
    let server = Server::start(vec![reply(series), reply(series)]);
    let cdn = client(&server, Some(CDN_KEY));
    let ctx = RequestContext::new().0;
    let traffic = cdn
        .get_traffic(&ctx, analytics_range("cdn.example.test"))
        .await
        .unwrap();
    let rate = cdn
        .get_request_rate(&ctx, analytics_range("cdn.example.test"))
        .await
        .unwrap();
    for output in [
        serde_json::to_value(traffic).unwrap(),
        serde_json::to_value(rate).unwrap(),
    ] {
        assert_eq!(output["Points"][0]["Cached"], 0.0);
        assert_eq!(output["Points"][0]["Uncached"], 0.0);
        assert_eq!(output["Points"][1]["Cached"], 0.0);
        assert_eq!(output["Points"][1]["Uncached"], 2.0);
    }
}
