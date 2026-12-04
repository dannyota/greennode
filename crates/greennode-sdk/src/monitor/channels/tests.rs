use super::{Channel, mask_address};

#[tokio::test]
async fn channel_lookup_receipt_byte_exhaustion_stops_the_walk() {
    use crate::monitor::{Client, GetChannelInput};
    use crate::testing::{Product, Response, Server, with_product_loopback};
    use crate::wire::product::{evidence::Evidence, exit, operation::RefusedGuard};
    use crate::{Config, ConfigOptions, ErrorClass, RequestContext, Secret};

    let page = |number, extra: &str| {
        let body = serde_json::json!({"lstData":[{"id":"other-id"}],"page":number,
            "totalItem":4,"extra":extra})
        .to_string()
        .into_bytes();
        Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body,
        }
    };
    let server = Server::start(vec![
        page(1, ""),
        page(2, &"a".repeat(4096)),
        page(3, ""),
        page(4, ""),
    ]);
    let config = Config::new(with_product_loopback(
        Product::Monitor,
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("fixture-channel-bearer")),
        &server,
    ))
    .unwrap();
    let (ctx, _) = RequestContext::new();
    exit::scope(async {
        let retained = Evidence::new();
        let held = retained
            .retain_test_receipt("test.channel-cap", &vec![b'a'; (64 << 20) - 4096])
            .unwrap();
        let failure = Client::new(&config)
            .get_channel(&ctx, GetChannelInput::new("target-id"))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2);
        assert!(failure.error().detail::<RefusedGuard>().is_some());
        assert!(!failure.error().has_identity(ErrorClass::NotFound));
        drop(held);
        drop(retained);
    })
    .await;
}

#[test]
fn masks_whole_webhook_with_ascii_controls_before_fragment() {
    for control in ['\t', '\n', '\u{7f}'] {
        for template in [
            "htt{}ps://example.test/path",
            "https://user{}@example.test/path",
            "https://exam{}ple.test/path",
            "https://example.test/control{}/path",
            "https://example.test/path?q={}value",
        ] {
            let address = template.replace("{}", &control.to_string());
            assert!(
                mask_address(&address).is_none(),
                "ASCII control U+{:04x}",
                control as u32
            );
        }
    }
}

#[test]
fn masks_whole_webhook_with_invalid_percent_escape_in_path() {
    assert!(super::mask_address("https://example.test/resource%2z").is_none());
}

#[test]
fn webhook_retains_explicit_host_and_default_port() {
    assert_eq!(
        mask_address("https://Example.test:443/private").as_deref(),
        Some("https://Example.test:443/<redacted>")
    );
}

#[test]
fn webhook_requires_explicit_authority() {
    assert_eq!(mask_address("https:example.test/private"), None);
    assert_eq!(
        mask_address("https://example.test:8443/private").as_deref(),
        Some("https://example.test:8443/<redacted>")
    );
}

#[test]
fn null_header_preserves_other_entries() {
    let raw =
        r#"{"header":"[{\"key\":\"a\",\"value\":\"x\"},null,{\"key\":\"b\",\"value\":\"y\"}]"}"#;
    let channel: Channel = serde_json::from_str(raw).unwrap();
    assert_eq!(channel.headers.len(), 3);
    assert_eq!(channel.headers[0].key, "a");
    assert_eq!(channel.headers[1].key, "");
    assert_eq!(channel.headers[2].key, "b");
}

#[test]
fn channel_header_alias_collision_is_rejected() {
    let duplicate = r#"{"header":"[{\"key\":\"a\",\"Key\":\"b\"}]"}"#;
    let valid = r#"{"header":"[{\"key\":\"a\",\"value\":\"b\"}]"}"#;
    assert!(serde_json::from_str::<Channel>(duplicate).is_err());
    assert!(serde_json::from_str::<Channel>(valid).is_ok());
}

#[test]
fn webhook_mask_rejects_ambiguous_authority() {
    assert_eq!(mask_address(r"https://example.test\secret/path"), None);
    assert_eq!(
        mask_address("https://example.test:8443/path"),
        Some("https://example.test:8443/<redacted>".to_owned())
    );
}
