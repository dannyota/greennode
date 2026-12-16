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

#[test]
fn reserved_header_key_uses_malformed_fallback() {
    for header in [
        r#"[{"$serde_json::private::RawValue":0,"key":"a","value":"b"}]"#,
        r#"[{"key":"a","$serde_json::private::RawValue":0,"value":"b"}]"#,
        r#"[{"$serde_json::private::RawValue":0,"key":"a","key":"b"}]"#,
        "[broken",
    ] {
        let input = serde_json::json!({"header": header}).to_string();
        let channel: Channel = serde_json::from_str(&input).unwrap();
        assert!(channel.headers.is_empty());
        assert!(channel.raw_header == header);
        assert!(super::decoded_headers(header).is_empty());
    }
    assert_eq!(
        super::decoded_headers(r#"[{"key":"a","value":"b"}]"#).len(),
        1
    );
}

#[test]
fn duplicate_header_keys_and_reserved_header_names() {
    let duplicate = serde_json::json!({"header": r#"[{"key":"a","key":"b"}]"#}).to_string();
    assert!(serde_json::from_str::<Channel>(&duplicate).is_err());
    assert!(super::decoded_headers(r#"[{"key":"a","key":"b"}]"#).is_empty());
    let header =
        r#"[{"key":"$serde_json::private::RawValue","value":"$serde_json::private::RawValue"}]"#;
    let decoded = super::decoded_headers(header);
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].key, "$serde_json::private::RawValue");
    assert!(decoded[0].value == "$serde_json::private::RawValue");
}

#[test]
fn header_depth_boundary_matches_master_validation() {
    for (depth, valid) in [(128, true), (129, false)] {
        let header = format!(
            r#"[{{"key":"name","value":"value","extra":{}null{}}}]"#,
            "[".repeat(depth - 2),
            "]".repeat(depth - 2)
        );
        assert!(serde_json::from_str::<&serde_json::value::RawValue>(&header).is_ok());
        assert_eq!(
            crate::wire::strict_json::validate(header.as_bytes(), &[], header.len()).is_ok(),
            valid
        );
        let input = serde_json::json!({"header": header}).to_string();
        let channel = serde_json::from_str::<Channel>(&input);
        assert_eq!(channel.is_ok(), valid);
        if valid {
            assert_eq!(channel.unwrap().headers.len(), 1);
            assert_eq!(super::decoded_headers(&header).len(), 1);
        } else {
            assert!(
                channel
                    .unwrap_err()
                    .to_string()
                    .starts_with("duplicate response field")
            );
            assert!(super::decoded_headers(&header).is_empty());
        }
    }
}

#[test]
fn reserved_header_key_at_depth_limit_uses_malformed_fallback() {
    let header = format!(
        r#"{}{{"$serde_json::private::RawValue":null}}{}"#,
        "[".repeat(127),
        "]".repeat(127)
    );
    let ordinary = header.replace("$serde_json::private::RawValue", "ordinary");
    assert!(crate::wire::strict_json::validate(ordinary.as_bytes(), &[], ordinary.len()).is_ok());
    let input = serde_json::json!({"header": header}).to_string();
    let channel: Channel = serde_json::from_str(&input).unwrap();
    assert!(channel.headers.is_empty());
    assert!(channel.raw_header == header);
    assert!(super::decoded_headers(&header).is_empty());
}
