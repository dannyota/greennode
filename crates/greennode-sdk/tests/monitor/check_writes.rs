use super::channel_writes::client;
use super::{response, target};
use greennode_sdk::monitor::{
    CreateCheckInput, DeleteCheckInput, PauseCheckInput, ResumeCheckInput, UpdateCheckInput,
    WriteError,
};
use greennode_sdk::testing::Server;
use greennode_sdk::{ErrorClass, RequestContext, WriteDispatch};

const CHECK: &str = include_str!("../fixtures/monitor/remaining_check.json");

#[tokio::test]
async fn check_create_uses_console_defaults_and_a_201_acknowledgement() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let input = CreateCheckInput::new("Probe", "https://example.test/", vec!["loc-1".into()]);
    let outcome = client(&server).create_check(&ctx, input).await.unwrap();
    assert_eq!(outcome.check.id, "chk-1");
    let bodies = server.bodies();
    let body: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert!(body["config"]["request"]["method"] == "GET");
    assert!(body["config"]["request"]["timeout"] == 10);
    assert!(body["config"]["request"]["verified_ssl"] == true);
    assert!(body["options"]["failed_locations"] == 1);
    assert!(body["notifications"]["In-alarm"] == serde_json::json!([]));
    assert!(body.get("status").is_none());
    assert!(server.heads()[0].starts_with(b"POST /vmonitor-uptime-manager/v1/uptimes "));
}

#[tokio::test]
async fn check_update_merges_the_guard_snapshot_and_reads_once_on_empty_ack() {
    let after = CHECK.replace("\"Probe\"", "\"Changed\"");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", ""),
        response("200 OK", &after),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = UpdateCheckInput::new("chk-1");
    input.name = Some("Changed".into());
    let output = client(&server).update_check(&ctx, input).await.unwrap();
    assert_eq!(output.check.name, "Changed");
    let bodies = server.bodies();
    let body: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert!(body["config"]["request"]["headers"]["X-Value"] == "one");
    assert!(body["notifications"]["In-alarm"][0] == "channel-1");
    assert!(body.get("status").is_none());
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn pause_confirms_after_a_503_and_keeps_a_preexisting_pause() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("503 Service Unavailable", "{}"),
        response("200 OK", &disabled),
        response("200 OK", &disabled),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let first = client
        .pause_check(&ctx, PauseCheckInput::new("chk-1"))
        .await
        .unwrap();
    assert!(first.changed);
    let second = client
        .pause_check(&ctx, PauseCheckInput::new("chk-1"))
        .await
        .unwrap();
    assert!(!second.changed);
    let heads = server.heads();
    assert_eq!(heads.len(), 4);
    assert!(heads[1].starts_with(b"PUT /vmonitor-uptime-manager/v1/uptimes/status/chk-1 "));
}

#[tokio::test]
async fn pause_confirmation_redirect_stops_before_the_next_poll() {
    use greennode_sdk::testing::{Product, Response, retry_clock, with_clock, with_write_loopback};
    use greennode_sdk::{Config, ConfigOptions, Secret};
    let server = Server::start(vec![
        response("200 OK", CHECK),
        response("200 OK", "{}"),
        Response::Http {
            status: "307 Temporary Redirect".into(),
            headers: vec![("Location".into(), "/other".into())],
            body: Vec::new(),
        },
        response("200 OK", &CHECK.replace("ENABLED", "DISABLED")),
    ]);
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-management"));
    let config = Config::new(with_write_loopback(
        Product::Monitor,
        with_clock(options, retry_clock()),
        &server,
    ))
    .unwrap();
    let result = greennode_sdk::monitor::Client::new(&config)
        .pause_check(&RequestContext::new().0, PauseCheckInput::new("chk-1"))
        .await;
    assert_eq!((server.requests(), result.is_ok()), (3, false));
    let failure = result.unwrap_err();
    assert_eq!(
        failure.error().detail::<WriteError>(),
        Some(&WriteError::StatusUnconfirmed)
    );
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
}

