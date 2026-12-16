use super::channel_writes::client;
use super::response;
use greennode_sdk::monitor::{CreateCheckInput, UpdateCheckInput};
use greennode_sdk::testing::Server;
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};

const CHECK: &str = include_str!("../fixtures/monitor/remaining_check.json");

#[tokio::test]
async fn check_writes_reject_reserved_map_keys_before_requests() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let api = client(&server);
    let mut create = CreateCheckInput::new("Probe", "https://example.test/", vec!["loc-1".into()]);
    create.headers.insert("!ordinary".into(), "value".into());
    create
        .headers
        .insert("$serde_json::private::RawValue".into(), "value".into());
    let failure = api.create_check(&ctx, create).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let mut update = UpdateCheckInput::new("chk-1");
    update.query = Some(
        [
            ("!ordinary".into(), "value".into()),
            ("$serde_json::private::RawValue".into(), "value".into()),
        ]
        .into_iter()
        .collect(),
    );
    let failure = api.update_check(&ctx, update).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
    let mut valid = CreateCheckInput::new("Probe", "https://example.test/", vec!["loc-1".into()]);
    valid
        .headers
        .insert("!ordinary".into(), "$serde_json::private::RawValue".into());
    assert!(api.create_check(&ctx, valid).await.is_ok());
}

#[tokio::test]
async fn reserved_body_key_preserves_text_and_collects_nested_credentials() {
    for body in [
        r#"{"$serde_json::private::RawValue":{"password":"fixture-probe-secret"}}"#,
        r#"{"ordinary":1,"$serde_json::private::RawValue":{"password":"fixture-probe-secret"}}"#,
        r#"{"nested":{"$serde_json::private::RawValue":{"password":"fixture-probe-secret"}}}"#,
    ] {
        let server = Server::start(vec![response("201 Created", CHECK)]);
        let mut input =
            CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
        input.body = body.into();
        let result = client(&server)
            .create_check(&RequestContext::new().0, input)
            .await;
        assert!(result.is_ok());
        let sent: serde_json::Value = serde_json::from_slice(&server.bodies()[0]).unwrap();
        assert!(sent["config"]["request"]["body"] == body);

        let reflected = CHECK.replace("Probe", "fixture-probe-secret");
        let server = Server::start(vec![response("201 Created", &reflected)]);
        let mut input =
            CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
        input.body = body.into();
        assert!(
            client(&server)
                .create_check(&RequestContext::new().0, input)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn update_preserves_reserved_and_malformed_header_text() {
    for header in [
        r#"[{"$serde_json::private::RawValue":null,"key":"X-Hook","value":"toy-hook"}]"#,
        "[broken",
    ] {
        let mut current: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/monitor/remaining_channels.json"))
                .unwrap();
        current["lstData"][0]["header"] = header.into();
        let current = current.to_string();
        let server = Server::start(vec![response("200 OK", &current), response("200 OK", "")]);
        let mut input = greennode_sdk::monitor::UpdateChannelInput::new("channel-1");
        input.name = Some("Changed".into());
        let output = client(&server)
            .update_channel(&RequestContext::new().0, input)
            .await
            .unwrap();
        assert!(output.channel.headers.is_empty());
        let body: serde_json::Value = serde_json::from_slice(&server.bodies()[1]).unwrap();
        assert!(body["header"] == header);
    }
}

#[tokio::test]
async fn channel_read_and_create_ack_use_malformed_header_fallback() {
    use greennode_sdk::monitor::{CreateChannelInput, GetChannelInput, ListChannelsInput};
    for header in [
        r#"[{"$serde_json::private::RawValue":null,"key":"X-Hook","value":"toy-hook"}]"#,
        "[broken",
    ] {
        let mut page: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/monitor/remaining_channels.json"))
                .unwrap();
        page["lstData"][0]["header"] = header.into();
        let page = page.to_string();
        let server = Server::start(vec![response("200 OK", &page), response("200 OK", &page)]);
        let client = client(&server);
        let ctx = RequestContext::new().0;
        assert!(
            client
                .list_channels(&ctx, ListChannelsInput::default())
                .await
                .unwrap()
                .items[0]
                .headers
                .is_empty()
        );
        assert!(
            client
                .get_channel(&ctx, GetChannelInput::new("channel-1"))
                .await
                .unwrap()
                .channel
                .headers
                .is_empty()
        );
        let ack = serde_json::json!({"id":"channel-new","name":"Alerts","address":"https://example.test/hook","header":header}).to_string();
        let server = Server::start(vec![response("200 OK", &ack)]);
        let output = super::channel_writes::client(&server)
            .create_channel(
                &ctx,
                CreateChannelInput::new("Alerts", "Webhook", "https://example.test/hook"),
            )
            .await
            .unwrap();
        assert!(output.channel.headers.is_empty());
    }
}

#[tokio::test]
async fn update_and_confirmation_keep_reserved_body_text() {
    let body =
        r#"{"nested":{"$serde_json::private::RawValue":{"password":"fixture-probe-secret"}}}"#;
    let mut before: serde_json::Value = serde_json::from_str(CHECK).unwrap();
    before["config"]["request"]["body"] = body.into();
    let mut after = before.clone();
    after["name"] = "Changed".into();
    let server = Server::start(vec![
        response("200 OK", &before.to_string()),
        response("200 OK", ""),
        response("200 OK", &after.to_string()),
    ]);
    let mut input = UpdateCheckInput::new("chk-1");
    input.name = Some("Changed".into());
    let output = client(&server)
        .update_check(&RequestContext::new().0, input)
        .await
        .unwrap();
    assert!(output.check.config.request.body == body);
    let sent: serde_json::Value = serde_json::from_slice(&server.bodies()[1]).unwrap();
    assert!(sent["config"]["request"]["body"] == body);
}