#[tokio::test]
async fn resume_keeps_a_definitive_refusal_and_rejects_unknown_state_without_sending() {
    let (ctx, _) = RequestContext::new();
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    let server = Server::start(vec![
        response("200 OK", &disabled),
        response("403 Forbidden", "{}"),
    ]);
    let error = client(&server)
        .resume_check(&ctx, ResumeCheckInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(error.error().class(), ErrorClass::PermissionDenied);
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 2);
    let unknown = CHECK.replace("ENABLED", "OTHER");
    let server = Server::start(vec![response("200 OK", &unknown)]);
    let error = client(&server)
        .resume_check(&ctx, ResumeCheckInput::new("chk-1"))
        .await
        .unwrap_err();
    assert_eq!(
        error.error().detail::<WriteError>(),
        Some(&WriteError::UnexpectedStatus)
    );
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn delete_check_uses_its_own_route_and_accepts_a_204() {
    let server = Server::start(vec![response("204 No Content", "")]);
    let (ctx, _) = RequestContext::new();
    client(&server)
        .delete_check(&ctx, DeleteCheckInput::new("chk-1"))
        .await
        .unwrap();
    let head = &server.heads()[0];
    assert!(head.starts_with(b"DELETE "));
    assert_eq!(
        target(head).path(),
        "/vmonitor-uptime-manager/v1/uptimes/chk-1"
    );
}

#[tokio::test]
async fn check_privacy_limit_is_enforced_before_post() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let mut input = greennode_sdk::monitor::CreateCheckInput::new(
        "Probe",
        "https://example.test",
        vec!["loc-1".into()],
    );
    input.headers = (0..256)
        .map(|index| {
            (
                format!("x-fixture-{index}"),
                format!("fixture-private-{index}"),
            )
        })
        .collect();
    let failure = client(&server).create_check(&ctx, input).await.unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn exhausted_check_query_scan_refuses_before_guard_read() {
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    let mut input = greennode_sdk::monitor::UpdateCheckInput::new("chk-1");
    input.url = Some(format!(
        "https://example.test/?{}{}",
        "key=repeated&".repeat(270),
        (0..257)
            .map(|index| format!("key=separate-{index}&"))
            .collect::<String>()
    ));
    let failure = client(&server).update_check(&ctx, input).await.unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::Api);
    assert!(failure.error().is_credential_exhaustion());
    assert!(failure.partial().is_none());
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(server.heads().is_empty());
}

#[tokio::test]
async fn exhausted_probe_json_depth_refuses_the_write() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let mut input = greennode_sdk::monitor::CreateCheckInput::new(
        "Probe",
        "https://example.test",
        vec!["loc-1".into()],
    );
    input.body = format!("{}null{}", "[".repeat(129), "]".repeat(129));
    let Err(failure) = client(&server).create_check(&ctx, input).await else {
        panic!("the exhausted scan allowed the check write");
    };
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(server.heads().is_empty());
}

#[tokio::test]
async fn repeats_do_not_consume_the_distinct_privacy_budget() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let input = greennode_sdk::monitor::CreateCheckInput::new(
        "Probe",
        format!("https://example.test/?{}", "key=repeated&".repeat(270)),
        vec!["loc-1".into()],
    );
    assert!(client(&server).create_check(&ctx, input).await.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn check_privacy_scans_the_first_json_value_before_trailing_data() {
    let reflected = CHECK.replace("Probe", "fixture-probe-secret");
    let server = Server::start(vec![response("201 Created", &reflected)]);
    let (ctx, _) = RequestContext::new();
    let mut input = greennode_sdk::monitor::CreateCheckInput::new(
        "Probe",
        "https://example.test",
        vec!["loc-1".into()],
    );
    input.body = r#"{"password":"fixture-probe-secret"} trailing text"#.into();
    let result = client(&server).create_check(&ctx, input).await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn go_unicode_credential_key_folding_screens_check_metadata() {
    let reflected = CHECK.replace("Probe", "fixture-probe-secret");
    let server = Server::start(vec![response("201 Created", &reflected)]);
    let (ctx, _) = RequestContext::new();
    let mut input = greennode_sdk::monitor::CreateCheckInput::new(
        "Probe",
        "https://example.test",
        vec!["loc-1".into()],
    );
    input
        .headers
        .insert("APİKEY".into(), "fixture-probe-secret".into());
    let result = client(&server).create_check(&ctx, input).await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn check_credential_key_folding_preserves_dots() {
    let reflected = CHECK.replace("Probe", "fixture-public-field");
    let server = Server::start(vec![response("201 Created", &reflected)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
    input
        .headers
        .insert("API.KEY".into(), "fixture-public-field".into());
    let result = client(&server).create_check(&ctx, input).await.unwrap();
    assert_eq!(result.check.name, "fixture-public-field");
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn name_only_check_update_sends_empty_objects_for_omitted_or_null_maps() {
    for maps in [None, Some(serde_json::Value::Null)] {
        let mut guard: serde_json::Value = serde_json::from_str(CHECK).unwrap();
        let request = guard["config"]["request"].as_object_mut().unwrap();
        for key in ["headers", "query"] {
            if let Some(value) = &maps {
                request.insert(key.into(), value.clone());
            } else {
                request.remove(key);
            }
        }
        let server = Server::start(vec![
            response("200 OK", &guard.to_string()),
            response("200 OK", CHECK),
        ]);
        let (ctx, _) = RequestContext::new();
        let mut input = UpdateCheckInput::new("chk-1");
        input.name = Some("New check name".into());
        client(&server).update_check(&ctx, input).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&server.bodies()[1]).unwrap();
        assert!(body["config"]["request"]["headers"] == serde_json::json!({}));
        assert!(body["config"]["request"]["query"] == serde_json::json!({}));
    }
}

#[tokio::test]
async fn basic_with_non_utf8_bytes_is_refused_before_the_check_write() {
    let component = data_encoding::BASE64.encode(b"\xfffixture-private-check-password");
    let reflected = CHECK.replace("Probe", &component);
    let server = Server::start(vec![response("201 Created", &reflected)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
    let encoded = data_encoding::BASE64.encode(b"user:\xfffixture-private-check-password");
    input
        .headers
        .insert("Authorization".into(), format!("Basic {encoded}"));
    let Err(failure) = client(&server).create_check(&ctx, input).await else {
        panic!("the check write proceeded with an unrepresentable Basic component");
    };
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn check_screens_url_query_and_userinfo_with_a_large_numeric_port() {
    for reflected in ["fixture-url-token", "fixture-url-password"] {
        let reflected = CHECK.replace("Probe", reflected);
        let server = Server::start(vec![response("201 Created", &reflected)]);
        let (ctx, _) = RequestContext::new();
        let input = CreateCheckInput::new(
            "Probe",
            "https://user:fixture-url-password@example.test:65536/?ignored=%GG&token=fixture-url-token",
            vec!["loc-1".into()],
        );
        assert!(
            client(&server).create_check(&ctx, input).await.is_err(),
            "URL component was released"
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn check_screens_the_original_embedded_json_number_spelling() {
    let reflected = CHECK.replace("Probe", "62E10");
    let server = Server::start(vec![response("201 Created", &reflected)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
    input.body = r#"{"password":62E10} trailing text"#.into();
    assert!(
        client(&server).create_check(&ctx, input).await.is_err(),
        "embedded number was released"
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn check_refuses_percent_decoded_userinfo_and_query_values_with_non_utf8_bytes() {
    let component = data_encoding::BASE64.encode(b"\xfffixture-url-token");
    let reflected = CHECK.replace("Probe", &component);
    for url in [
        "https://example.test/?token=%FFfixture-url-token",
        "https://user:%FFfixture-url-token@example.test:65536/check",
    ] {
        let server = Server::start(vec![response("201 Created", &reflected)]);
        let (ctx, _) = RequestContext::new();
        let input = CreateCheckInput::new("Probe", url, vec!["loc-1".into()]);
        let Err(failure) = client(&server).create_check(&ctx, input).await else {
            panic!("the check write proceeded with an unrepresentable URL component");
        };
        assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 0);
    }
}

#[tokio::test]
async fn check_ignores_malformed_basic_and_url_syntax_that_go_treats_as_opaque() {
    for url in [
        "/probe%GG?token=%FF",
        "https://example.test:not-a-port/?token=%FF",
    ] {
        let server = Server::start(vec![response("201 Created", CHECK)]);
        let (ctx, _) = RequestContext::new();
        let mut input = CreateCheckInput::new("Probe", url, vec!["loc-1".into()]);
        input
            .headers
            .insert("Authorization".into(), "Basic YQ==Yg==".into());
        assert!(client(&server).create_check(&ctx, input).await.is_ok());
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn update_admits_new_probe_credentials_from_the_confirmation_reread() {
    update_confirmation_refuses_new_credentials(true).await;
}

#[tokio::test]
async fn update_admits_new_probe_credentials_from_the_acknowledgement() {
    update_confirmation_refuses_new_credentials(false).await;
}

async fn update_confirmation_refuses_new_credentials(reread: bool) {
    for reflected in [true, false] {
        let mut confirmed: serde_json::Value = serde_json::from_str(CHECK).unwrap();
        confirmed["name"] = if reflected {
            "fixture-confirmation-password"
        } else {
            "Changed"
        }
        .into();
        confirmed["config"]["request"]["headers"]["Password"] =
            "fixture-confirmation-password".into();
        let mut replies = vec![response("200 OK", CHECK)];
        if reread {
            replies.push(response("200 OK", ""));
        }
        replies.push(response("200 OK", &confirmed.to_string()));
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let mut input = UpdateCheckInput::new("chk-1");
        input.name = Some("Changed".into());
        let result = client(&server).update_check(&ctx, input).await;
        if reflected {
            let Err(failure) = result else {
                panic!("a probe credential from the update confirmation was released");
            };
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
            assert!(failure.partial().is_none());
        } else {
            assert!(result.is_ok_and(|output| output.check.name == "Changed"));
        }
        assert_eq!(server.requests(), if reread { 3 } else { 2 });
    }
}

#[tokio::test]
async fn unadmittable_received_check_value_stops_before_write_or_next_poll() {
    use greennode_sdk::testing::{Product, retry_clock, with_clock, with_write_loopback};
    use greennode_sdk::{Config, ConfigOptions, Secret};
    let mut check: serde_json::Value = serde_json::from_str(CHECK).unwrap();
    check["config"]["request"]["url"] = "https://example.test/?token=%FFfixture-poll-value".into();
    let bad = check.to_string();
    for after_write in [false, true] {
        let mut replies = Vec::new();
        if after_write {
            replies.extend([response("200 OK", CHECK), response("200 OK", "")]);
        }
        replies.extend([
            response("200 OK", &bad),
            response("200 OK", &CHECK.replace("ENABLED", "DISABLED")),
        ]);
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("fixture-management"));
        let options = with_clock(
            with_write_loopback(Product::Monitor, options, &server),
            retry_clock(),
        );
        let client = greennode_sdk::monitor::Client::new(&Config::new(options).unwrap());
        let (ctx, _) = RequestContext::new();
        let failure = client
            .pause_check(&ctx, PauseCheckInput::new("chk-1"))
            .await
            .unwrap_err();
        assert_eq!(server.requests(), if after_write { 3 } else { 1 });
        assert_eq!(
            failure.error().class(),
            if after_write {
                ErrorClass::NotSettled
            } else {
                ErrorClass::Api
            }
        );
        assert!(failure.error().is_credential_exhaustion());
        assert_eq!(
            failure.write_dispatch(),
            if after_write {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotSent
            }
        );
        assert!(failure.partial().is_none());
    }
}

#[tokio::test]
async fn check_leaves_go_rejected_ipv6_zone_escapes_opaque() {
    let server = Server::start(vec![response("201 Created", CHECK)]);
    let (ctx, _) = RequestContext::new();
    let input = CreateCheckInput::new(
        "Probe",
        "https://[fe80::1%25scope%C3%A9]/?token=%FF",
        vec!["loc-1".into()],
    );
    assert!(client(&server).create_check(&ctx, input).await.is_ok());
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn check_screens_bare_authorization_schemes_from_ordinary_headers() {
    for scheme in ["Basic", "Bearer"] {
        let reflected = CHECK.replace("Probe", &format!("A {scheme} result"));
        let server = Server::start(vec![response("201 Created", &reflected)]);
        let (ctx, _) = RequestContext::new();
        let mut input =
            CreateCheckInput::new("Probe", "https://example.test", vec!["loc-1".into()]);
        input.headers.insert("X-Ordinary".into(), scheme.into());
        assert!(
            client(&server).create_check(&ctx, input).await.is_err(),
            "bare authorization value was released"
        );
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn toggle_confirmation_continues_after_clean_not_found() {
    let disabled = CHECK.replace("ENABLED", "DISABLED");
    for pause in [true, false] {
        let (initial, target) = if pause {
            (CHECK, disabled.as_str())
        } else {
            (disabled.as_str(), CHECK)
        };
        let server = Server::start(vec![
            response("200 OK", initial),
            response("200 OK", "{}"),
            response("404 Not Found", "{}"),
            response("200 OK", target),
        ]);
        let client = super::client(&server);
        let ctx = RequestContext::new().0;
        let changed = if pause {
            client
                .pause_check(&ctx, PauseCheckInput::new("chk-1"))
                .await
                .map(|output| output.changed)
                .map_err(|_| ())
        } else {
            client
                .resume_check(&ctx, ResumeCheckInput::new("chk-1"))
                .await
                .map(|output| output.changed)
                .map_err(|_| ())
        };
        assert!(changed.is_ok_and(|changed| changed));
        assert_eq!(server.requests(), 4);
    }
}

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
